//! Proof checking layer for CodeGraph flow graphs.
//!
//! Checks a structured claim against the indexed control-flow graph and returns
//! `proved`, `refuted`, or `unknown` with evidence. `unknown` carries an explicit
//! reason, so an incomplete exploration is never reported as a proof.

pub mod contract;
pub mod coverage;
pub mod ir;
pub mod kernel;
pub mod replay;
pub mod solver;
pub mod spec;
pub mod symbolic;
pub mod theory;
pub mod vacuity;
pub mod vc;

use codegraph_core::{Error, FlowResult, Result, TraceAction};
use codegraph_graph::FlowStepKind;
use serde::{Deserialize, Serialize};

pub use contract::{lower_contract, summarize, Contract, ContractSummary, LoopClause};
pub use ir::{ExplorationBudget, IncompletenessReason};
pub use replay::{
    branch_decisions, format_proof_report, ConversionError, ConvertedArg, ReplayEvidence,
    ReplayStatus, SpecCounterexample,
};
pub use solver::{SolverConfig, SolverSelection, VcResult};
pub use spec::{CallSummary, Expr, LocatedExpr, LoopInvariant, Param, Sort, Spec, SpecError};
pub use theory::{Definition, ObligationDef};
pub use vacuity::{check_contract, VacuityIssue, VacuityReport};
pub use vc::{
    SpecGap, SpecProof, SpecRequirement, UnsupportedFeature, VcKind, VcNodeRef, VcOutcome,
    VerificationCondition,
};

/// Unified step kind for evidence paths.
///
/// Wraps the three existing step vocabularies instead of inventing a fourth one:
/// marker ids stay a serialization contract, `TraceAction` describes backward
/// traces, and `FlowStepKind` describes forward exploration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofStepKind {
    Call,
    Return,
    Branch,
    Loop,
    Throw,
    Catch,
    FinallyEnter,
    FinallyExit,
    Unwind,
    Uncaught,
    Enter,
    Exit,
    Statement,
}

impl ProofStepKind {
    pub fn from_trace_action(action: TraceAction) -> Self {
        match action {
            TraceAction::Call => Self::Call,
            TraceAction::Return => Self::Return,
            TraceAction::Throw | TraceAction::Assert => Self::Throw,
            TraceAction::Branch => Self::Branch,
            TraceAction::Loop => Self::Loop,
            TraceAction::Statement => Self::Statement,
        }
    }

    pub fn from_flow_step_kind(kind: FlowStepKind) -> Self {
        match kind {
            FlowStepKind::Enter => Self::Enter,
            FlowStepKind::Call => Self::Call,
            FlowStepKind::Return => Self::Return,
            FlowStepKind::Branch => Self::Branch,
            FlowStepKind::Loop => Self::Loop,
            FlowStepKind::Throw => Self::Throw,
            FlowStepKind::Catch => Self::Catch,
            FlowStepKind::FinallyEnter => Self::FinallyEnter,
            FlowStepKind::FinallyExit => Self::FinallyExit,
            FlowStepKind::Unwind => Self::Unwind,
            FlowStepKind::Uncaught => Self::Uncaught,
            FlowStepKind::Exit => Self::Exit,
        }
    }
}

/// Uniform conversion into [`ProofStepKind`].
pub trait IntoProofStepKind {
    fn into_proof_step_kind(self) -> ProofStepKind;
}

impl IntoProofStepKind for TraceAction {
    fn into_proof_step_kind(self) -> ProofStepKind {
        ProofStepKind::from_trace_action(self)
    }
}

impl IntoProofStepKind for FlowStepKind {
    fn into_proof_step_kind(self) -> ProofStepKind {
        ProofStepKind::from_flow_step_kind(self)
    }
}

/// One step of an evidence path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathStep {
    pub step_kind: ProofStepKind,
    pub chain_pos: usize,
    pub symbol_id: u64,
    pub symbol_name: String,
    pub file: String,
    pub line: u32,
    pub marker: Option<String>,
    pub condition: Option<String>,
}

/// Claim kinds supported by the kernel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum Claim {
    /// Every path from `entry_id` to `target_id` passes through one of `guard_ids`.
    GuardedReachability {
        entry_id: u64,
        target_id: u64,
        guard_ids: Vec<u64>,
    },
    /// No path reaches `sensitive_ids` without passing one of `authorized_guard_ids`.
    NoUnauthorizedReach {
        entry_id: u64,
        sensitive_ids: Vec<u64>,
        authorized_guard_ids: Vec<u64>,
    },
    /// `target_id` is reachable from `entry_id`.
    Reachable { entry_id: u64, target_id: u64 },
    /// `target_id` is not reachable from `entry_id`.
    Unreachable { entry_id: u64, target_id: u64 },
    /// Every path to `target_id` calls `required_order` as an ordered subsequence.
    CallOrder {
        entry_id: u64,
        target_id: u64,
        required_order: Vec<u64>,
    },
    /// Spec-only check: no graph property, the spec lives in `ProofInput.spec`.
    Spec { entry_id: u64 },
}

impl Claim {
    pub fn entry_id(&self) -> u64 {
        match self {
            Claim::GuardedReachability { entry_id, .. }
            | Claim::NoUnauthorizedReach { entry_id, .. }
            | Claim::Reachable { entry_id, .. }
            | Claim::Unreachable { entry_id, .. }
            | Claim::CallOrder { entry_id, .. } => *entry_id,
            Claim::Spec { entry_id } => *entry_id,
        }
    }
}

/// Input to the checker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofInput {
    pub claim: Claim,
    /// Budget overrides; defaults to [`ExplorationBudget::default`].
    pub budget: Option<ExplorationBudget>,
    /// File label used in evidence paths.
    pub file: Option<String>,
    #[serde(default)]
    pub environment_models: Vec<EnvironmentModel>,
    /// Optional functional specification checked by the symbolic executor.
    #[serde(default)]
    pub spec: Option<Spec>,
}

impl ProofInput {
    pub fn new(claim: Claim) -> Self {
        Self {
            claim,
            budget: None,
            file: None,
            environment_models: Vec::new(),
            spec: None,
        }
    }

