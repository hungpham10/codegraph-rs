//! Phase 7b sandbox-backed replay for refuted spec obligations.
//!
//! Runs after `ProofChecker::check_with_flow` when `[proof] replay_mode` is not
//! `off`. Each eligible outcome (refuted, structural replay reached the VC
//! target, converted args present) is executed in the JIT sandbox — entry
//! function compiled alone, so every callee dispatches to a Rhai mock and the
//! observed trace is directly comparable to the entry-level structural path —
//! and its `ReplayStatus` is upgraded to `Validated`/`Mismatch`/`NotAttempted`
//! with an evidence label. Soundness rules (see `plans/08-advanced-semantics.md`
//! §8.7): mismatch only where the mode steers, no zero-mock fallback under
//! `policy`, no guided fallback on missing mocks under `auto`, loops/switch/try
//! never validated, `$ret` compared only when no mock ran.

use camino::Utf8Path;
use codegraph_core::Error;
use codegraph_extract::ReplayMode;
use codegraph_graph::GraphIndex;
use codegraph_proof::solver::ModelValue;
use codegraph_proof::{
    format_proof_report, Assumption, AssumptionSource, ConvertedArg, ProofOutput, ProofStatus,
    ProofStepKind, ReplayEvidence, ReplayStatus,
};
use codegraph_sboxes::{
    compile_with_mocks, BranchPolicy, CondKind, SandboxModule, SboxConfig, Trace,
};

/// Markers whose selection/handlers sandbox replay never validates.
const NON_REPLAYABLE_MARKERS: [&str; 7] = [
    "LOOP",
    "LOOP_BACK",
    "SWITCH_START",
    "SWITCH_CASE",
    "TRY_START",
    "CATCH_START",
    "FINALLY_START",
];

type BranchPolarities = Vec<(usize, bool)>;

fn replay_mode_label(mode: ReplayMode) -> &'static str {
    match mode {
        ReplayMode::Off => "off",
        ReplayMode::Policy => "policy",
        ReplayMode::Guided => "guided",
        ReplayMode::Auto => "auto",
    }
}

