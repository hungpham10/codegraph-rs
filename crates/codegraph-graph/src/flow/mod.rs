//! Interprocedural flow exploration.
//!
//! Forward, worklist-based exploration over the semantic chain: calls, returns,
//! branches, loops, and exception unwinding with `finally` completion and
//! value provenance.

pub mod budget;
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
    FinallyRegion, FlowCompleteness, FlowLimits, HandlerMatch, HandlerResolution, Origin,
    PartialReason, PendingCompletion, Provenance, RegionId, ResolutionReason, ResumeTarget,
    ReturnBinding, SliceStatus, SliceStep, SliceStepKind, Transformation, TransformationKind,
    TransitionEvidence, TryRegion, ValueId, ValueVersion,
};

use crate::GraphIndex;
use codegraph_core::{Error, SymbolId};

impl GraphIndex {
    /// Explore interprocedural execution flow forward from `entry`.
    ///
    /// Returns every distinct explored path, richest first. `max_paths` limits
    /// the list: `None` keeps them all, `Some(n)` keeps the n richest. When
    /// truncation drops a path, or the exploration budget runs out, the affected
    /// slices carry [`FlowCompleteness`] with the reason.
    pub async fn explore_flow(
        &self,
        entry: SymbolId,
        budget: Option<ExplorationBudget>,
        max_paths: Option<usize>,
    ) -> Result<Vec<ExecutionSlice>, Error> {
        let mut explorer = FlowExplorer::new(self, budget.unwrap_or_default());
        let mut paths = explorer.explore_paths(entry).await?;

        let mut dropped = 0usize;
        if let Some(limit) = max_paths
            && limit > 0
            && paths.len() > limit
        {
            dropped = paths.len() - limit;
            paths.truncate(limit);
        }

        for slice in &mut paths {
            slice.completeness.limits.max_paths = max_paths.unwrap_or(0);
            if dropped > 0 {
                slice.completeness.complete = false;
                if !slice.completeness.reasons.contains(&PartialReason::PathCap) {
                    slice.completeness.reasons.push(PartialReason::PathCap);
                }
                slice.completeness.limits.hit.push(PartialReason::PathCap);
            }
        }

        Ok(paths)
    }

    /// Explore backward from callers to `target` (goal-directed).
    ///
    /// Resolves callers up to `max_depth`, then runs the shared forward explorer
    /// from each caller. Slices that never reach the target are dropped. When the
    /// target has no callers, its own internal paths are returned. Completeness
    /// metadata records which caps were hit.
    pub async fn explore_flow_to(
        &self,
        target: SymbolId,
        budget: Option<ExplorationBudget>,
        max_paths: Option<usize>,
    ) -> Result<Vec<ExecutionSlice>, Error> {
        let bud = budget.unwrap_or_default();

        // Find callers up to max_depth
        let callers = self.callers(target, bud.max_depth).await?;

        // Depth+1 reveals whether the caller walk stopped early with more callers
        // still unseen.
        let callers_deeper = self
            .callers(target, bud.max_depth.saturating_add(1))
            .await?;
        let caller_depth_hit = callers_deeper.len() > callers.len();

        // If no callers, start from the target itself (internal paths).
        let starts = if callers.is_empty() {
            vec![target]
        } else {
            callers.into_iter().map(|c| c.id).collect()
        };
        let from_target = starts.len() == 1 && starts[0] == target;

        let mut explorer = FlowExplorer::new(self, bud);
        let mut slices = explorer.explore_from_starts(starts).await?;

        // Keep only paths that actually reach the target.
        if !from_target {
            slices.retain(|slice| slice.steps.iter().any(|step| step.symbol == target));
        }

        // Record caller-depth cap if the caller walk was truncated
        if caller_depth_hit {
            for slice in &mut slices {
                slice.completeness.complete = false;
                if !slice
                    .completeness
                    .reasons
                    .contains(&PartialReason::CallerDepth)
                {
                    slice.completeness.reasons.push(PartialReason::CallerDepth);
                }
                if !slice
                    .completeness
                    .limits
                    .hit
                    .contains(&PartialReason::CallerDepth)
                {
                    slice
                        .completeness
                        .limits
                        .hit
                        .push(PartialReason::CallerDepth);
                }
            }
        }

        // Apply max_paths truncation
        let mut dropped = 0usize;
        if let Some(limit) = max_paths
            && limit > 0
            && slices.len() > limit
        {
            dropped = slices.len() - limit;
            slices.truncate(limit);
        }

        for slice in &mut slices {
            slice.completeness.limits.max_paths = max_paths.unwrap_or(0);
            if dropped > 0 {
                slice.completeness.complete = false;
                if !slice.completeness.reasons.contains(&PartialReason::PathCap) {
                    slice.completeness.reasons.push(PartialReason::PathCap);
                }
                slice.completeness.limits.hit.push(PartialReason::PathCap);
            }
        }

        Ok(slices)
    }
}