    pub fn with_budget(mut self, budget: ExplorationBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_environment_models(mut self, models: Vec<EnvironmentModel>) -> Self {
        self.environment_models = models;
        self
    }

    pub fn with_spec(mut self, spec: Spec) -> Self {
        self.spec = Some(spec);
        self
    }
}

/// Proof verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProofStatus {
    Proved,
    Refuted,
    Unknown,
}

/// Evidence supporting a verdict.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub description: String,
    pub path: Vec<PathStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Every explored path satisfies the claim.
    UniversalWitness,
    /// One explored path satisfies the claim.
    ExistingWitness,
    /// A path that violates the claim.
    Counterexample,
}

/// What the run explored and what it skipped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompletenessReport {
    pub fully_explored: bool,
    pub budget_exhausted: bool,
    pub reasons: Vec<IncompletenessReason>,
    pub paths_examined: usize,
    pub states_examined: usize,
}

/// A refuted claim, with the path that violates it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Counterexample {
    pub claim: Claim,
    pub path: Vec<PathStep>,
}

/// Provenance of an assumption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssumptionSource {
    /// Observed from the graph (e.g., reachability, call edge exists).
    GraphFact,
    /// Explicitly provided by a human/developer.
    UserContract,
    /// Inferred by an LLM — explicitly untrusted.
    LlmInferredModel,
    /// Derived from structural over/under-approximation.
    StructuralApproximation,
    /// Placeholder for semantics not yet implemented (arithmetic, memory, ...).
    MissingSemantics,
}

/// An assumption recorded during proof checking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assumption {
    pub source: AssumptionSource,
    pub description: String,
    pub affects_proof: bool,
}

/// Environment model for an external/unresolved call.
/// All fields are opaque strings in Phase 3A; future phases may parse them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentModel {
    pub callee: String,
    #[serde(default)]
    pub returns: Option<String>,
    #[serde(default)]
    pub may_throw: bool,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub allowed_order: Vec<String>,
    pub source: AssumptionSource,
}

/// Environment-model diagnostics for one proof check.
#[derive(Debug, Clone, Default)]
pub struct ModelReport {
    pub assumptions: Vec<Assumption>,
    /// Models that matched no call site or did not affect this verdict.
    pub unused: Vec<String>,
}

/// Output of the checker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofOutput {
    pub status: ProofStatus,
    pub claim: Claim,
    pub evidence: Vec<Evidence>,
    pub completeness: CompletenessReport,
    pub counterexample: Option<Counterexample>,
    #[serde(default)]
    pub assumptions: Vec<Assumption>,
    #[serde(default)]
    pub unused_models: Vec<String>,
    /// Separate spec-level result; never merged with the graph claim status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<SpecProof>,
    /// Human-readable proof report (spec only). Generated when a spec is supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

/// Entry point for the proof kernel.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProofChecker {
    /// Backend selected for spec obligations.
    solver: solver::SolverSelection,
    /// Per-query solver limits.
    solver_config: SolverConfig,
}

impl ProofChecker {
    /// Checker that uses whichever solver backend was compiled in.
    pub fn new() -> Self {
        Self {
            solver: solver::SolverSelection::Auto,
            solver_config: SolverConfig::default(),
        }
    }

    /// Checker with an explicit backend and limits.
    pub fn with_solver(selection: solver::SolverSelection, config: SolverConfig) -> Self {
        Self {
            solver: selection,
            solver_config: config,
        }
    }

    /// Selected backend for this checker.
    pub fn solver_selection(&self) -> solver::SolverSelection {
        self.solver
    }

