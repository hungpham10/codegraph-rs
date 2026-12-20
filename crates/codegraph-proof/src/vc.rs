//! Verification conditions and the spec-proof report.
//!
//! VCs are solver-agnostic: no Z3 (or other backend) types leak into this
//! module. Phases 4–5 only build obligations and report obligations that are
//! unsupported; deciding them arrives with the Phase 6 solver.

use crate::ir::{IncompletenessReason, ProofIR};
use crate::spec::{Expr, UnsupportedExpr};
use crate::{Assumption, AssumptionSource, CompletenessReport, ProofStatus};
use serde::{Deserialize, Serialize};

/// Obligation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcKind {
    /// Declared function-entry precondition. Assumed for the body; recorded
    /// here for reporting (see `is_obligation`).
    PreCondition,
    /// Function-exit postcondition obligation.
    PostCondition,
    /// A located assertion.
    Assertion,
    /// Callee precondition at a call site.
    CallPre,
    /// Caller-side postcondition assumption from a callee summary (not a proof obligation at caller).
    CallPost,
    /// Branch taken/not-taken obligation (Phase 5).
    BranchTrue,
    BranchFalse,
    BranchJoin,
    /// Switch case selection (Phase 5).
    SwitchCase,
    /// Loop invariant at loop entry (Phase 5).
    LoopInvariantEntry,
    /// Loop invariant preserved across one iteration (Phase 5).
    LoopInvariantPreserved,
    /// Loop invariant usable after exit (Phase 5).
    LoopExit,
    /// Declared decreases expression (Phase 5).
    LoopDecreases,
    /// Exception handler obligation (Phase 5).
    ThrowHandler,
    /// Uncaught exception obligation (Phase 5).
    Uncaught,
    /// Finally entry/exit obligations (Phase 5).
    FinallyEnter,
    FinallyExit,
}

impl VcKind {
    /// True when this kind is a solver proof obligation.
    ///
    /// Entry preconditions are assumed, branch guards and joins are structural
    /// path facts, switch-case selection is a structural fact, and caller-side
    /// call postconditions are assumptions proved in the callee's own check.
    /// None of those are checked as `assumptions ⇒ goal`.
    pub fn is_obligation(self) -> bool {
        !matches!(
            self,
            Self::PreCondition
                | Self::BranchTrue
                | Self::BranchFalse
                | Self::BranchJoin
                | Self::SwitchCase
                | Self::CallPost
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreCondition => "pre_condition",
            Self::PostCondition => "post_condition",
            Self::Assertion => "assertion",
            Self::CallPre => "call_pre",
            Self::CallPost => "call_post",
            Self::BranchTrue => "branch_true",
            Self::BranchFalse => "branch_false",
            Self::BranchJoin => "branch_join",
            Self::SwitchCase => "switch_case",
            Self::LoopInvariantEntry => "loop_invariant_entry",
            Self::LoopInvariantPreserved => "loop_invariant_preserved",
            Self::LoopExit => "loop_exit",
            Self::LoopDecreases => "loop_decreases",
            Self::ThrowHandler => "throw_handler",
            Self::Uncaught => "uncaught",
            Self::FinallyEnter => "finally_enter",
            Self::FinallyExit => "finally_exit",
        }
    }
}

/// Reference to the chain position that produced an obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcNodeRef {
    pub chain_pos: usize,
    pub line: u32,
}

impl VcNodeRef {
    pub fn at(ir: &ProofIR, node: usize) -> Self {
        Self {
            chain_pos: ir.nodes[node].chain_pos,
            line: ir.nodes[node].line,
        }
    }

    pub fn at_pos(chain_pos: usize) -> Self {
        Self { chain_pos, line: 0 }
    }
}

/// One verification condition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationCondition {
    pub kind: VcKind,
    /// Formula that must hold.
    pub goal: Expr,
    /// Facts assumed for this obligation (path condition and contracts).
    pub assumptions: Vec<Expr>,
    pub at: VcNodeRef,
    pub source: AssumptionSource,
}

/// Requirement for one control-flow position that a spec must declare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecRequirement {
    /// `"branch"`, `"switch_case"`, `"loop"`, or `"loop_invariant"`.
    pub kind: String,
    /// Chain position the requirement is keyed on.
    pub at: u32,
    /// Source trigger text (e.g. `x > 0`) when recorded.
    pub label: String,
    /// Whether the spec declared an entry for this position.
    pub satisfied: bool,
}

/// A required position with no matching spec declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecGap {
    /// Requirement kind, as in [`SpecRequirement::kind`].
    pub kind: String,
    /// Chain position.
    pub at: u32,
    /// Source trigger text (e.g. `x > 0`) when recorded.
    pub label: String,
    /// Human-readable reason for the gap.
    pub reason: String,
}

/// An unsupported constructs occurrence with its location and reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsupportedFeature {
    pub reason: IncompletenessReason,
    pub description: String,
    pub at: VcNodeRef,
}

impl UnsupportedFeature {
    pub fn from_expr(feature: UnsupportedExpr, at: VcNodeRef) -> Self {
        Self {
            reason: feature.reason,
            description: feature.description,
            at,
        }
    }
}

/// Outcome of one obligation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VcOutcome {
    pub kind: VcKind,
    pub status: ProofStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<IncompletenessReason>,
    pub at: VcNodeRef,
    /// Solver model for a refuted obligation (counterexample values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<crate::solver::Model>,
    /// Index of the source obligation when this outcome is one conjunct of a
    /// decomposed conjunction goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_of: Option<usize>,
    /// Replay evidence for refuted obligations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<crate::replay::SpecCounterexample>,
}

impl VcOutcome {
    pub fn unsupported(kind: VcKind, at: VcNodeRef, reason: IncompletenessReason) -> Self {
        Self {
            kind,
            status: ProofStatus::Unknown,
            reason: Some(reason),
            at,
            model: None,
            child_of: None,
            replay: None,
        }
    }

    pub fn pending_solver(kind: VcKind, at: VcNodeRef) -> Self {
        Self {
            kind,
            status: ProofStatus::Unknown,
            reason: Some(IncompletenessReason::SolverUnavailable),
            at,
            model: None,
            child_of: None,
            replay: None,
        }
    }
}

/// Spec-level proof result. In Phases 4–5 every status stays `Unknown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecProof {
    pub status: ProofStatus,
    pub vcs: Vec<VerificationCondition>,
    pub outcomes: Vec<VcOutcome>,
    #[serde(default)]
    pub unsupported: Vec<UnsupportedFeature>,
    #[serde(default)]
    pub assumptions: Vec<Assumption>,
    pub completeness: CompletenessReport,
    /// Control-flow positions the spec must declare conditions or invariants
    /// for, with their satisfaction status.
    #[serde(default)]
    pub coverage: Vec<SpecRequirement>,
}