/// Apply sandbox replay to every eligible refuted outcome in `output`, then
/// regenerate the human-readable report so JSON and text agree.
pub async fn apply_sandbox_replay(
    output: &mut ProofOutput,
    index: &GraphIndex,
    root: &Utf8Path,
    entry_id: u64,
    mode: ReplayMode,
    file: &str,
) {
    if mode.is_off() {
        return;
    }
    let config = SboxConfig::load(root).unwrap_or_default();

    let mut policy_module: Option<SandboxModule> = None;
    let mut policy_failure: Option<String> = None;
    let mut guided_module: Option<SandboxModule> = None;
    let mut guided_failure: Option<String> = None;

    let Some(spec) = output.spec.as_mut() else {
        return;
    };
    let mut attempted = 0usize;
    for outcome in spec.outcomes.iter_mut() {
        if outcome.status != ProofStatus::Refuted {
            continue;
        }
        // `$ret` conversion is decided before borrowing `replay` mutably.
        let ret_expected = outcome
            .model
            .as_ref()
            .and_then(|m| m.values.get("$ret"))
            .map(model_value_to_i64);

        let Some(replay) = outcome.replay.as_mut() else {
            continue;
        };
        // Only a structural walk that reached the VC target describes the full
        // obligation path; partial walks stay untouched.
        if replay.status != ReplayStatus::StructuralOnly {
            continue;
        }
        let Some(args) = replay.args.clone() else {
            continue;
        };
        if replay.path.is_empty() {
            continue;
        }
        if let Some(marker) = replay
            .path
            .iter()
            .filter_map(|step| step.marker.as_deref())
            .find(|m| NON_REPLAYABLE_MARKERS.contains(m))
        {
            replay.status = ReplayStatus::NotAttempted {
                reason: format!(
                    "path crosses {marker}; sandbox replay never validates loops, switch, or try/catch"
                ),
            };
            replay.evidence = None;
            continue;
        }
        let call_args = match convert_args(&args) {
            Ok(values) => values,
            Err(reason) => {
                replay.status = ReplayStatus::NotAttempted { reason };
                replay.evidence = None;
                continue;
            }
        };
        let expected_polarities = replay.branch_decisions.clone();
        let expected_mocks: Vec<String> = replay
            .path
            .iter()
            .filter(|step| step.step_kind == ProofStepKind::Call && !step.symbol_name.is_empty())
            .map(|step| step.symbol_name.clone())
            .collect();
        let ret_expected = match ret_expected {
            Some(Ok(value)) => Some(value),
            None => None,
            Some(Err(reason)) => {
                replay.status = ReplayStatus::NotAttempted {
                    reason: format!("unconvertible $ret: {reason}"),
                };
                replay.evidence = None;
                continue;
            }
        };

        attempted += 1;
        let attempt = match mode {
            ReplayMode::Policy => {
                policy_attempt(
                    index,
                    &config,
                    entry_id,
                    &call_args,
                    &expected_polarities,
                    &expected_mocks,
                    ret_expected,
                    &mut policy_module,
                    &mut policy_failure,
                )
                .await
            }
            ReplayMode::Guided => {
                guided_attempt(
                    index,
                    &config,
                    entry_id,
                    &call_args,
                    &expected_polarities,
                    &expected_mocks,
                    ret_expected,
                    &mut guided_module,
                    &mut guided_failure,
                )
                .await
            }
            ReplayMode::Auto => {
                let outcome = policy_attempt(
                    index,
                    &config,
                    entry_id,
                    &call_args,
                    &expected_polarities,
                    &expected_mocks,
                    ret_expected,
                    &mut policy_module,
                    &mut policy_failure,
                )
                .await;
                let mixed_polarity = matches!(
                    &outcome.status,
                    ReplayStatus::NotAttempted { reason } if reason == "path mixes branch polarities"
                );
                if mixed_polarity {
                    guided_attempt(
                        index,
                        &config,
                        entry_id,
                        &call_args,
                        &expected_polarities,
                        &expected_mocks,
                        ret_expected,
                        &mut guided_module,
                        &mut guided_failure,
                    )
                    .await
                } else {
                    outcome
                }
            }
            ReplayMode::Off => continue,
        };
        replay.status = attempt.status;
        replay.evidence = attempt.evidence;
        replay.return_compared = attempt.return_compared;
    }

    // P1 observability: replay_mode on but nothing eligible must not fail
    // silently — the usual causes are solver="none" (no refuted outcomes) or
    // a graph-only claim. Surface it as a non-affecting assumption so both
    // JSON consumers and the regenerated report show it.
    if attempted == 0 {
        spec.assumptions.push(Assumption {
            source: AssumptionSource::MissingSemantics,
            description: format!(
                "replay_mode={}: 0 eligible refuted outcomes; sandbox replay not attempted",
                replay_mode_label(mode)
            ),
            affects_proof: false,
        });
    }

    if output.report.is_some() {
        output.report = Some(format_proof_report(output, file));
    }
}

/// Outcome of one sandbox attempt (policy or guided) for one obligation.
struct AttemptOutcome {
    status: ReplayStatus,
    evidence: Option<ReplayEvidence>,
    /// `Some(true)` = return compared against `$ret`; `Some(false)` = skipped
    /// because mock events were present; `None` = no `$ret` or no run.
    return_compared: Option<bool>,
}

fn return_flag(ret_expected: Option<i64>, trace: &Trace) -> Option<bool> {
    ret_expected.map(|_| trace.mocks.is_empty())
}