    /// Check a claim against an already-computed flow result.
    pub fn check_with_flow(&self, input: &ProofInput, flow: &FlowResult) -> Result<ProofOutput> {
        if input.claim.entry_id() != flow.symbol.id {
            return Err(Error::Invalid(format!(
                "claim entry_id {} does not match flow symbol {}",
                input.claim.entry_id(),
                flow.symbol.id
            )));
        }

        validate_environment_models(&input.environment_models)?;

        ir::validate_chain(&flow.chain).map_err(|e| Error::Invalid(e.to_string()))?;

        let ir = ir::normalize_flow_result(flow);
        let budget = input.budget.unwrap_or_default();
        let file = input.file.clone().unwrap_or_default();

        // Spec verification is independent of the graph claim verdict.
        // Theory calls are macro-expanded before validation so the solver
        // only sees the core expression fragment.
        let expanded_spec = match &input.spec {
            Some(spec) => Some(
                theory::expand_spec(spec)
                    .map_err(|e| Error::Invalid(format!("invalid spec: {e}")))?,
            ),
            None => None,
        };
        let mut spec_proof = match (&expanded_spec, &input.claim) {
            (Some(spec), _) => {
                spec.validate(&ir)
                    .map_err(|e| Error::Invalid(format!("invalid spec: {e}")))?;
                Some(symbolic::verify(&ir, spec))
            }
            (None, Claim::Spec { .. }) => {
                return Err(Error::Invalid(
                    "Claim::Spec requires a specification in ProofInput.spec".into(),
                ));
            }
            (None, _) => None,
        };

        // If we have a spec, run the solver on obligation VCs.
        if let Some(ref mut proof) = spec_proof {
            let mut solver = solver::make_solver_for(self.solver, self.solver_config);

            // Sort environment from the declared parameters. Unknown sorts are
            // translated as integers so opaque values stay representable.
            let mut sort_env = spec::SortEnv::new();
            for param in &input.spec.as_ref().expect("spec is present").params {
                sort_env.insert(param.name.clone(), param.sort);
            }

            // `outcomes` holds one entry per obligation VC, in VC order.
            let obligation_indices: Vec<usize> = proof
                .vcs
                .iter()
                .enumerate()
                .filter(|(_, vc)| vc.kind.is_obligation())
                .map(|(index, _)| index)
                .collect();

            let mut children = Vec::new();
            for (outcome_index, &vc_index) in obligation_indices.iter().enumerate() {
                let vc = &proof.vcs[vc_index];
                let checked =
                    solver::check_obligation(&mut solver, &vc.assumptions, &vc.goal, &sort_env);

                let Some(outcome) = proof.outcomes.get_mut(outcome_index) else {
                    continue;
                };
                let previous_reason = outcome.reason;
                outcome.status = status_of(checked.result.status);
                outcome.model = checked.result.model.clone();
                outcome.reason = solver_reason(checked.result.reason, previous_reason);

                for child in checked.children {
                    children.push(VcOutcome {
                        kind: vc.kind,
                        status: status_of(child.result.status),
                        reason: solver_reason(child.result.reason, None),
                        at: vc.at,
                        model: child.result.model,
                        child_of: Some(vc_index),
                        replay: None,
                    });
                }
            }
            proof.outcomes.extend(children);

            // Aggregate obligation outcomes, but never let an incomplete
            // exploration produce `Proved`: unsupported theory expansions,
            // missing branch/loop predicates, and unsupported loop updates are
            // recorded as unsupported features. A concrete refutation still
            // wins, because it names a reachable failing path.
            let obligation_outcomes: Vec<ProofStatus> = proof.outcomes[..obligation_indices.len()]
                .iter()
                .map(|outcome| outcome.status)
                .collect();

            proof.status = if obligation_outcomes.contains(&ProofStatus::Refuted) {
                ProofStatus::Refuted
            } else if obligation_outcomes.is_empty()
                || !proof.unsupported.is_empty()
                || !obligation_outcomes
                    .iter()
                    .all(|s| *s == ProofStatus::Proved)
            {
                ProofStatus::Unknown
            } else {
                ProofStatus::Proved
            };
        }

        // Attach replay results to refuted spec obligations.
        if let (Some(proof), Some(spec)) = (spec_proof.as_mut(), expanded_spec.as_ref()) {
            replay::attach_to_spec_proof(proof, spec, &ir, &file);
        }

        // Spec-only check: no graph property to decide.
        if matches!(input.claim, Claim::Spec { .. }) {
            let completeness = spec_proof
                .as_ref()
                .map(|proof| proof.completeness.clone())
                .unwrap_or_default();
            let assumptions = spec_proof
                .as_ref()
                .map(|proof| proof.assumptions.clone())
                .unwrap_or_default();
            let report = spec_proof.as_ref().map(|p| {
                replay::format_proof_report(
                    &ProofOutput {
                        status: ProofStatus::Unknown,
                        claim: input.claim.clone(),
                        evidence: Vec::new(),
                        completeness: completeness.clone(),
                        counterexample: None,
                        assumptions: assumptions.clone(),
                        unused_models: Vec::new(),
                        spec: Some(p.clone()),
                        report: None,
                    },
                    &file,
                )
            });
            return Ok(ProofOutput {
                status: ProofStatus::Unknown,
                claim: input.claim.clone(),
                evidence: Vec::new(),
                completeness,
                counterexample: None,
                assumptions,
                unused_models: Vec::new(),
                spec: spec_proof,
                report,
            });
        }

        let (outcome, models) = kernel::claims::check_claim(
            &ir,
            &input.claim,
            budget,
            &file,
            &input.environment_models,
        );

        let status = match outcome.status {
            kernel::claims::ClaimStatus::Proved => ProofStatus::Proved,
            kernel::claims::ClaimStatus::Refuted => ProofStatus::Refuted,
            kernel::claims::ClaimStatus::Unknown => ProofStatus::Unknown,
        };

        let counterexample = outcome.counterexample.clone().map(|path| Counterexample {
            claim: input.claim.clone(),
            path,
        });

        // Only exploration caps mean the budget ran out; unsupported features
        // and missing symbols are semantic gaps, not budget exhaustion.
        let budget_exhausted = outcome
            .incompleteness
            .iter()
            .any(|reason| ExplorationBudget::is_cap_reason(*reason));

        let report = spec_proof.as_ref().map(|p| {
            replay::format_proof_report(
                &ProofOutput {
                    status,
                    claim: input.claim.clone(),
                    evidence: outcome.evidence.clone(),
                    completeness: CompletenessReport {
                        fully_explored: outcome.incompleteness.is_empty(),
                        budget_exhausted,
                        reasons: outcome.incompleteness.clone(),
                        paths_examined: outcome.paths_examined,
                        states_examined: outcome.states_examined,
                    },
                    counterexample: counterexample.clone(),
                    assumptions: models.assumptions.clone(),
                    unused_models: models.unused.clone(),
                    spec: Some(p.clone()),
                    report: None,
                },
                &file,
            )
        });

        Ok(ProofOutput {
            status,
            claim: input.claim.clone(),
            evidence: outcome.evidence,
            completeness: CompletenessReport {
                fully_explored: outcome.incompleteness.is_empty(),
                budget_exhausted,
                reasons: outcome.incompleteness,
                paths_examined: outcome.paths_examined,
                states_examined: outcome.states_examined,
            },
            counterexample,
            assumptions: models.assumptions,
            unused_models: models.unused,
            spec: spec_proof,
            report,
        })
    }
}

/// Map a solver satisfiability result onto a proof verdict.
fn status_of(result: solver::SatResult) -> ProofStatus {
    match result {
        solver::SatResult::Sat => ProofStatus::Refuted,
        solver::SatResult::Unsat => ProofStatus::Proved,
        solver::SatResult::Unknown => ProofStatus::Unknown,
    }
}

/// Map a solver reason onto an incompleteness reason.
///
/// A translation failure is reported as `SolverTranslationFailure` unless an
/// earlier phase already recorded a more specific reason (for example
/// `UnsupportedMemory`).
fn solver_reason(
    reason: Option<solver::SolverUnknownReason>,
    previous: Option<IncompletenessReason>,
) -> Option<IncompletenessReason> {
    use solver::SolverUnknownReason as Reason;
    match reason {
        None => None,
        Some(Reason::SolverUnavailable) => Some(IncompletenessReason::SolverUnavailable),
        Some(Reason::Timeout) => Some(IncompletenessReason::SolverTimeout),
        Some(Reason::ResourceLimit) => Some(IncompletenessReason::SolverResourceLimit),
        Some(Reason::DecompositionCap) => Some(IncompletenessReason::DecompositionCap),
        Some(Reason::TranslationFailure) => {
            Some(previous.unwrap_or(IncompletenessReason::SolverTranslationFailure))
        }
        Some(Reason::InternalError) => Some(IncompletenessReason::SolverUnavailable),
    }
}

