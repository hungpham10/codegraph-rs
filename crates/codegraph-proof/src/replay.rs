//! Counterexample replay and proof reporting for Phase 7.
//!
//! Provides checked model→concrete conversion, a structural graph replayer,
//! and a human-readable proof report. The graph `Counterexample` remains
//! `{ claim, path }` and is unchanged. Every refuted obligation carries its
//! solver model, optional converted arguments, replay status, and a reason
//! when not validated.

use codegraph_core::Marker;

use crate::ir::{CFGEdgeKind, CFGNodeKind, ProofIR};
use crate::solver::ModelValue;
use crate::spec::{Expr, Sort, Spec};
use crate::vc::VerificationCondition;
use crate::{PathStep, ProofOutput, ProofStatus, SpecProof};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// One converted function argument from the solver model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ConvertedArg {
    Bool(bool),
    Int(i128),
    BitVec { bits: u64, width: u32 },
}

/// Error during model-to-argument conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversionError {
    pub reason: String,
}

impl std::fmt::Display for ConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "conversion error: {}", self.reason)
    }
}

impl std::error::Error for ConversionError {}

/// Status of one obligation's replay.
///
/// Flattened into `SpecCounterexample` so serialization yields
/// `{"status":"structural_only"}` or `{"status":"not_attempted","reason":"..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReplayStatus {
    NotAttempted { reason: String },
    StructuralOnly,
    Validated,
    Mismatch { detail: String },
}

/// How a `Validated` replay status was established (Phase 7b).
///
/// Consumers must gate on this label, not on prose: `Unsteered` means branch
/// polarity was chosen by the uniform branch policy under the model's args
/// (independent of the recorded assumptions); `Guided` means each recorded
/// branch arm was forced, so it only establishes that the lowered CFG realizes
/// the path and call order — never runtime reachability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayEvidence {
    Unsteered,
    Guided,
}

/// Replay evidence attached to a refuted `VcOutcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecCounterexample {
    /// Present only when every required parameter converted successfully.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<ConvertedArg>>,
    /// Flattened so the status tag is at the top level.
    #[serde(flatten)]
    pub status: ReplayStatus,
    /// Structural path walked in the IR. Empty when replay was not attempted
    /// or the path could not be determined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathStep>,
    /// `(chain_pos, taken_then)` for each `IfTrue` crossed on the structural
    /// path; computed in `attach_to_spec_proof` while IR/VC/spec are in scope
    /// (callers such as MCP no longer have them after `check_with_flow`).
    /// Empty when the structural walk did not reach the VC target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branch_decisions: Vec<(usize, bool)>,
    /// How a `Validated` status was established; `None` until sandbox replay
    /// runs (Phase 7b). Absent in pre-7b JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<ReplayEvidence>,
    /// Whether the sandbox run's return value was compared against the model's
    /// `$ret`: `Some(true)` compared, `Some(false)` skipped because mock
    /// events were present, `None` when no `$ret` was assigned or no sandbox
    /// run happened. Recorded so a `Validated` verdict never silently hides
    /// an unchecked return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_compared: Option<bool>,
}