#[allow(clippy::too_many_arguments)]
async fn policy_attempt(
    index: &GraphIndex,
    config: &SboxConfig,
    entry_id: u64,
    call_args: &[i64],
    expected_polarities: &BranchPolarities,
    expected_mocks: &[String],
    ret_expected: Option<i64>,
    module: &mut Option<SandboxModule>,
    failure: &mut Option<String>,
) -> AttemptOutcome {
    let module = match ensure_policy_module(index, config, entry_id, module, failure).await {
        Ok(module) => module,
        Err(reason) => {
            return AttemptOutcome {
                status: ReplayStatus::NotAttempted { reason },
                evidence: None,
                return_compared: None,
            }
        }
    };

    let runs = [BranchPolicy::IfTrue, BranchPolicy::IfFalse].map(|policy| {
        module.policy = policy;
        module.decisions.clear();
        module.run(call_args)
    });
    let matching = runs.iter().position(|(ret, trace)| {
        run_matches(
            *ret,
            trace,
            &module.cond_sites,
            expected_polarities,
            expected_mocks,
            ret_expected,
        )
    });
    if let Some(i) = matching {
        return AttemptOutcome {
            status: ReplayStatus::Validated,
            evidence: Some(ReplayEvidence::Unsteered),
            return_compared: return_flag(ret_expected, &runs[i].1),
        };
    }
    if uniform_polarities(expected_polarities) {
        let detail = first_divergence(
            expected_polarities,
            expected_mocks,
            &observed_polarities(&runs[0].1, &module.cond_sites),
            &runs[0].1,
        );
        AttemptOutcome {
            status: ReplayStatus::Mismatch { detail },
            evidence: Some(ReplayEvidence::Unsteered),
            return_compared: return_flag(ret_expected, &runs[0].1),
        }
    } else {
        AttemptOutcome {
            status: ReplayStatus::NotAttempted {
                reason: "path mixes branch polarities".into(),
            },
            evidence: None,
            return_compared: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn guided_attempt(
    index: &GraphIndex,
    config: &SboxConfig,
    entry_id: u64,
    call_args: &[i64],
    expected_polarities: &BranchPolarities,
    expected_mocks: &[String],
    ret_expected: Option<i64>,
    module: &mut Option<SandboxModule>,
    failure: &mut Option<String>,
) -> AttemptOutcome {
    let module = match ensure_guided_module(index, config, entry_id, module, failure).await {
        Ok(module) => module,
        Err(reason) => {
            return AttemptOutcome {
                status: ReplayStatus::NotAttempted { reason },
                evidence: None,
                return_compared: None,
            }
        }
    };

    module.policy = BranchPolicy::IfTrue;
    module.decisions = expected_polarities
        .iter()
        .map(|&(pos, taken)| ((entry_id, pos), taken))
        .collect();
    let (ret, trace) = module.run(call_args);
    let return_compared = return_flag(ret_expected, &trace);
    if run_matches(
        ret,
        &trace,
        &module.cond_sites,
        expected_polarities,
        expected_mocks,
        ret_expected,
    ) {
        AttemptOutcome {
            status: ReplayStatus::Validated,
            evidence: Some(ReplayEvidence::Guided),
            return_compared,
        }
    } else {
        let detail = first_divergence(
            expected_polarities,
            expected_mocks,
            &observed_polarities(&trace, &module.cond_sites),
            &trace,
        );
        AttemptOutcome {
            status: ReplayStatus::Mismatch { detail },
            evidence: Some(ReplayEvidence::Guided),
            return_compared,
        }
    }
}

/// Compile the entry-only module with configured mocks only (policy mode).
/// Missing mocks are reported, never synthesized — a fabricated `0` could
/// manufacture a match.
async fn ensure_policy_module<'a>(
    index: &GraphIndex,
    config: &SboxConfig,
    entry_id: u64,
    slot: &'a mut Option<SandboxModule>,
    failure: &mut Option<String>,
) -> Result<&'a mut SandboxModule, String> {
    if slot.is_none() && failure.is_none() {
        match compile_with_mocks(index, &[entry_id], config, &[]).await {
            Ok(module) => *slot = Some(module),
            Err(Error::MissingMocks(names)) => {
                *failure = Some(format!("missing mocks: {}", names.join(", ")));
            }
            Err(e) => *failure = Some(e.to_string()),
        }
    }
    match slot.as_mut() {
        Some(module) => Ok(module),
        None => Err(failure
            .clone()
            .unwrap_or_else(|| "sandbox compile failed".into())),
    }
}

/// Compile the entry-only module for guided mode, retrying once with a
/// synthesized `fn(_args) { 0 }` mock for each name the config does not cover.
async fn ensure_guided_module<'a>(
    index: &GraphIndex,
    config: &SboxConfig,
    entry_id: u64,
    slot: &'a mut Option<SandboxModule>,
    failure: &mut Option<String>,
) -> Result<&'a mut SandboxModule, String> {
    if slot.is_none() && failure.is_none() {
        let compiled = match compile_with_mocks(index, &[entry_id], config, &[]).await {
            Ok(module) => Ok(module),
            Err(Error::MissingMocks(names)) => {
                let zero_mocks: Vec<(String, String)> = names
                    .iter()
                    .map(|name| (name.clone(), format!("fn {name}(_args) {{ 0 }}")))
                    .collect();
                compile_with_mocks(index, &[entry_id], config, &zero_mocks).await
            }
            Err(e) => Err(e),
        };
        match compiled {
            Ok(module) => *slot = Some(module),
            Err(Error::MissingMocks(names)) => {
                *failure = Some(format!("missing mocks: {}", names.join(", ")));
            }
            Err(e) => *failure = Some(e.to_string()),
        }
    }
    match slot.as_mut() {
        Some(module) => Ok(module),
        None => Err(failure
            .clone()
            .unwrap_or_else(|| "sandbox compile failed".into())),
    }
}

