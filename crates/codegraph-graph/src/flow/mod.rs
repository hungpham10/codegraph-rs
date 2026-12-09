//! Interprocedural flow exploration.
//!
//! Forward, worklist-based exploration over the semantic chain: calls, returns,
//! branches, loops, and exception unwinding with `finally` completion and
//! value provenance.

pub mod cache;
pub mod engine;
pub mod markers;
pub mod regions;
pub mod resolve;
pub mod types;
pub mod values;

#[allow(unused_imports)]
pub use engine::{CallFrame, FlowExplorer, FlowState};
#[allow(unused_imports)]
pub use resolve::{HandlerResolver, TypeHierarchy};
#[allow(unused_imports)]
pub use types::{
    BindingId, CallSiteRef, CatchRegion, CompletionFrame, EvidenceSource, ExceptionRecord,
    ExceptionRelation, ExceptionType, ExecutionSlice, ExplorationBudget, ExplorationStats,
    FinallyRegion, HandlerMatch, HandlerResolution, Origin, PartialReason, PendingCompletion,
    Provenance, RegionId, ResolutionReason, ResumeTarget, ReturnBinding, SliceStatus, SliceStep,
    SliceStepKind, Transformation, TransformationKind, TransitionEvidence, TryRegion, ValueId,
    ValueVersion,
};

use crate::GraphIndex;
use codegraph_core::{Error, SymbolId};

impl GraphIndex {
    /// Explore interprocedural execution flow forward from `entry`.
    ///
    /// Produces an [`ExecutionSlice`] with the call/return chain, exception
    /// records, and per-transition evidence. When the exploration budget runs
    /// out the slice is marked [`SliceStatus::Partial`].
    pub async fn explore_flow(
        &self,
        entry: SymbolId,
        budget: Option<ExplorationBudget>,
    ) -> Result<ExecutionSlice, Error> {
        let mut explorer = FlowExplorer::new(self, budget.unwrap_or_default());
        explorer.explore(entry).await
    }

    /// Every distinct explored path from `entry`, ordered richest first.
    ///
    /// [`Self::explore_flow`] returns the head of this list; the full list is
    /// what distinguishes branch arms and exception alternatives.
    pub async fn explore_flow_paths(
        &self,
        entry: SymbolId,
        budget: Option<ExplorationBudget>,
    ) -> Result<Vec<ExecutionSlice>, Error> {
        let mut explorer = FlowExplorer::new(self, budget.unwrap_or_default());
        explorer.explore_paths(entry).await
    }
}