/// Convert a solver model into concrete arguments for the given spec.
///
/// Lookup key is the parameter `name` (not `param_{name}`). Missing, Unknown,
/// sort mismatch, or out-of-range returns an error. No default 0.
pub fn convert_model_args(
    model: &crate::solver::Model,
    spec: &Spec,
) -> Result<Vec<ConvertedArg>, ConversionError> {
    let mut args = Vec::with_capacity(spec.params.len());
    for param in &spec.params {
        let Some(mval) = model.values.get(&param.name) else {
            return Err(ConversionError {
                reason: format!("missing assignment for `{}`", param.name),
            });
        };

        match (&param.sort, mval) {
            (Sort::Bool, ModelValue::Bool(b)) => args.push(ConvertedArg::Bool(*b)),
            (Sort::Int(w), ModelValue::Int(i)) => {
                // Width 1..=128 is validated at spec load time; check again so a
                // direct caller can never trigger an invalid shift.
                if !(1..=128).contains(w) {
                    return Err(ConversionError {
                        reason: format!(
                            "integer width {} for `{}` is outside 1..=128",
                            w, param.name
                        ),
                    });
                }
                if *w == 128 {
                    // Full i128 range, no overflow possible.
                    args.push(ConvertedArg::Int(*i));
                } else {
                    let max = (1i128 << (*w - 1)) - 1;
                    let min = -(1i128 << (*w - 1));
                    if *i < min || *i > max {
                        return Err(ConversionError {
                            reason: format!(
                                "out of range for `{}`: {} not in i{}",
                                param.name, i, w
                            ),
                        });
                    }
                    args.push(ConvertedArg::Int(*i));
                }
            }
            (Sort::BitVec(w), ModelValue::BitVec(bits, width)) => {
                if *width != u32::from(*w) {
                    return Err(ConversionError {
                        reason: format!(
                            "bit-vector width mismatch for `{}`: model {} != param {}",
                            param.name, width, w
                        ),
                    });
                }
                // Width 64 accepts every u64. Widths 1..=63 must have no high bits set.
                match *w {
                    64 => args.push(ConvertedArg::BitVec {
                        bits: *bits,
                        width: 64,
                    }),
                    1..=63 => {
                        if *bits >> *w != 0 {
                            return Err(ConversionError {
                                reason: format!("high bits set in bit-vector for `{}`", param.name),
                            });
                        }
                        args.push(ConvertedArg::BitVec {
                            bits: *bits,
                            width: u32::from(*w),
                        });
                    }
                    _ => {
                        return Err(ConversionError {
                            reason: format!(
                                "bit-vector width {} for `{}` is outside 1..=64",
                                w, param.name
                            ),
                        });
                    }
                }
            }
            (Sort::Bool, ModelValue::Unknown)
            | (Sort::Int(_), ModelValue::Unknown)
            | (Sort::BitVec(_), ModelValue::Unknown) => {
                return Err(ConversionError {
                    reason: format!("unsupported model value for `{}`", param.name),
                });
            }
            // Phase 6 translates unknown sorts as integers; accept Int values.
            (Sort::Unknown, ModelValue::Int(i)) => args.push(ConvertedArg::Int(*i)),
            (sort, mval) => {
                return Err(ConversionError {
                    reason: format!(
                        "sort mismatch for `{}`: param {:?} vs model {:?}",
                        param.name, sort, mval
                    ),
                });
            }
        }
    }
    Ok(args)
}

/// Check whether a branch predicate appears in `vc.assumptions`.
fn assumption_contains_predicate(vc: &VerificationCondition, pred: &Expr) -> bool {
    vc.assumptions.contains(pred)
}

/// Find the branch predicate for a given chain position from the spec.
fn branch_predicate(spec: &Spec, chain_pos: usize) -> Option<&Expr> {
    spec.branch_conditions
        .iter()
        .find(|loc| loc.at as usize == chain_pos)
        .map(|loc| &loc.expr)
}

/// One-step replayer that validates the structural path of a counterexample
/// against the ProofIR and the failing VC's assumptions.
pub struct GraphReplayer;

/// Decision for the next node, or the status that stops the walk.
type Step = Result<usize, ReplayStatus>;