/// Observed `If` polarities of one run as `(chain_pos, taken)` in execution
/// order. The replay group is entry-only, so every site belongs to the entry.
fn observed_polarities(
    trace: &Trace,
    cond_sites: &[codegraph_sboxes::CondSite],
) -> BranchPolarities {
    trace
        .conds
        .iter()
        .filter(|event| event.kind == CondKind::If)
        .filter_map(|event| {
            cond_sites
                .get(event.idx as usize)
                .map(|site| (site.chain_pos, event.result))
        })
        .collect()
}

/// Whether one run reproduces the structural path: branch polarities, mock
/// call order, and (only when `$ret` is assigned and no mock ran) the return
/// value. With mock events the return comparison is skipped — mock results
/// are not the real callees.
fn run_matches(
    ret: i64,
    trace: &Trace,
    cond_sites: &[codegraph_sboxes::CondSite],
    expected_polarities: &BranchPolarities,
    expected_mocks: &[String],
    ret_expected: Option<i64>,
) -> bool {
    if observed_polarities(trace, cond_sites) != *expected_polarities {
        return false;
    }
    if trace.mock_names()
        != expected_mocks
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    {
        return false;
    }
    match ret_expected {
        Some(expected) if trace.mocks.is_empty() => ret == expected,
        _ => true,
    }
}

fn uniform_polarities(polarities: &BranchPolarities) -> bool {
    let mut iter = polarities.iter();
    match iter.next() {
        None => true,
        Some(&(_, first)) => iter.all(|&(_, taken)| taken == first),
    }
}

/// First divergence between the expected structural path and an observed run,
/// for `Mismatch` detail. Polarity divergence wins over call-order divergence.
fn first_divergence(
    expected_polarities: &BranchPolarities,
    expected_mocks: &[String],
    observed_polarities: &BranchPolarities,
    trace: &Trace,
) -> String {
    for (i, &(pos, taken)) in expected_polarities.iter().enumerate() {
        match observed_polarities.get(i) {
            Some(&(opos, otaken)) if opos == pos && otaken == taken => {}
            Some(&(opos, otaken)) => {
                return format!(
                    "branch at chain position {pos}: expected taken={taken}, observed chain {opos} taken={otaken}"
                );
            }
            None => {
                return format!("branch at chain position {pos} (taken={taken}) was not executed");
            }
        }
    }
    if observed_polarities.len() > expected_polarities.len() {
        let extra = observed_polarities[expected_polarities.len()];
        return format!(
            "unexpected branch at chain position {} (taken={})",
            extra.0, extra.1
        );
    }
    let observed_mocks = trace.mock_names();
    let expected_refs: Vec<&str> = expected_mocks.iter().map(String::as_str).collect();
    if observed_mocks != expected_refs {
        return format!(
            "mock call order diverged: expected {expected_refs:?}, observed {observed_mocks:?}"
        );
    }
    "return value diverged from $ret".into()
}

/// Convert solver-model arguments to the sandbox `i64` ABI.
fn convert_args(args: &[ConvertedArg]) -> Result<Vec<i64>, String> {
    args.iter()
        .map(|arg| match arg {
            ConvertedArg::Bool(b) => Ok(i64::from(*b)),
            ConvertedArg::Int(value) => {
                i64::try_from(*value).map_err(|_| format!("converted arg {value} out of i64 range"))
            }
            ConvertedArg::BitVec { bits, .. } => Ok(*bits as i64),
        })
        .collect()
}

fn model_value_to_i64(value: &ModelValue) -> Result<i64, String> {
    match value {
        ModelValue::Bool(b) => Ok(i64::from(*b)),
        ModelValue::Int(value) => {
            i64::try_from(*value).map_err(|_| format!("{value} out of i64 range"))
        }
        ModelValue::BitVec(bits, _) => Ok(*bits as i64),
        ModelValue::Unknown => Err("unknown model value".into()),
    }
}
