//! Proof checking layer for CodeGraph flow graphs.
//!
//! Checks a structured claim against the indexed control-flow graph and returns
//! `proved`, `refuted`, or `unknown` with evidence. `unknown` carries an explicit
//! reason, so an incomplete exploration is never reported as a proof.

pub mod ir;
pub mod kernel;

use codegraph_core::{Error, FlowResult, Result, TraceAction};
use codegraph_graph::FlowStepKind;
use serde::{Deserialize, Serialize};

pub use ir::{ExplorationBudget, IncompletenessReason};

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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

impl Claim {
    pub fn entry_id(&self) -> u64 {
        match self {
            Claim::GuardedReachability { entry_id, .. }
            | Claim::NoUnauthorizedReach { entry_id, .. }
            | Claim::Reachable { entry_id, .. }
            | Claim::Unreachable { entry_id, .. }
            | Claim::CallOrder { entry_id, .. } => *entry_id,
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
}

impl ProofInput {
    pub fn new(claim: Claim) -> Self {
        Self {
            claim,
            budget: None,
            file: None,
            environment_models: Vec::new(),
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

/// Entry point for the proof kernel.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProofChecker;

impl ProofChecker {
    pub fn new() -> Self {
        Self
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

        Ok(ProofOutput {
            status,
            claim: input.claim.clone(),
            evidence: outcome.evidence,
            completeness: CompletenessReport {
                fully_explored: outcome.incompleteness.is_empty(),
                budget_exhausted: !outcome.incompleteness.is_empty(),
                reasons: outcome.incompleteness,
                paths_examined: outcome.paths_examined,
                states_examined: outcome.states_examined,
            },
            counterexample,
            assumptions: models.assumptions,
            unused_models: models.unused,
        })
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
    }
}
