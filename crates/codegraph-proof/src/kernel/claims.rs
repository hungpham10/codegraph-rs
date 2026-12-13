//! Claim checkers over the proof IR.
//!
//! One bounded path enumeration feeds all five claims. Each claim is a predicate
//! over the enumerated paths, so the verdict and its evidence come from the same
//! data and stay reproducible.

use crate::ir::{CFGNodeKind, ExplorationBudget, IncompletenessReason, ProofIR};
use crate::{Claim, Evidence, EvidenceKind, PathStep, ProofStepKind};

/// Verdict of one claim check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimStatus {
    Proved,
    Refuted,
    Unknown,
}

/// Result of checking a claim.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: ClaimStatus,
    pub evidence: Vec<Evidence>,
    pub counterexample: Option<Vec<PathStep>>,
    pub incompleteness: Vec<IncompletenessReason>,
    pub paths_examined: usize,
    pub states_examined: usize,
}

impl Outcome {
    fn unknown(reason: IncompletenessReason, paths: usize, states: usize) -> Self {
        Self {
            status: ClaimStatus::Unknown,
            evidence: vec![],
            counterexample: None,
            incompleteness: vec![reason],
            paths_examined: paths,
            states_examined: states,
        }
    }

    fn proved(evidence: Vec<Evidence>, paths: usize, states: usize) -> Self {
        Self {
            status: ClaimStatus::Proved,
            evidence,
            counterexample: None,
            incompleteness: vec![],
            paths_examined: paths,
            states_examined: states,
        }
    }

    fn refuted(path: Vec<PathStep>, paths: usize, states: usize) -> Self {
        Self {
            status: ClaimStatus::Refuted,
            evidence: vec![],
            counterexample: Some(path),
            incompleteness: vec![],
            paths_examined: paths,
            states_examined: states,
        }
    }

    fn undecided(reasons: Vec<IncompletenessReason>, paths: usize, states: usize) -> Self {
        Self {
            status: ClaimStatus::Unknown,
            evidence: vec![],
            counterexample: None,
            incompleteness: reasons,
            paths_examined: paths,
            states_examined: states,
        }
    }
}

/// Enumerated path through the CFG.
#[derive(Debug, Clone)]
struct Path {
    nodes: Vec<usize>,
}

/// Bounded enumeration of simple paths with a per-node visit cap.
struct Enumeration {
    paths: Vec<Path>,
    reasons: Vec<IncompletenessReason>,
    states: usize,
}

fn enumerate(ir: &ProofIR, budget: ExplorationBudget) -> Enumeration {
    let entry = ir.entry_node();
    let mut out = Enumeration {
        paths: Vec::new(),
        reasons: Vec::new(),
        states: 0,
    };
    let mut counts = vec![0usize; ir.nodes.len()];
    let mut path = Vec::new();
    let mut steps = 0usize;

    walk(
        ir,
        entry,
        budget,
        &mut counts,
        &mut path,
        &mut steps,
        &mut out,
    );

    // Keep reasons unique and stable.
    out.reasons.sort_by_key(|r| *r as u8);
    out.reasons.dedup();
    out
}

fn walk(
    ir: &ProofIR,
    node: usize,
    budget: ExplorationBudget,
    counts: &mut [usize],
    path: &mut Vec<usize>,
    steps: &mut usize,
    out: &mut Enumeration,
) {
    if *steps >= budget.max_steps {
        out.reasons.push(IncompletenessReason::StepCap);
        return;
    }
    if path.len() >= budget.max_depth {
        out.reasons.push(IncompletenessReason::DepthCap);
        return;
    }
    if out.states >= budget.max_states {
        out.reasons.push(IncompletenessReason::StateCap);
        return;
    }
    if counts[node] >= budget.max_loop_iter {
        out.reasons.push(IncompletenessReason::LoopCap);
        return;
    }

    *steps += 1;
    out.states += 1;
    counts[node] += 1;
    path.push(node);

    let outgoing = ir.outgoing(node);
    let terminal = outgoing.is_empty() || ir.nodes[node].kind == CFGNodeKind::Return;

    if terminal {
        out.paths.push(Path {
            nodes: path.clone(),
        });
    } else {
        let targets: Vec<usize> = outgoing.iter().map(|e| e.to).collect();
        for to in targets {
            walk(ir, to, budget, counts, path, steps, out);
        }
    }

    path.pop();
    counts[node] -= 1;
}