impl GraphReplayer {
    /// Run the structural replay.
    ///
    /// Returns `(status, path)` where `path` is the sequence of visited nodes.
    pub fn replay(
        &self,
        ir: &ProofIR,
        vc: &VerificationCondition,
        spec: &Spec,
        file: &str,
    ) -> (ReplayStatus, Vec<PathStep>) {
        let mut path = Vec::new();
        let mut visited = BTreeSet::new();
        let mut current = match ir.node_at(0) {
            Some(n) => n,
            None => {
                return (
                    ReplayStatus::Mismatch {
                        detail: "no entry node".into(),
                    },
                    path,
                )
            }
        };

        let max_steps = ir.chain.len() + 1;
        let mut steps_taken = 0;

        loop {
            if steps_taken > max_steps {
                return (
                    ReplayStatus::Mismatch {
                        detail: "step budget exhausted".into(),
                    },
                    path,
                );
            }
            steps_taken += 1;

            let node = &ir.nodes[current];
            let chain_pos = node.chain_pos;
            let call = ir.call_at(chain_pos);

            path.push(PathStep {
                step_kind: crate::kernel::claims::step_kind(node.kind),
                chain_pos,
                symbol_id: call.map(|c| c.callee_id).unwrap_or(0),
                symbol_name: call.map(|c| c.callee_name.clone()).unwrap_or_default(),
                file: file.into(),
                line: node.line,
                marker: node.kind.marker().map(|m| m.as_str().to_string()),
                condition: None,
            });

            if chain_pos == vc.at.chain_pos {
                return (ReplayStatus::StructuralOnly, path);
            }

            if !visited.insert(current) {
                return (
                    ReplayStatus::Mismatch {
                        detail: "cycle detected".into(),
                    },
                    path,
                );
            }

            let outgoing = ir.outgoing(current);
            if outgoing.is_empty() {
                return (
                    ReplayStatus::Mismatch {
                        detail: format!(
                            "no outgoing edge before target at chain position {}",
                            vc.at.chain_pos
                        ),
                    },
                    path,
                );
            }

            let next: Step = match &node.kind {
                CFGNodeKind::Marker(marker) => match marker {
                    Marker::IfTrue => branch_step(&outgoing, vc, spec, chain_pos),
                    Marker::Loop => Ok(edge_or_first(&outgoing, CFGEdgeKind::LoopEnter)),
                    Marker::LoopBack => outgoing
                        .iter()
                        .find(|e| matches!(e.kind, CFGEdgeKind::LoopExit))
                        .map(|e| e.to)
                        .ok_or_else(|| ReplayStatus::NotAttempted {
                            reason: "loop exit is not determined".into(),
                        }),
                    Marker::SwitchStart
                    | Marker::SwitchCase
                    | Marker::TryStart
                    | Marker::CatchStart
                    | Marker::FinallyStart => Err(ReplayStatus::NotAttempted {
                        reason: format!(
                            "{} is not replayed; its selection/handlers are not recorded in the obligation",
                            marker.as_str()
                        ),
                    }),
                    _ => Ok(edge_or_first(&outgoing, CFGEdgeKind::Sequential)),
                },
                CFGNodeKind::CallSite | CFGNodeKind::Statement | CFGNodeKind::Entry => {
                    Ok(edge_or_first(&outgoing, CFGEdgeKind::Sequential))
                }
            };

            match next {
                Ok(node_index) => current = node_index,
                Err(status) => return (status, path),
            }
        }
    }
}

/// Pick the edge of `kind`, else the first outgoing edge.
fn edge_or_first(outgoing: &[&crate::ir::CFGEdge], kind: CFGEdgeKind) -> usize {
    outgoing
        .iter()
        .find(|e| e.kind == kind)
        .map(|e| e.to)
        .unwrap_or(outgoing[0].to)
}

/// Choose the branch arm from the failing VC's assumptions.
fn branch_step(
    outgoing: &[&crate::ir::CFGEdge],
    vc: &VerificationCondition,
    spec: &Spec,
    chain_pos: usize,
) -> Step {
    let Some(pred) = branch_predicate(spec, chain_pos) else {
        return Err(ReplayStatus::NotAttempted {
            reason: format!(
                "no branch predicate declared at chain position {}",
                chain_pos
            ),
        });
    };

    let has_true = assumption_contains_predicate(vc, pred);
    let has_false = assumption_contains_predicate(vc, &Expr::Not(Box::new(pred.clone())));

    match (has_true, has_false) {
        (true, false) => outgoing
            .iter()
            .find(|e| e.kind == CFGEdgeKind::BranchTrue)
            .map(|e| e.to)
            .ok_or_else(|| ReplayStatus::NotAttempted {
                reason: format!("BranchTrue edge missing at chain position {}", chain_pos),
            }),
        (false, true) => outgoing
            .iter()
            .find(|e| e.kind == CFGEdgeKind::BranchFalse)
            .map(|e| e.to)
            .ok_or_else(|| ReplayStatus::NotAttempted {
                reason: format!("BranchFalse edge missing at chain position {}", chain_pos),
            }),
        (true, true) => Err(ReplayStatus::Mismatch {
            detail: format!(
                "both branch polarities are assumed at chain position {}",
                chain_pos
            ),
        }),
        (false, false) => Err(ReplayStatus::NotAttempted {
            reason: format!(
                "branch predicate is not in the assumptions at chain position {}",
                chain_pos
            ),
        }),
    }
}

