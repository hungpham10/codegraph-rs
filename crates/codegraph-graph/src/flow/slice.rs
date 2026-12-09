//! Execution slice types (re-export from types.rs for module organization).

#[allow(unused_imports)]
pub use super::types::{
    CallSiteRef, CompletionFrame, Exception, ExceptionRelation, ExceptionTrace, ExecutionSlice,
    ExplorationStats, PartialReason, PendingCompletion, ResumeTarget, ReturnBinding, SliceStep,
    SliceStepKind, SliceStatus, TransitionEvidence,
};