/// Node index of a call to `symbol`, if the chain resolved one.
fn symbol_node(ir: &ProofIR, symbol: u64) -> Option<usize> {
    ir.node_for_symbol(symbol)
}

/// Evidence step for one CFG node.
fn step(ir: &ProofIR, node: usize, file: &str) -> PathStep {
    let n = &ir.nodes[node];
    let call = ir.call_sites.iter().find(|c| c.chain_pos == n.chain_pos);
    let label = ir.branch_labels.iter().find(|b| b.chain_pos == n.chain_pos);

    PathStep {
        step_kind: step_kind(n.kind),
        chain_pos: n.chain_pos,
        symbol_id: call.map(|c| c.callee_id).unwrap_or(0),
        symbol_name: call.map(|c| c.callee_name.clone()).unwrap_or_default(),
        file: file.to_string(),
        line: n.line,
        marker: Some(marker_name(n.kind).to_string()),
        condition: label.map(|b| b.label.clone()),
    }
}

fn steps_for(ir: &ProofIR, path: &Path, file: &str) -> Vec<PathStep> {
    path.nodes.iter().map(|&n| step(ir, n, file)).collect()
}

fn step_kind(kind: CFGNodeKind) -> ProofStepKind {
    match kind {
        CFGNodeKind::Call => ProofStepKind::Call,
        CFGNodeKind::Return => ProofStepKind::Return,
        CFGNodeKind::BranchIfTrue | CFGNodeKind::BranchIfFalse | CFGNodeKind::BranchEnd => {
            ProofStepKind::Branch
        }
        CFGNodeKind::LoopHeader | CFGNodeKind::LoopBack => ProofStepKind::Loop,
        CFGNodeKind::Throw => ProofStepKind::Throw,
        CFGNodeKind::CatchStart => ProofStepKind::Catch,
        CFGNodeKind::FinallyStart => ProofStepKind::FinallyEnter,
        CFGNodeKind::FinallyEnd => ProofStepKind::FinallyExit,
        CFGNodeKind::Entry => ProofStepKind::Enter,
        _ => ProofStepKind::Statement,
    }
}

fn marker_name(kind: CFGNodeKind) -> &'static str {
    match kind {
        CFGNodeKind::Entry => "ENTRY",
        CFGNodeKind::Call => "CALL",
        CFGNodeKind::Return => "RETURN",
        CFGNodeKind::BranchIfTrue => "IF_TRUE",
        CFGNodeKind::BranchIfFalse => "IF_FALSE",
        CFGNodeKind::BranchEnd => "BRANCH_END",
        CFGNodeKind::LoopHeader => "LOOP",
        CFGNodeKind::LoopBack => "LOOP_BACK",
        CFGNodeKind::SwitchCase => "SWITCH_CASE",
        CFGNodeKind::SwitchEnd => "SWITCH_END",
        CFGNodeKind::Throw => "THROW",
        CFGNodeKind::TryStart => "TRY_START",
        CFGNodeKind::TryEnd => "TRY_END",
        CFGNodeKind::CatchStart => "CATCH_START",
        CFGNodeKind::FinallyStart => "FINALLY_START",
        CFGNodeKind::FinallyEnd => "FINALLY_END",
        CFGNodeKind::Statement => "STMT",
    }
}