/// The recorded arm for one `IfTrue` at `chain_pos`, if the VC's assumptions
/// determine exactly one polarity.
fn branch_decision(vc: &VerificationCondition, spec: &Spec, chain_pos: usize) -> Option<bool> {
    let pred = branch_predicate(spec, chain_pos)?;
    let has_true = assumption_contains_predicate(vc, pred);
    let has_false = assumption_contains_predicate(vc, &Expr::Not(Box::new(pred.clone())));
    match (has_true, has_false) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Walk the IR exactly like `GraphReplayer::replay`, collecting
/// `(chain_pos, taken_then)` for each `IfTrue` crossed. Stops (returning what
/// was collected) wherever the structural walk cannot proceed: undetermined
/// branch, loop exit, switch/try selection, cycle, or exhausted budget.
pub fn branch_decisions(
    ir: &ProofIR,
    vc: &VerificationCondition,
    spec: &Spec,
) -> Vec<(usize, bool)> {
    let mut decisions = Vec::new();
    let mut visited = BTreeSet::new();
    let mut current = match ir.node_at(0) {
        Some(n) => n,
        None => return decisions,
    };
    let max_steps = ir.chain.len() + 1;
    let mut steps_taken = 0;

    loop {
        if steps_taken > max_steps {
            break;
        }
        steps_taken += 1;

        let node = &ir.nodes[current];
        let chain_pos = node.chain_pos;

        if chain_pos == vc.at.chain_pos {
            break;
        }
        if !visited.insert(current) {
            break;
        }
        let outgoing = ir.outgoing(current);
        if outgoing.is_empty() {
            break;
        }

        let next: Option<usize> = match &node.kind {
            CFGNodeKind::Marker(Marker::IfTrue) => match branch_decision(vc, spec, chain_pos) {
                Some(taken) => {
                    decisions.push((chain_pos, taken));
                    let kind = if taken {
                        CFGEdgeKind::BranchTrue
                    } else {
                        CFGEdgeKind::BranchFalse
                    };
                    outgoing.iter().find(|e| e.kind == kind).map(|e| e.to)
                }
                None => None,
            },
            CFGNodeKind::Marker(Marker::Loop) => {
                Some(edge_or_first(&outgoing, CFGEdgeKind::LoopEnter))
            }
            CFGNodeKind::Marker(Marker::LoopBack) => outgoing
                .iter()
                .find(|e| matches!(e.kind, CFGEdgeKind::LoopExit))
                .map(|e| e.to),
            CFGNodeKind::Marker(
                Marker::SwitchStart
                | Marker::SwitchCase
                | Marker::TryStart
                | Marker::CatchStart
                | Marker::FinallyStart,
            ) => None,
            _ => Some(edge_or_first(&outgoing, CFGEdgeKind::Sequential)),
        };

        match next {
            Some(node_index) => current = node_index,
            None => break,
        }
    }
    decisions
}

/// Attach replay results to a spec proof.
///
/// Called after the solver loop when `ProofInput.spec` is present.
pub fn attach_to_spec_proof(proof: &mut SpecProof, spec: &Spec, ir: &ProofIR, file: &str) {
    let replayer = GraphReplayer;
    // Outcomes are stored in obligation order; `vcs` interleaves structural records.
    let obligation_indices: Vec<usize> = proof
        .vcs
        .iter()
        .enumerate()
        .filter(|(_, vc)| vc.kind.is_obligation())
        .map(|(index, _)| index)
        .collect();

    for (outcome_index, outcome) in proof.outcomes.iter_mut().enumerate() {
        if outcome.status != ProofStatus::Refuted {
            outcome.replay = None;
            continue;
        }

        let Some(model) = &outcome.model else {
            outcome.replay = Some(SpecCounterexample {
                args: None,
                status: ReplayStatus::NotAttempted {
                    reason: "no solver model".into(),
                },
                path: Vec::new(),
                branch_decisions: Vec::new(),
                evidence: None,
                return_compared: None,
            });
            continue;
        };

        // Convert arguments
        let args = match convert_model_args(model, spec) {
            Ok(args) => Some(args),
            Err(e) => {
                outcome.replay = Some(SpecCounterexample {
                    args: None,
                    status: ReplayStatus::NotAttempted { reason: e.reason },
                    path: Vec::new(),
                    branch_decisions: Vec::new(),
                    evidence: None,
                    return_compared: None,
                });
                continue;
            }
        };

        // Find the corresponding VC for this outcome: children record it
        // directly; parent outcomes are positional over obligation VCs.
        let vc_index = outcome.child_of.unwrap_or_else(|| {
            obligation_indices
                .get(outcome_index)
                .copied()
                .unwrap_or(outcome_index)
        });
        let Some(vc) = proof.vcs.get(vc_index) else {
            outcome.replay = Some(SpecCounterexample {
                args,
                status: ReplayStatus::NotAttempted {
                    reason: "vc not found".into(),
                },
                path: Vec::new(),
                branch_decisions: Vec::new(),
                evidence: None,
                return_compared: None,
            });
            continue;
        };

        // Run structural replay
        let (status, path) = replayer.replay(ir, vc, spec, file);

        // Phase 7b steering data: only a walk that reached the VC target
        // describes the full obligation path, so decisions are recorded only
        // for `StructuralOnly` outcomes.
        let branch_decisions = if status == ReplayStatus::StructuralOnly {
            branch_decisions(ir, vc, spec)
        } else {
            Vec::new()
        };

        outcome.replay = Some(SpecCounterexample {
            args,
            status,
            path,
            branch_decisions,
            evidence: None,
            return_compared: None,
        });
    }
}

/// Generate a human-readable proof report.
///
/// Includes the graph claim result and one block per spec outcome with
/// kind, location, status, model, converted args, replay status, path,
/// and completeness. The report states it is structural evidence, never
/// an execution or whole-function safety claim.
pub fn format_proof_report(output: &ProofOutput, file: &str) -> String {
    let mut s = String::new();

    // Header
    s.push_str("Proof Report\n");
    s.push_str("============\n\n");

    // Graph claim summary
    s.push_str(&format!("Graph claim: {:?}\n", output.claim));
    s.push_str(&format!("Graph status: {:?}\n", output.status));
    if let Some(ref counterexample) = output.counterexample {
        s.push_str(&format!(
            "Counterexample path: {} steps\n",
            counterexample.path.len()
        ));
        for step in &counterexample.path {
            s.push_str(&format!(
                "  - {:?} at {}:{} (chain {})\n",
                step.step_kind,
                if step.file.is_empty() {
                    file
                } else {
                    &step.file
                },
                step.line,
                step.chain_pos
            ));
        }
    }

    // Spec outcomes
    if let Some(ref spec_proof) = output.spec {
        s.push_str(&format!("\nSpec proof status: {:?}\n", spec_proof.status));
        s.push_str(&format!("Spec VC count: {}\n", spec_proof.vcs.len()));
        let replay_counts = |want: &ReplayStatus| {
            spec_proof
                .outcomes
                .iter()
                .filter(|o| {
                    o.replay.as_ref().is_some_and(|r| {
                        std::mem::discriminant(&r.status) == std::mem::discriminant(want)
                    })
                })
                .count()
        };
        let replay_total = spec_proof
            .outcomes
            .iter()
            .filter(|o| o.replay.is_some())
            .count();
        if replay_total > 0 {
            s.push_str(&format!(
                "Replay: validated={}, mismatch={}, not_attempted={}, structural_only={}\n",
                replay_counts(&ReplayStatus::Validated),
                replay_counts(&ReplayStatus::Mismatch {
                    detail: String::new()
                }),
                replay_counts(&ReplayStatus::NotAttempted {
                    reason: String::new()
                }),
                replay_counts(&ReplayStatus::StructuralOnly),
            ));
        }

        for (i, outcome) in spec_proof.outcomes.iter().enumerate() {
            let kind_str = format!("{:?}", outcome.kind);
            let at = format!(
                "chain_pos={}, line={}",
                outcome.at.chain_pos, outcome.at.line
            );

            s.push_str(&format!(
                "\n  Outcome {}: {} at {} ({})\n",
                i + 1,
                kind_str,
                at,
                file
            ));
            s.push_str(&format!("    Status: {:?}\n", outcome.status));
            if let Some(reason) = outcome.reason {
                s.push_str(&format!("    Reason: {:?}\n", reason));
            }
            if let Some(ref model) = outcome.model {
                s.push_str(&format!("    Model: {} assignments\n", model.values.len()));
                for (k, v) in &model.values {
                    s.push_str(&format!("      {} = {:?}\n", k, v));
                }
            }
            if let Some(ref replay) = outcome.replay {
                if let Some(ref args) = replay.args {
                    s.push_str(&format!("    Converted args: {} items\n", args.len()));
                    for (j, arg) in args.iter().enumerate() {
                        s.push_str(&format!("      [{}] {:?}\n", j, arg));
                    }
                }
                s.push_str(&format!("    Replay status: {:?}\n", replay.status));
                if let Some(evidence) = replay.evidence {
                    s.push_str(&format!("    Replay evidence: {:?}\n", evidence));
                }
                match replay.return_compared {
                    Some(true) => s.push_str("    Replay return: compared to $ret\n"),
                    Some(false) => s.push_str("    Replay return: skipped (mock events present)\n"),
                    None => {}
                }
                s.push_str(&format!("    Replay path: {} steps\n", replay.path.len()));
                for step in &replay.path {
                    s.push_str(&format!(
                        "      - {:?} at {}:{} (chain {})\n",
                        step.step_kind, step.file, step.line, step.chain_pos
                    ));
                }
            } else {
                s.push_str("    Replay: not available\n");
            }
        }

        if !spec_proof.assumptions.is_empty() {
            s.push_str("\nAssumptions:\n");
            for a in &spec_proof.assumptions {
                s.push_str(&format!(
                    "  - [{:?}] {} (affects_proof={})\n",
                    a.source, a.description, a.affects_proof
                ));
            }
        }

        let c = &spec_proof.completeness;
        s.push_str(&format!("\nCompleteness: fully_explored={}, budget_exhausted={}, reasons={:?}, paths={}, states={}\n",
            c.fully_explored, c.budget_exhausted, c.reasons, c.paths_examined, c.states_examined));
    }

    s.push_str("\n---\n");
    s.push_str("This report describes structural evidence from the indexed control-flow graph.\n");
    s.push_str("`structural_only` replay validates the graph path against recorded assumptions;\n");
    s.push_str("it does not execute code, check arithmetic, or imply whole-function safety.\n");
    s.push_str("`validated` means a sandbox run reproduced the path: `unsteered` evidence\n");
    s.push_str("(uniform branch policy, configured mocks only) is independent of the recorded\n");
    s.push_str("assumptions; `guided` evidence forces each recorded branch arm and only\n");
    s.push_str("establishes that the lowered CFG realizes the path and call order — not\n");
    s.push_str("runtime reachability. Paths crossing loops, switch, or try/catch are never\n");
    s.push_str("`validated` by sandbox replay, and fixed-width arithmetic is not verified\n");
    s.push_str("in any mode.\n");
    s.push_str("`not_attempted` means the path was underdetermined by the assumptions;\n");
    s.push_str("`mismatch` means the observed path contradicted the VC's recorded facts.\n");

    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::{Model, ModelValue};
    use crate::spec::{Param, Sort, Spec};

    fn test_model() -> Model {
        Model {
            values: [
                ("x".into(), ModelValue::Int(5)),
                ("y".into(), ModelValue::Bool(true)),
                ("z".into(), ModelValue::BitVec(0xFF, 8)),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn test_spec() -> Spec {
        Spec {
            params: vec![
                Param {
                    name: "x".into(),
                    sort: Sort::Int(32),
                },
                Param {
                    name: "y".into(),
                    sort: Sort::Bool,
                },
                Param {
                    name: "z".into(),
                    sort: Sort::BitVec(8),
                },
            ],
            ..Spec::default()
        }
    }

    #[test]
    fn conversion_bool_int_bitvec() {
        let model = test_model();
        let spec = test_spec();
        let args = convert_model_args(&model, &spec).unwrap();
        assert_eq!(args.len(), 3);
        assert!(matches!(args[0], ConvertedArg::Int(5)));
        assert!(matches!(args[1], ConvertedArg::Bool(true)));
        assert!(matches!(
            args[2],
            ConvertedArg::BitVec {
                bits: 0xFF,
                width: 8
            }
        ));
    }

    #[test]
    fn conversion_int8_out_of_range() {
        let model = Model {
            values: [("x".into(), ModelValue::Int(200))].into_iter().collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(8),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("out of range"));
    }

    #[test]
    fn conversion_int128_full_range() {
        let min = i128::MIN;
        let max = i128::MAX;
        let model = Model {
            values: [
                ("x".into(), ModelValue::Int(min)),
                ("y".into(), ModelValue::Int(max)),
            ]
            .into_iter()
            .collect(),
        };
        let spec = Spec {
            params: vec![
                Param {
                    name: "x".into(),
                    sort: Sort::Int(128),
                },
                Param {
                    name: "y".into(),
                    sort: Sort::Int(128),
                },
            ],
            ..Spec::default()
        };
        let args = convert_model_args(&model, &spec).unwrap();
        assert!(matches!(args[0], ConvertedArg::Int(v) if v == min));
        assert!(matches!(args[1], ConvertedArg::Int(v) if v == max));
    }

    #[test]
    fn conversion_int_invalid_width_is_rejected() {
        let model = Model {
            values: [("x".into(), ModelValue::Int(5))].into_iter().collect(),
        };
        for width in [0u8, 129] {
            let spec = Spec {
                params: vec![Param {
                    name: "x".into(),
                    sort: Sort::Int(width),
                }],
                ..Spec::default()
            };
            let err = convert_model_args(&model, &spec).unwrap_err();
            assert!(err.reason.contains("outside 1..=128"), "{}", err.reason);
        }
    }

    #[test]
    fn conversion_int_small_width_bounds() {
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(1),
            }],
            ..Spec::default()
        };
        // Signed Int(1) spans -1..=0.
        for value in [-1i128, 0] {
            let model = Model {
                values: [("x".into(), ModelValue::Int(value))].into_iter().collect(),
            };
            assert!(convert_model_args(&model, &spec).is_ok(), "{value}");
        }
        for value in [1i128, -2] {
            let model = Model {
                values: [("x".into(), ModelValue::Int(value))].into_iter().collect(),
            };
            assert!(convert_model_args(&model, &spec).is_err(), "{value}");
        }
    }

    #[test]
    fn conversion_bitvec_high_bits_within_width() {
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::BitVec(8),
            }],
            ..Spec::default()
        };
        let model = Model {
            values: [("x".into(), ModelValue::BitVec(0x1FF, 8))]
                .into_iter()
                .collect(),
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("high bits"), "{}", err.reason);
    }

    #[test]
    fn conversion_bitvec_invalid_width_is_rejected() {
        let model = Model {
            values: [("x".into(), ModelValue::BitVec(0, 0))]
                .into_iter()
                .collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::BitVec(0),
            }],
            ..Spec::default()
        };
        // Model width 0 equals param width 0, so the width check passes and the
        // 1..=64 guard fires.
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("outside 1..=64"), "{}", err.reason);
    }

    #[test]
    fn conversion_bitvec64_full_range() {
        let model = Model {
            values: [("x".into(), ModelValue::BitVec(u64::MAX, 64))]
                .into_iter()
                .collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::BitVec(64),
            }],
            ..Spec::default()
        };
        let args = convert_model_args(&model, &spec).unwrap();
        assert!(matches!(
            args[0],
            ConvertedArg::BitVec {
                bits: u64::MAX,
                width: 64
            }
        ));
    }

    #[test]
    fn conversion_bitvec_high_bits_rejected() {
        let model = Model {
            values: [("x".into(), ModelValue::BitVec(0x100, 9))]
                .into_iter()
                .collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::BitVec(8),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("width mismatch"));
    }

    #[test]
    fn conversion_bitvec_width_mismatch() {
        let model = Model {
            values: [("x".into(), ModelValue::BitVec(0xFF, 16))]
                .into_iter()
                .collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::BitVec(8),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("width mismatch"));
    }

    #[test]
    fn conversion_missing_assignment() {
        let model = Model {
            values: [("y".into(), ModelValue::Int(5))].into_iter().collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(32),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("missing assignment"));
    }

    #[test]
    fn conversion_unknown_model_value() {
        let model = Model {
            values: [("x".into(), ModelValue::Unknown)].into_iter().collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(32),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("unsupported model value"));
    }

    #[test]
    fn conversion_sort_mismatch() {
        let model = Model {
            values: [("x".into(), ModelValue::Bool(true))].into_iter().collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(32),
            }],
            ..Spec::default()
        };
        let err = convert_model_args(&model, &spec).unwrap_err();
        assert!(err.reason.contains("sort mismatch"));
    }

    #[test]
    fn conversion_unknown_sort_accepts_int() {
        let model = Model {
            values: [("x".into(), ModelValue::Int(42))].into_iter().collect(),
        };
        let spec = Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Unknown,
            }],
            ..Spec::default()
        };
        let args = convert_model_args(&model, &spec).unwrap();
        assert!(matches!(args[0], ConvertedArg::Int(42)));
    }

    #[test]
    fn serde_spec_counterexample_flattened() {
        let ce = SpecCounterexample {
            args: Some(vec![ConvertedArg::Int(42)]),
            status: ReplayStatus::StructuralOnly,
            path: vec![],
            branch_decisions: vec![],
            evidence: None,
            return_compared: None,
        };
        let json = serde_json::to_value(&ce).unwrap();
        // Flattened: status tag at top level, no "status" field wrapping
        assert_eq!(json["status"], "structural_only");
        assert_eq!(json["args"][0]["kind"], "int");
        assert_eq!(json["args"][0]["value"], 42);
        assert!(json.get("path").is_none()); // empty vector skipped

        let ce2 = SpecCounterexample {
            args: None,
            status: ReplayStatus::NotAttempted {
                reason: "missing assignment for `x`".into(),
            },
            path: vec![],
            branch_decisions: vec![],
            evidence: None,
            return_compared: None,
        };
        let json2 = serde_json::to_value(&ce2).unwrap();
        assert_eq!(json2["status"], "not_attempted");
        assert_eq!(json2["reason"], "missing assignment for `x`");
    }

    #[test]
    fn serde_spec_counterexample_roundtrip() {
        let ce = SpecCounterexample {
            args: Some(vec![ConvertedArg::Bool(true)]),
            status: ReplayStatus::Mismatch {
                detail: "branch diverged".into(),
            },
            path: vec![],
            branch_decisions: vec![],
            evidence: None,
            return_compared: None,
        };
        let json = serde_json::to_value(&ce).unwrap();
        let back: SpecCounterexample = serde_json::from_value(json).unwrap();
        assert_eq!(back, ce);
    }

    #[test]
    fn serde_pre_7b_json_without_evidence_still_decodes() {
        // JSON produced before Phase 7b has neither `evidence` nor
        // `branch_decisions`; both must default rather than fail.
        let old = serde_json::json!({
            "status": "structural_only",
            "args": [{ "kind": "int", "value": 7 }]
        });
        let ce: SpecCounterexample = serde_json::from_value(old).unwrap();
        assert_eq!(ce.status, ReplayStatus::StructuralOnly);
        assert!(ce.branch_decisions.is_empty());
        assert_eq!(ce.evidence, None);
    }

    #[test]
    fn serde_validated_evidence_labels() {
        let ce = SpecCounterexample {
            args: None,
            status: ReplayStatus::Validated,
            path: vec![],
            branch_decisions: vec![(1, true)],
            evidence: Some(ReplayEvidence::Unsteered),
            return_compared: None,
        };
        let json = serde_json::to_value(&ce).unwrap();
        assert_eq!(json["status"], "validated");
        assert_eq!(json["evidence"], "unsteered");
        assert_eq!(json["branch_decisions"], serde_json::json!([[1, true]]));
        let back: SpecCounterexample = serde_json::from_value(json).unwrap();
        assert_eq!(back, ce);
    }
}
