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
}

impl ProofInput {
    pub fn new(claim: Claim) -> Self {
        Self {
            claim,
            budget: None,
            file: None,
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

/// Output of the checker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofOutput {
    pub status: ProofStatus,
    pub claim: Claim,
    pub evidence: Vec<Evidence>,
    pub completeness: CompletenessReport,
    pub counterexample: Option<Counterexample>,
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

        ir::validate_chain(&flow.chain).map_err(|e| Error::Invalid(e.to_string()))?;

        let ir = ir::normalize_flow_result(flow);
        let budget = input.budget.unwrap_or_default();
        let file = input.file.clone().unwrap_or_default();

        let outcome = kernel::claims::check_claim(&ir, &input.claim, budget, &file);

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
        })
    }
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
            chain: vec![100, 200, codegraph_core::MARKER_RETURN],
            chain_desc: vec![],
            calls: vec![codegraph_core::FlowCall {
                position: 1,
                to_name: "target".into(),
                to_id: Some(200),
                line: 2,
                condition: None,
                into_var: None,
                effect: EffectType::None,
                effect_desc: None,
                args: vec![],
                is_new_var: false,
                resolved_via: ResolutionKind::Exact,
                candidate_names: vec![],
                candidate_ids: vec![],
            }],
            branch_labels: vec![],
        }
    }
}