/// Check `claim` against `ir` with optional environment models for unresolved calls.
pub fn check_claim(
    ir: &ProofIR,
    claim: &Claim,
    budget: ExplorationBudget,
    file: &str,
    env_models: &[crate::EnvironmentModel],
) -> (Outcome, Vec<crate::Assumption>) {
    let e = enumerate(ir, budget);
    let paths = e.paths.len();
    let states = e.states;

    let outcome = match claim {
        Claim::Reachable { target_id, .. } => match symbol_node(ir, *target_id) {
            None => Outcome::unknown(IncompletenessReason::StateCap, paths, states),
            Some(target) => {
                let hit = e.paths.iter().find(|p| p.nodes.contains(&target));
                match hit {
                    Some(p) => Outcome::proved(
                        vec![Evidence {
                            kind: EvidenceKind::ExistingWitness,
                            description: format!("path reaches {}", target_id),
                            path: steps_for(ir, p, file),
                        }],
                        paths,
                        states,
                    ),
                    None if e.reasons.is_empty() => {
                        Outcome::refuted(vec![step(ir, ir.entry_node(), file)], paths, states)
                    }
                    None => Outcome::undecided(e.reasons, paths, states),
                }
            }
        },
        Claim::Unreachable { target_id, .. } => match symbol_node(ir, *target_id) {
            None => Outcome::unknown(IncompletenessReason::StateCap, paths, states),
            Some(target) => {
                let hit = e.paths.iter().find(|p| p.nodes.contains(&target));
                match hit {
                    Some(p) => Outcome::refuted(steps_for(ir, p, file), paths, states),
                    None if e.reasons.is_empty() => Outcome::proved(
                        vec![Evidence {
                            kind: EvidenceKind::UniversalWitness,
                            description: format!("no explored path reaches {}", target_id),
                            path: vec![],
                        }],
                        paths,
                        states,
                    ),
                    None => Outcome::undecided(e.reasons, paths, states),
                }
            }
        },
        Claim::GuardedReachability {
            target_id,
            guard_ids,
            ..
        } => {
            let target = match symbol_node(ir, *target_id) {
                Some(t) => t,
                None => {
                    return (
                        Outcome::unknown(IncompletenessReason::StateCap, paths, states),
                        Vec::new(),
                    )
                }
            };
            let guards: Vec<usize> = guard_ids
                .iter()
                .filter_map(|g| symbol_node(ir, *g))
                .collect();
            if guards.len() != guard_ids.len() {
                return (
                    Outcome::unknown(IncompletenessReason::StateCap, paths, states),
                    Vec::new(),
                );
            }

            let reaching: Vec<&Path> = e
                .paths
                .iter()
                .filter(|p| p.nodes.contains(&target))
                .collect();

            if reaching.is_empty() {
                let vacuous = if e.reasons.is_empty() {
                    Outcome::proved(
                        vec![Evidence {
                            kind: EvidenceKind::UniversalWitness,
                            description: format!(
                                "no path reaches {}; guard claim holds vacuously",
                                target_id
                            ),
                            path: vec![],
                        }],
                        paths,
                        states,
                    )
                } else {
                    Outcome::undecided(e.reasons, paths, states)
                };
                return (vacuous, Vec::new());
            }

            if let Some(bypass) = reaching
                .iter()
                .find(|p| !p.nodes.iter().any(|n| guards.contains(n)))
            {
                return (
                    Outcome::refuted(steps_for(ir, bypass, file), paths, states),
                    Vec::new(),
                );
            }

            if e.reasons.is_empty() {
                Outcome::proved(
                    vec![Evidence {
                        kind: EvidenceKind::UniversalWitness,
                        description: format!(
                            "all {} path(s) to {} pass a required guard",
                            reaching.len(),
                            target_id
                        ),
                        path: vec![],
                    }],
                    paths,
                    states,
                )
            } else {
                Outcome::undecided(e.reasons, paths, states)
            }
        }
        Claim::NoUnauthorizedReach {
            sensitive_ids,
            authorized_guard_ids,
            ..
        } => {
            let sensitive: Vec<usize> = sensitive_ids
                .iter()
                .filter_map(|s| symbol_node(ir, *s))
                .collect();
            let guards: Vec<usize> = authorized_guard_ids
                .iter()
                .filter_map(|g| symbol_node(ir, *g))
                .collect();
            if sensitive.len() != sensitive_ids.len() || guards.len() != authorized_guard_ids.len()
            {
                return (
                    Outcome::unknown(IncompletenessReason::StateCap, paths, states),
                    Vec::new(),
                );
            }

            // A sensitive call must be preceded by an authorized guard on the same path.
            if let Some(bypass) = e.paths.iter().find(|p| {
                p.nodes.iter().enumerate().any(|(i, n)| {
                    sensitive.contains(n) && !p.nodes[..i].iter().any(|g| guards.contains(g))
                })
            }) {
                return (
                    Outcome::refuted(steps_for(ir, bypass, file), paths, states),
                    Vec::new(),
                );
            }

            if e.reasons.is_empty() {
                Outcome::proved(
                    vec![Evidence {
                        kind: EvidenceKind::UniversalWitness,
                        description:
                            "no explored path reaches a sensitive call without an authorized guard"
                                .to_string(),
                        path: vec![],
                    }],
                    paths,
                    states,
                )
            } else {
                Outcome::undecided(e.reasons, paths, states)
            }
        }
        Claim::CallOrder {
            target_id,
            required_order,
            ..
        } => {
            let target = match symbol_node(ir, *target_id) {
                Some(t) => t,
                None => {
                    return (
                        Outcome::unknown(IncompletenessReason::StateCap, paths, states),
                        Vec::new(),
                    )
                }
            };
            let required: Vec<usize> = required_order
                .iter()
                .filter_map(|s| {
                    ir.call_sites
                        .iter()
                        .find(|c| c.callee_id == *s)
                        .map(|c| c.chain_pos)
                })
                .collect();
            if required.len() != required_order.len() {
                return (
                    Outcome::unknown(IncompletenessReason::StateCap, paths, states),
                    Vec::new(),
                );
            }

            let reaching: Vec<&Path> = e
                .paths
                .iter()
                .filter(|p| p.nodes.contains(&target))
                .collect();

            if reaching.is_empty() {
                let vacuous = if e.reasons.is_empty() {
                    Outcome::proved(
                        vec![Evidence {
                            kind: EvidenceKind::UniversalWitness,
                            description: format!(
                                "no path reaches {}; call-order claim holds vacuously",
                                target_id
                            ),
                            path: vec![],
                        }],
                        paths,
                        states,
                    )
                } else {
                    Outcome::undecided(e.reasons, paths, states)
                };
                return (vacuous, Vec::new());
            }

            for p in &reaching {
                let calls: Vec<usize> = p
                    .nodes
                    .iter()
                    .filter(|&&n| ir.nodes[n].kind == CFGNodeKind::Call)
                    .map(|&n| ir.nodes[n].chain_pos)
                    .collect();
                if !is_ordered_subsequence(&required, &calls) {
                    return (
                        Outcome::refuted(steps_for(ir, p, file), paths, states),
                        Vec::new(),
                    );
                }
            }

            if e.reasons.is_empty() {
                Outcome::proved(
                    vec![Evidence {
                        kind: EvidenceKind::UniversalWitness,
                        description: format!(
                            "all {} path(s) to {} follow the required call order",
                            reaching.len(),
                            target_id
                        ),
                        path: vec![],
                    }],
                    paths,
                    states,
                )
            } else {
                Outcome::undecided(e.reasons, paths, states)
            }
        }
    };

    // Environment models record provenance-bearing assumptions. Phase 3A does not
    // interpret them, so a modeled unresolved call that participates in the verdict
    // keeps the result `Unknown` instead of turning it into `Proved`.
    // An unmodeled unresolved call keeps the structural verdict: models are opt-in
    // declarations, and every real function calls external code.
    let mut assumptions = Vec::new();
    let mut affected: Vec<&str> = Vec::new();
    let mut matched: Vec<&crate::EnvironmentModel> = Vec::new();
    for model in env_models {
        if ir.call_sites.iter().any(|site| {
            crate::ir::is_unresolved_call_site(site) && site.callee_name == model.callee
        }) {
            matched.push(model);
        }
    }

    if !matched.is_empty() {
        for model in &matched {
            let affects = match claim {
                // Existential witness: only a call on a witness path can change the witness.
                Claim::Reachable { .. } => e.paths.iter().any(|p| {
                    p.nodes.iter().any(|&n| {
                        ir.call_sites.iter().any(|site| {
                            site.chain_pos == ir.nodes[n].chain_pos
                                && site.callee_name == model.callee
                        })
                    })
                }),
                // Universal claims: an unresolved modeled call anywhere in the explored
                // chain can hide or add behavior, so it always affects the verdict.
                _ => true,
            };
            if affects {
                affected.push(model.callee.as_str());
                assumptions.push(crate::Assumption {
                    source: model.source.clone(),
                    description: format!("environment model for {}", model.callee),
                    affects_proof: true,
                });
            }
        }
    }

    // Conservative status rule: a modeled call never yields `Proved`. A structural
    // counterexample survives only when its path does not contain the modeled call.
    let final_status = if assumptions.iter().any(|a| a.affects_proof) {
        match outcome.status {
            ClaimStatus::Refuted => {
                let polluted = outcome.counterexample.as_ref().is_some_and(|path| {
                    path.iter()
                        .any(|step| affected.contains(&step.symbol_name.as_str()))
                });
                if polluted {
                    ClaimStatus::Unknown
                } else {
                    ClaimStatus::Refuted
                }
            }
            ClaimStatus::Proved => ClaimStatus::Unknown,
            ClaimStatus::Unknown => ClaimStatus::Unknown,
        }
    } else {
        outcome.status
    };

    let mut out = Outcome {
        status: final_status,
        ..outcome
    };
    if out.status == ClaimStatus::Unknown && !assumptions.is_empty() {
        out.incompleteness
            .push(IncompletenessReason::EnvironmentModel);
        out.incompleteness.sort_by_key(|r| *r as u8);
        out.incompleteness.dedup();
    }

    (out, assumptions)
}