/// Reject duplicate callees so model lookup stays deterministic.
fn validate_environment_models(models: &[EnvironmentModel]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for model in models {
        if model.callee.trim().is_empty() {
            return Err(Error::Invalid("environment model callee is empty".into()));
        }
        if !seen.insert(model.callee.as_str()) {
            return Err(Error::Invalid(format!(
                "duplicate environment model for {}",
                model.callee
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_trace_actions() {
        assert_eq!(
            TraceAction::Call.into_proof_step_kind(),
            ProofStepKind::Call
        );
        assert_eq!(
            TraceAction::Assert.into_proof_step_kind(),
            ProofStepKind::Throw
        );
        assert_eq!(
            TraceAction::Statement.into_proof_step_kind(),
            ProofStepKind::Statement
        );
    }

    #[test]
    fn maps_flow_step_kinds() {
        assert_eq!(
            FlowStepKind::Catch.into_proof_step_kind(),
            ProofStepKind::Catch
        );
        assert_eq!(
            FlowStepKind::Unwind.into_proof_step_kind(),
            ProofStepKind::Unwind
        );
        assert_eq!(
            FlowStepKind::Exit.into_proof_step_kind(),
            ProofStepKind::Exit
        );
    }

    #[test]
    fn rejects_entry_mismatch() {
        let flow = sample_flow();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 999,
            target_id: 200,
        });
        assert!(ProofChecker::new().check_with_flow(&input, &flow).is_err());
    }

    #[test]
    fn rejects_malformed_chain() {
        let mut flow = sample_flow();
        flow.chain = vec![100, codegraph_core::MARKER_IF_TRUE, 200];
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        });
        assert!(ProofChecker::new().check_with_flow(&input, &flow).is_err());
    }

    #[test]
    fn proves_reachable_claim() {
        let flow = sample_flow();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        });
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Proved);
        assert!(out.counterexample.is_none());
        assert!(out.completeness.fully_explored);
    }

    #[test]
    fn refutes_unreachable_claim() {
        let flow = sample_flow();
        let input = ProofInput::new(Claim::Unreachable {
            entry_id: 100,
            target_id: 200,
        });
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Refuted);
        assert!(out.counterexample.is_some());
    }

    fn sample_flow() -> FlowResult {
        flow_with_calls(
            vec![100, 200, codegraph_core::MARKER_RETURN],
            vec![(1, "target", Some(200))],
        )
    }

    fn flow_with_calls(chain: Vec<u64>, calls: Vec<(usize, &str, Option<u64>)>) -> FlowResult {
        use codegraph_core::{EffectType, ResolutionKind, ScopeLevel, Symbol, SymbolKind};
        FlowResult {
            symbol: Symbol {
                id: 100,
                name: "entry".into(),
                kind: SymbolKind::Function,
                file: "entry.rs".into(),
                line: 1,
                end_line: 10,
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
                module_path: None,
            },
            chain,
            chain_desc: vec![],
            calls: calls
                .into_iter()
                .map(|(position, name, to_id)| codegraph_core::FlowCall {
                    position,
                    to_name: name.into(),
                    to_id,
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
                })
                .collect(),
            branch_labels: vec![],
        }
    }

    fn model(callee: &str, source: AssumptionSource) -> EnvironmentModel {
        EnvironmentModel {
            callee: callee.into(),
            returns: None,
            may_throw: false,
            effects: vec![],
            allowed_order: vec![],
            source,
        }
    }

    /// Entry with an unresolved external call before a resolved target call.
    fn flow_with_external() -> FlowResult {
        flow_with_calls(
            vec![100, 0, 200, codegraph_core::MARKER_RETURN],
            vec![(1, "external_fn", None), (2, "target", Some(200))],
        )
    }

    #[test]
    fn inferred_model_downgrades_proved() {
        let flow = flow_with_external();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model(
            "external_fn",
            AssumptionSource::LlmInferredModel,
        )]);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Unknown);
        assert_eq!(out.assumptions.len(), 1);
        assert!(out.assumptions[0].affects_proof);
        assert_eq!(
            out.assumptions[0].source,
            AssumptionSource::LlmInferredModel
        );
        assert!(out
            .completeness
            .reasons
            .contains(&IncompletenessReason::EnvironmentModel));
    }

    #[test]
    fn graph_fact_model_is_still_unknown() {
        let flow = flow_with_external();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model("external_fn", AssumptionSource::GraphFact)]);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Unknown);
        assert_eq!(out.assumptions[0].source, AssumptionSource::GraphFact);
    }

    #[test]
    fn unmatched_model_is_reported_unused() {
        let flow = flow_with_external();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model("nowhere", AssumptionSource::LlmInferredModel)]);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Proved);
        assert!(out.assumptions.is_empty());
        assert_eq!(out.unused_models, vec!["nowhere".to_string()]);
    }

    #[test]
    fn duplicate_models_rejected() {
        let flow = flow_with_external();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![
            model("external_fn", AssumptionSource::LlmInferredModel),
            model("external_fn", AssumptionSource::UserContract),
        ]);

        assert!(ProofChecker::new().check_with_flow(&input, &flow).is_err());
    }

    #[test]
    fn empty_callee_rejected() {
        let flow = flow_with_external();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model("  ", AssumptionSource::LlmInferredModel)]);

        assert!(ProofChecker::new().check_with_flow(&input, &flow).is_err());
    }

    #[test]
    fn irrelevant_model_keeps_proved() {
        // Target on the then-arm; the modeled external call lives on the else-arm.
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_IF_FALSE,
                0,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200)), (4, "external_fn", None)],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model(
            "external_fn",
            AssumptionSource::LlmInferredModel,
        )]);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Proved);
        assert!(out.assumptions.is_empty());
        assert_eq!(out.unused_models, vec!["external_fn".to_string()]);
    }

    #[test]
    fn counterexample_independent_of_model_stays_refuted() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_IF_FALSE,
                0,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200)), (4, "external_fn", None)],
        );
        let input = ProofInput::new(Claim::Unreachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_environment_models(vec![model(
            "external_fn",
            AssumptionSource::LlmInferredModel,
        )]);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let counterexample = out.counterexample.expect("counterexample path");
        assert_eq!(
            out.status,
            ProofStatus::Refuted,
            "a modeled call on the opposite arm must not conceal a witness"
        );
        assert_eq!(out.assumptions.len(), 1);
        assert!(counterexample
            .path
            .iter()
            .all(|step| step.symbol_name != "external_fn"));
    }

    #[test]
    fn assumption_provenance_survives_serialization() {
        let assumption = Assumption {
            source: AssumptionSource::LlmInferredModel,
            description: "environment model for external_fn".into(),
            affects_proof: true,
        };
        let json = serde_json::to_value(&assumption).unwrap();
        assert_eq!(json["source"], "llmInferredModel");
        let back: Assumption = serde_json::from_value(json).unwrap();
        assert_eq!(back.source, AssumptionSource::LlmInferredModel);
    }

    #[test]
    fn proof_output_decodes_without_new_fields() {
        let json = serde_json::json!({
            "status": "proved",
            "claim": { "kind": "Reachable", "data": { "entry_id": 100, "target_id": 200 } },
            "evidence": [],
            "completeness": {
                "fully_explored": true,
                "budget_exhausted": false,
                "reasons": [],
                "paths_examined": 1,
                "states_examined": 1
            },
            "counterexample": null
        });
        let out: ProofOutput = serde_json::from_value(json).unwrap();
        assert!(out.assumptions.is_empty());
        assert!(out.unused_models.is_empty());
        assert!(out.spec.is_none());
    }

    // ── Phase 4: spec + straight-line symbolic execution ──

    fn var(name: &str) -> Expr {
        Expr::Var(name.into())
    }

    fn bool_expr(value: bool) -> Expr {
        Expr::Bool(value)
    }

    fn spec_with(located_at: u32) -> Spec {
        Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(32),
            }],
            ret: Sort::Unknown,
            pre: vec![Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(0)))],
            post: vec![Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(0)))],
            asserts: vec![LocatedExpr {
                at: located_at,
                expr: Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(0))),
                source: AssumptionSource::UserContract,
            }],
            calls: std::collections::BTreeMap::from([(
                "target".to_string(),
                CallSummary::default(),
            )]),
            ..Spec::default()
        }
    }

    #[test]
    fn spec_straight_line_emits_pre_assert_and_post() {
        // entry, CALL_ENTER, target, CALL_EXIT, <statement at 4>, RETURN
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_CALL_ENTER,
                200,
                codegraph_core::MARKER_CALL_EXIT,
                0,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec_with(4));

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        // Graph claim stays a graph claim.
        assert_eq!(out.status, ProofStatus::Proved);
        let proof = out.spec.expect("spec proof");
        // The assert and postcondition follow from `pre: x >= 0`, so a solver
        // proves the spec; without one every obligation stays unknown.
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
            assert!(proof
                .outcomes
                .iter()
                .all(|o| o.status == ProofStatus::Proved));
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
            assert!(proof
                .outcomes
                .iter()
                .all(|o| o.status == ProofStatus::Unknown));
        }
        let kinds: Vec<VcKind> = proof.vcs.iter().map(|vc| vc.kind).collect();
        assert!(kinds.contains(&VcKind::PreCondition));
        assert!(kinds.contains(&VcKind::Assertion));
        assert!(kinds.contains(&VcKind::PostCondition));
        assert!(proof.unsupported.is_empty());
        assert!(proof.completeness.fully_explored);
    }

    #[test]
    fn spec_branch_emits_split_and_join_obligations() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec_with(2));

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert_eq!(proof.status, ProofStatus::Unknown);
        let kinds: Vec<VcKind> = proof.vcs.iter().map(|vc| vc.kind).collect();
        assert!(kinds.contains(&VcKind::BranchTrue));
        assert!(kinds.contains(&VcKind::BranchFalse));
        assert!(kinds.contains(&VcKind::BranchJoin));
        // No branch predicate in the spec: the obligation is undecidable.
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
        assert!(!proof.completeness.fully_explored);
        assert!(!proof.completeness.budget_exhausted);
    }

    #[test]
    fn spec_loop_without_invariant_is_structural_only() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_LOOP,
                200,
                codegraph_core::MARKER_LOOP_BACK,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec_with(2));

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert_eq!(proof.status, ProofStatus::Unknown);
        // The loop is walked once; without a spec guard the condition is missing.
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
    }

    #[test]
    fn unsupported_branch_guard_keeps_spec_unknown() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                0,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![],
        );
        let spec = Spec {
            branch_conditions: vec![LocatedExpr {
                at: 1,
                expr: Expr::Call {
                    name: "nope".into(),
                    args: vec![],
                },
                source: AssumptionSource::UserContract,
            }],
            post: vec![Expr::Bool(true)],
            ..Spec::default()
        };
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert_eq!(
            proof.status,
            ProofStatus::Unknown,
            "an unsupported guard must not let a trivially true postcondition count as proved"
        );
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.description.contains("unknown theory definition")));
    }

    #[test]
    fn unsupported_loop_update_is_reported() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_LOOP,
                0,
                codegraph_core::MARKER_LOOP_BACK,
                codegraph_core::MARKER_RETURN,
            ],
            vec![],
        );
        let spec = Spec {
            loop_conditions: vec![LocatedExpr {
                at: 1,
                expr: Expr::Bool(true),
                source: AssumptionSource::UserContract,
            }],
            loops: vec![LoopInvariant {
                at: 1,
                invariant: Expr::Bool(true),
                decreases: None,
                modified: vec![],
                updates: vec![(
                    "x".into(),
                    Expr::Call {
                        name: "nope".into(),
                        args: vec![],
                    },
                )],
            }],
            post: vec![Expr::Bool(true)],
            ..Spec::default()
        };
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.description.contains("unknown theory definition")));
    }

    #[test]
    fn spec_missing_contract_is_reported() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_CALL_ENTER,
                200,
                codegraph_core::MARKER_CALL_EXIT,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let mut spec = spec_with(3);
        spec.calls.clear();
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::MissingContract));
    }

    #[test]
    fn spec_arithmetic_keeps_vc_and_reports_unsupported() {
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);
        let mut spec = spec_with(1);
        spec.asserts[0].expr = Expr::Eq(
            Box::new(Expr::Add(Box::new(var("x")), Box::new(Expr::Int(1)))),
            Box::new(Expr::Int(2)),
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        assert!(proof.vcs.iter().any(|vc| vc.kind == VcKind::Assertion));
        if cfg!(feature = "solver-z3") {
            // `x + 1 == 2` does not follow from `x >= 0`, so the solver refutes it.
            assert!(proof.unsupported.is_empty());
            assert_eq!(proof.status, ProofStatus::Refuted);
            let assertion = proof
                .outcomes
                .iter()
                .find(|outcome| outcome.kind == VcKind::Assertion)
                .expect("assertion outcome");
            assert_eq!(assertion.status, ProofStatus::Refuted);
            assert!(assertion.model.is_some());
        } else {
            assert!(proof
                .unsupported
                .iter()
                .any(|u| u.reason == IncompletenessReason::UnsupportedArithmetic));
        }
    }

    #[test]
    fn spec_only_claim_needs_and_uses_spec() {
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);

        let missing = ProofInput::new(Claim::Spec { entry_id: 100 });
        assert!(ProofChecker::new()
            .check_with_flow(&missing, &flow)
            .is_err());

        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec_with(1));
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert_eq!(out.status, ProofStatus::Unknown);
        assert!(out.evidence.is_empty());
        let proof = out.spec.expect("spec proof");
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
        }
        assert!(proof.vcs.iter().any(|vc| vc.kind == VcKind::PreCondition));
    }

    #[test]
    fn spec_assert_at_unknown_position_is_rejected() {
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);
        let mut spec = spec_with(99);
        spec.asserts[0].at = 99;
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        assert!(ProofChecker::new().check_with_flow(&input, &flow).is_err());
    }

    #[test]
    fn explicit_none_selection_keeps_obligations_unknown() {
        let spec = spec_with_pre_and_assert(
            Expr::Gt(Box::new(var("x")), Box::new(Expr::Int(0))),
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(1))),
        );
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        let out = ProofChecker::with_solver(SolverSelection::None, SolverConfig::default())
            .check_with_flow(&input, &flow)
            .unwrap();
        let proof = out.spec.expect("spec proof");
        assert_eq!(proof.status, ProofStatus::Unknown);
        assert!(proof
            .outcomes
            .iter()
            .all(|outcome| outcome.reason == Some(IncompletenessReason::SolverUnavailable)));
    }

    #[test]
    fn z3_selection_without_feature_stays_unknown() {
        let spec = spec_with_pre_and_assert(
            Expr::Gt(Box::new(var("x")), Box::new(Expr::Int(0))),
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(1))),
        );
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        let out = ProofChecker::with_solver(SolverSelection::Z3, SolverConfig::default())
            .check_with_flow(&input, &flow)
            .unwrap();
        let proof = out.spec.expect("spec proof");
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
            assert!(proof
                .outcomes
                .iter()
                .all(|outcome| outcome.reason == Some(IncompletenessReason::SolverUnavailable)));
        }
    }

    #[test]
    fn spec_boolean_proof_decodes_from_json() {
        let value = serde_json::json!({
            "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
            "ret": { "sort": "bool" },
            "pre": [{ "kind": "var", "args": "x" }],
            "post": [{ "kind": "bool", "args": true }]
        });
        let spec: Spec = serde_json::from_value(value).unwrap();
        assert_eq!(spec.params.len(), 1);
        assert_eq!(spec.params[0].sort, Sort::Int(32));
        assert_eq!(spec.post, vec![bool_expr(true)]);
    }

    fn spec_with_pre_and_assert(pre: Expr, assertion: Expr) -> Spec {
        Spec {
            params: vec![Param {
                name: "x".into(),
                sort: Sort::Int(32),
            }],
            pre: vec![pre],
            asserts: vec![LocatedExpr {
                at: 1,
                expr: assertion,
                source: AssumptionSource::UserContract,
            }],
            ..Spec::default()
        }
    }

    fn spec_only_check(spec: Spec) -> SpecProof {
        let flow = flow_with_calls(vec![100, 0, codegraph_core::MARKER_RETURN], vec![]);
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec);
        ProofChecker::new()
            .check_with_flow(&input, &flow)
            .unwrap()
            .spec
            .expect("spec proof")
    }

    #[test]
    fn solver_handles_modulo_and_power() {
        // x % 3 >= 0 holds for every integer; 2^3 == 8 is ground arithmetic.
        let spec = spec_with_pre_and_assert(
            Expr::Ge(
                Box::new(Expr::Mod(Box::new(var("x")), Box::new(Expr::Int(3)))),
                Box::new(Expr::Int(0)),
            ),
            Expr::Eq(
                Box::new(Expr::Pow(Box::new(Expr::Int(2)), Box::new(Expr::Int(3)))),
                Box::new(Expr::Int(8)),
            ),
        );
        let proof = spec_only_check(spec);
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
        }
    }

    #[test]
    fn solver_proves_implication_from_precondition() {
        let spec = spec_with_pre_and_assert(
            Expr::Gt(Box::new(var("x")), Box::new(Expr::Int(0))),
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(1))),
        );
        let proof = spec_only_check(spec);
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
            assert!(proof
                .outcomes
                .iter()
                .all(|o| o.reason == Some(IncompletenessReason::SolverUnavailable)));
        }
    }

    #[test]
    fn solver_refutes_and_reports_model() {
        let spec = spec_with_pre_and_assert(
            Expr::Gt(Box::new(var("x")), Box::new(Expr::Int(0))),
            Expr::Lt(Box::new(var("x")), Box::new(Expr::Int(0))),
        );
        let proof = spec_only_check(spec);
        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Refuted);
            let assertion = proof
                .outcomes
                .iter()
                .find(|o| o.kind == VcKind::Assertion)
                .expect("assertion outcome");
            assert_eq!(assertion.status, ProofStatus::Refuted);
            let model = assertion.model.as_ref().expect("counterexample model");
            match model.values.get("x") {
                Some(crate::solver::ModelValue::Int(value)) => assert!(*value > 0),
                other => panic!("expected integer assignment for x, got {other:?}"),
            }
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
        }
    }

    #[test]
    fn structural_vcs_never_produce_solver_outcomes() {
        // `if` with no spec predicate: BranchTrue/BranchFalse/BranchJoin VCs exist,
        // but none of them is an obligation checked by the solver.
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Spec { entry_id: 100 }).with_spec(spec_with(2));
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        let obligations = proof
            .vcs
            .iter()
            .filter(|vc| vc.kind.is_obligation())
            .count();
        let parent_outcomes = proof
            .outcomes
            .iter()
            .filter(|outcome| outcome.child_of.is_none())
            .count();
        assert_eq!(obligations, parent_outcomes);
        assert!(proof
            .outcomes
            .iter()
            .all(|outcome| outcome.kind.is_obligation()));
    }

    #[test]
    fn solver_decomposes_conjunction_goal() {
        let post = Expr::And(vec![
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(1))),
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(2))),
        ]);
        let mut spec = spec_with(1);
        spec.pre = vec![Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(2)))];
        spec.asserts.clear();
        spec.post = vec![post];
        let proof = spec_only_check(spec);

        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Proved);
            let children: Vec<&VcOutcome> = proof
                .outcomes
                .iter()
                .filter(|outcome| outcome.child_of.is_some())
                .collect();
            assert_eq!(children.len(), 2);
            assert!(children.iter().all(|c| c.status == ProofStatus::Proved));
            assert!(children
                .iter()
                .all(|c| c.child_of.is_some_and(|index| index < proof.vcs.len())));
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
            let children: Vec<&VcOutcome> = proof
                .outcomes
                .iter()
                .filter(|outcome| outcome.child_of.is_some())
                .collect();
            assert_eq!(children.len(), 2);
            assert!(children.iter().all(|c| c.status == ProofStatus::Unknown));
        }
    }

    #[test]
    fn solver_decomposition_refuted_child_refutes_parent() {
        let post = Expr::And(vec![
            Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(0))),
            Expr::Lt(Box::new(var("x")), Box::new(Expr::Int(0))),
        ]);
        let mut spec = spec_with(1);
        spec.pre = vec![Expr::Ge(Box::new(var("x")), Box::new(Expr::Int(0)))];
        spec.asserts.clear();
        spec.post = vec![post];
        let proof = spec_only_check(spec);

        if cfg!(feature = "solver-z3") {
            assert_eq!(proof.status, ProofStatus::Refuted);
            let refuted_child = proof
                .outcomes
                .iter()
                .filter(|outcome| outcome.child_of.is_some())
                .find(|outcome| outcome.status == ProofStatus::Refuted)
                .expect("refuted child");
            assert!(refuted_child.model.is_some());
        } else {
            assert_eq!(proof.status, ProofStatus::Unknown);
            assert!(proof
                .outcomes
                .iter()
                .filter(|outcome| outcome.child_of.is_some())
                .all(|outcome| outcome.status == ProofStatus::Unknown));
        }
    }

    #[test]
    fn solver_decomposition_caps_child_count() {
        let conjuncts: Vec<Expr> = (1..=solver::MAX_DECOMPOSED_CHILDREN + 1)
            .map(|i| Expr::Gt(Box::new(var("x")), Box::new(Expr::Int(i as i64))))
            .collect();
        let mut spec = spec_with(1);
        spec.asserts.clear();
        spec.post = vec![Expr::And(conjuncts)];
        let proof = spec_only_check(spec);

        // The cap is applied before any solver query, so it holds in both builds.
        assert_eq!(proof.status, ProofStatus::Unknown);
        let post = proof
            .outcomes
            .iter()
            .find(|o| o.kind == VcKind::PostCondition)
            .expect("post outcome");
        assert_eq!(post.reason, Some(IncompletenessReason::DecompositionCap));
        assert!(proof
            .outcomes
            .iter()
            .all(|outcome| outcome.child_of.is_none()));
    }

    // ── Phase 7: replay tests (no solver required) ──

    fn replay_vc(assumptions: Vec<Expr>, at: usize) -> VerificationCondition {
        VerificationCondition {
            kind: VcKind::Assertion,
            goal: Expr::Bool(true),
            assumptions,
            at: VcNodeRef::at_pos(at),
            source: AssumptionSource::UserContract,
        }
    }

    fn branch_spec(predicate_at: Option<u32>) -> Spec {
        let mut spec = Spec::default();
        if let Some(at) = predicate_at {
            spec.branch_conditions = vec![LocatedExpr {
                at,
                expr: var("c"),
                source: AssumptionSource::UserContract,
            }];
        }
        spec
    }

    fn if_else_flow() -> FlowResult {
        // 0 entry, 1 IF_TRUE, 2 then-target, 3 IF_FALSE, 4 else-target, 5 BRANCH_END, 6 RETURN
        flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_IF_TRUE,
                200,
                codegraph_core::MARKER_IF_FALSE,
                300,
                codegraph_core::MARKER_BRANCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "then_target", Some(200)), (4, "else_target", Some(300))],
        )
    }

    #[test]
    fn replay_linear_walk_reaches_target() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_CALL_ENTER,
                200,
                codegraph_core::MARKER_CALL_EXIT,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let ir = ir::normalize_flow_result(&flow);
        let vc = replay_vc(Vec::new(), 4);
        let (status, path) = replay::GraphReplayer.replay(&ir, &vc, &Spec::default(), "entry.rs");
        assert_eq!(status, ReplayStatus::StructuralOnly);
        assert_eq!(path.len(), 5);
        assert_eq!(path.last().unwrap().chain_pos, 4);
        assert!(path
            .iter()
            .any(|step| step.symbol_name == "target" && step.step_kind == ProofStepKind::Call));
    }

    #[test]
    fn replay_then_arm_follows_recorded_predicate() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(vec![var("c")], 6);
        let (status, path) = replay::GraphReplayer.replay(&ir, &vc, &spec, "entry.rs");
        assert_eq!(status, ReplayStatus::StructuralOnly);
        let positions: Vec<usize> = path.iter().map(|step| step.chain_pos).collect();
        assert!(positions.contains(&2), "then arm visited: {positions:?}");
        assert!(!positions.contains(&4), "else arm skipped: {positions:?}");
    }

    #[test]
    fn branch_decisions_then_arm() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(vec![var("c")], 6);
        assert_eq!(replay::branch_decisions(&ir, &vc, &spec), vec![(1, true)]);
    }

    #[test]
    fn branch_decisions_else_arm() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(vec![Expr::Not(Box::new(var("c")))], 6);
        assert_eq!(replay::branch_decisions(&ir, &vc, &spec), vec![(1, false)]);
    }

    #[test]
    fn branch_decisions_undetermined_stops_without_recording() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(Vec::new(), 6);
        assert!(replay::branch_decisions(&ir, &vc, &spec).is_empty());
    }

    #[test]
    fn replay_else_arm_follows_negated_predicate() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(vec![Expr::Not(Box::new(var("c")))], 6);
        let (status, path) = replay::GraphReplayer.replay(&ir, &vc, &spec, "entry.rs");
        assert_eq!(status, ReplayStatus::StructuralOnly);
        let positions: Vec<usize> = path.iter().map(|step| step.chain_pos).collect();
        assert!(positions.contains(&4), "else arm visited: {positions:?}");
        assert!(!positions.contains(&2), "then arm skipped: {positions:?}");
    }

    #[test]
    fn replay_undetermined_branch_not_attempted() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(Vec::new(), 6);
        let (status, _) = replay::GraphReplayer.replay(&ir, &vc, &spec, "entry.rs");
        match status {
            ReplayStatus::NotAttempted { reason } => {
                assert!(reason.contains("chain position 1"), "{reason}");
            }
            other => panic!("expected NotAttempted, got {other:?}"),
        }
    }

    #[test]
    fn replay_missing_predicate_not_attempted() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let vc = replay_vc(vec![var("c")], 6);
        let (status, _) = replay::GraphReplayer.replay(&ir, &vc, &Spec::default(), "entry.rs");
        match status {
            ReplayStatus::NotAttempted { reason } => {
                assert!(reason.contains("no branch predicate"), "{reason}");
            }
            other => panic!("expected NotAttempted, got {other:?}"),
        }
    }

    #[test]
    fn replay_conflicting_assumptions_mismatch() {
        let flow = if_else_flow();
        let ir = ir::normalize_flow_result(&flow);
        let spec = branch_spec(Some(1));
        let vc = replay_vc(vec![var("c"), Expr::Not(Box::new(var("c")))], 6);
        let (status, _) = replay::GraphReplayer.replay(&ir, &vc, &spec, "entry.rs");
        assert!(matches!(status, ReplayStatus::Mismatch { .. }));
    }

    #[test]
    fn replay_switch_not_attempted() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_SWITCH_CASE,
                200,
                codegraph_core::MARKER_SWITCH_END,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let ir = ir::normalize_flow_result(&flow);
        let vc = replay_vc(Vec::new(), 4);
        let (status, _) = replay::GraphReplayer.replay(&ir, &vc, &Spec::default(), "entry.rs");
        match status {
            ReplayStatus::NotAttempted { reason } => {
                assert!(reason.contains("SWITCH_CASE"), "{reason}");
            }
            other => panic!("expected NotAttempted, got {other:?}"),
        }
    }

    #[test]
    fn replay_unreachable_target_mismatch() {
        let flow = flow_with_calls(vec![100, codegraph_core::MARKER_RETURN], vec![]);
        let ir = ir::normalize_flow_result(&flow);
        let vc = replay_vc(Vec::new(), 9);
        let (status, _) = replay::GraphReplayer.replay(&ir, &vc, &Spec::default(), "entry.rs");
        assert!(matches!(status, ReplayStatus::Mismatch { .. }));
    }

    #[cfg(feature = "solver-z3")]
    #[test]
    fn replay_refuted_postcondition_carries_structural_only() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_CALL_ENTER,
                200,
                codegraph_core::MARKER_CALL_EXIT,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let mut spec = spec_with(4);
        spec.post = vec![Expr::Lt(Box::new(var("x")), Box::new(Expr::Int(0)))];
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec);

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let proof = out.spec.expect("spec proof");
        let refuted = proof
            .outcomes
            .iter()
            .find(|o| o.kind == VcKind::PostCondition && o.status == ProofStatus::Refuted)
            .expect("refuted PostCondition");

        let replay = refuted.replay.as_ref().expect("replay attached");
        assert_eq!(replay.status, ReplayStatus::StructuralOnly);
        let args = replay.args.as_ref().expect("converted args");
        assert_eq!(args.len(), 1);
        assert!(matches!(args[0], ConvertedArg::Int(_)));
        assert!(!replay.path.is_empty());
        assert_eq!(
            replay.path.last().unwrap().chain_pos,
            refuted.at.chain_pos,
            "the replay must walk to the obligation's own location"
        );
    }

    #[test]
    fn replay_absent_without_refutation_and_old_json_decodes() {
        // Without a solver every obligation stays unknown; no replay is attached.
        let flow = flow_with_calls(
            vec![100, 200, codegraph_core::MARKER_RETURN],
            vec![(1, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec_with(2));

        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        if !cfg!(feature = "solver-z3") {
            let proof = out.spec.as_ref().expect("spec proof");
            assert!(proof.outcomes.iter().all(|o| o.replay.is_none()));
            let json = serde_json::to_value(&out).unwrap();
            assert!(json["spec"]["outcomes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o.get("replay").is_none()));
        }

        // Old JSON without replay still decodes.
        let json = serde_json::json!({
            "kind": "post_condition",
            "status": "unknown",
            "at": { "chain_pos": 2, "line": 3 }
        });
        let outcome: VcOutcome = serde_json::from_value(json).unwrap();
        assert!(outcome.replay.is_none());
    }

    #[test]
    fn report_present_when_spec_supplied() {
        let flow = flow_with_calls(
            vec![100, 200, codegraph_core::MARKER_RETURN],
            vec![(1, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec_with(2));
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let report = out.report.expect("report");
        assert!(report.contains("Proof Report"));
        assert!(report.contains("Spec proof status"));
        assert!(report.contains("structural evidence"));
    }

    #[cfg(feature = "solver-z3")]
    #[test]
    fn report_mentions_structural_only_for_refuted_spec() {
        let flow = flow_with_calls(
            vec![
                100,
                codegraph_core::MARKER_CALL_ENTER,
                200,
                codegraph_core::MARKER_CALL_EXIT,
                codegraph_core::MARKER_RETURN,
            ],
            vec![(2, "target", Some(200))],
        );
        let mut spec = spec_with(4);
        spec.post = vec![Expr::Lt(Box::new(var("x")), Box::new(Expr::Int(0)))];
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec);
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        let report = out.report.expect("report");
        assert!(report.contains("structural_only"), "{report}");
    }

    #[test]
    fn report_absent_for_graph_only_claim() {
        let flow = flow_with_calls(
            vec![100, 200, codegraph_core::MARKER_RETURN],
            vec![(1, "target", Some(200))],
        );
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        });
        let out = ProofChecker::new().check_with_flow(&input, &flow).unwrap();
        assert!(out.report.is_none());
        assert!(out.spec.is_none());
    }
}