fn is_ordered_subsequence(needle: &[usize], haystack: &[usize]) -> bool {
    let mut i = 0;
    for &h in haystack {
        if i < needle.len() && needle[i] == h {
            i += 1;
        }
    }
    i == needle.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::{
        EffectType, FlowCall, FlowResult, ResolutionKind, ScopeLevel, Symbol, SymbolKind,
        MARKER_BRANCH_END, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK, MARKER_RETURN,
    };

    fn call(position: usize, name: &str, id: Option<u64>) -> FlowCall {
        FlowCall {
            position,
            to_name: name.into(),
            to_id: id,
            line: position as u32 + 1,
            condition: None,
            into_var: None,
            effect: EffectType::None,
            effect_desc: None,
            args: vec![],
            is_new_var: false,
            resolved_via: ResolutionKind::Exact,
            candidate_names: vec![],
            candidate_ids: vec![],
        }
    }

    fn flow(chain: Vec<u64>, calls: Vec<FlowCall>) -> FlowResult {
        FlowResult {
            symbol: Symbol {
                id: 100,
                name: "entry".into(),
                kind: SymbolKind::Function,
                file: "e.rs".into(),
                line: 1,
                end_line: 30,
                signature: None,
                doc: None,
                annotations: vec![],
                language: "rust".into(),
                scope: ScopeLevel::Global,
                scope_id: 1,
                type_ref: 0,
                type_name: Some(String::new()),
                impl_trait: None,
                sig_key: Some(String::new()),
            },
            chain,
            chain_desc: vec![],
            calls,
            branch_labels: vec![],
        }
    }

    fn ir_of(flow: &FlowResult) -> ProofIR {
        crate::ir::normalize_flow_result(flow)
    }

    /// Guard dominates growth: [entry, guard, IF_TRUE, target, BRANCH_END, RETURN].
    fn guarded_flow(bypass: bool) -> FlowResult {
        if !bypass {
            return flow(
                vec![
                    100,
                    300,
                    MARKER_IF_TRUE,
                    200,
                    MARKER_BRANCH_END,
                    MARKER_RETURN,
                ],
                vec![call(1, "guard", Some(300)), call(3, "target", Some(200))],
            );
        }
        // [entry, IF_TRUE, IF_FALSE, guard, BRANCH_END, target, RETURN]
        // The false arm jumps from IF_FALSE to BRANCH_END, skipping the guard.
        flow(
            vec![
                100,
                MARKER_IF_TRUE,
                codegraph_core::MARKER_IF_FALSE,
                300,
                MARKER_BRANCH_END,
                200,
                MARKER_RETURN,
            ],
            vec![call(3, "guard", Some(300)), call(5, "target", Some(200))],
        )
    }

    fn budget() -> ExplorationBudget {
        ExplorationBudget::default()
    }

    #[test]
    fn reachable_is_proved() {
        let f = flow(vec![100, 200, MARKER_RETURN], vec![call(1, "t", Some(200))]);
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::Reachable {
                entry_id: 100,
                target_id: 200,
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Proved);
        assert!(out.counterexample.is_none());
    }

    #[test]
    fn missing_target_is_unknown() {
        let f = flow(vec![100, MARKER_RETURN], vec![]);
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::Reachable {
                entry_id: 100,
                target_id: 777,
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Unknown);
    }

    #[test]
    fn unreachable_is_refuted_when_path_exists() {
        let f = flow(vec![100, 200, MARKER_RETURN], vec![call(1, "t", Some(200))]);
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::Unreachable {
                entry_id: 100,
                target_id: 200,
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Refuted);
        assert!(out.counterexample.is_some());
    }

    #[test]
    fn guarded_reachability_proved_when_all_paths_hit_guard() {
        let f = guarded_flow(false);
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::GuardedReachability {
                entry_id: 100,
                target_id: 200,
                guard_ids: vec![300],
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Proved);
    }

    #[test]
    fn guarded_reachability_refuted_on_bypass() {
        let f = guarded_flow(true);
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::GuardedReachability {
                entry_id: 100,
                target_id: 200,
                guard_ids: vec![300],
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Refuted);
        let path = out.counterexample.expect("counterexample path");
        assert!(path.iter().any(|s| s.symbol_id == 200));
        assert!(!path.iter().any(|s| s.symbol_id == 300));
    }

    #[test]
    fn unauthorized_reach_is_refuted_when_guard_runs_after_sensitive_call() {
        let f = flow(
            vec![100, 200, 300, MARKER_RETURN],
            vec![call(1, "secret", Some(200)), call(2, "auth", Some(300))],
        );
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::NoUnauthorizedReach {
                entry_id: 100,
                sensitive_ids: vec![200],
                authorized_guard_ids: vec![300],
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Refuted);
    }

    #[test]
    fn authorized_reach_is_proved_when_guard_runs_first() {
        let f = flow(
            vec![100, 300, 200, MARKER_RETURN],
            vec![call(1, "auth", Some(300)), call(2, "secret", Some(200))],
        );
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::NoUnauthorizedReach {
                entry_id: 100,
                sensitive_ids: vec![200],
                authorized_guard_ids: vec![300],
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Proved);
    }

    #[test]
    fn call_order_violation_is_refuted() {
        let f = flow(
            vec![100, 200, 300, MARKER_RETURN],
            vec![call(1, "second", Some(200)), call(2, "first", Some(300))],
        );
        let ir = ir_of(&f);
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::CallOrder {
                entry_id: 100,
                target_id: 200,
                required_order: vec![300, 200],
            },
            budget(),
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Refuted);
    }

    #[test]
    fn loop_cap_is_reported_as_unknown_reason() {
        // entry -> LOOP -> body -> LOOP_BACK -> RETURN
        let f = flow(
            vec![100, MARKER_LOOP, 200, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![call(2, "body", Some(200))],
        );
        let ir = ir_of(&f);
        let tight = ExplorationBudget {
            max_loop_iter: 1,
            ..ExplorationBudget::default()
        };
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::Reachable {
                entry_id: 100,
                target_id: 200,
            },
            tight,
            "e.rs",
            &[],
        );
        // A witness is conclusive even under a cap.
        assert_eq!(out.status, ClaimStatus::Proved);

        // A cap hit leaves other iterations unexplored, so a universal claim
        // cannot be discharged: it must report the reason instead.
        let (out, _assumptions) = check_claim(
            &ir,
            &Claim::GuardedReachability {
                entry_id: 100,
                target_id: 200,
                guard_ids: vec![200],
            },
            tight,
            "e.rs",
            &[],
        );
        assert_eq!(out.status, ClaimStatus::Unknown);
        assert!(out.incompleteness.contains(&IncompletenessReason::LoopCap));
    }

    #[test]
    fn modeled_call_on_other_arm_preserves_counterexample() {
        // True arm reaches the target; the false arm calls the modeled external fn.
        // The counterexample for `Unreachable` is the arm that reaches the target.
        let f = flow(
            vec![
                100,
                MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_IF_FALSE,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![call(2, "target", Some(200)), call(4, "external_fn", None)],
        );
        let ir = ir_of(&f);
        let (out, assumptions) = check_claim(
            &ir,
            &Claim::Unreachable {
                entry_id: 100,
                target_id: 200,
            },
            budget(),
            "e.rs",
            &[crate::EnvironmentModel {
                callee: "external_fn".into(),
                returns: None,
                may_throw: false,
                effects: vec![],
                allowed_order: vec![],
                source: crate::AssumptionSource::LlmInferredModel,
            }],
        );
        assert_eq!(out.status, ClaimStatus::Refuted);
        assert_eq!(assumptions.len(), 1);
        assert!(assumptions[0].affects_proof);
    }

    #[test]
    fn ordered_subsequence_helper() {
        assert!(is_ordered_subsequence(&[1, 3], &[1, 2, 3]));
        assert!(!is_ordered_subsequence(&[3, 1], &[1, 2, 3]));
    }
}
