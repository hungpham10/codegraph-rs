//! Core types for the interprocedural flow explorer.

use codegraph_core::{EffectType, ResolutionKind, SymbolId};
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::Arc;

/// Identifies a try/catch/finally statement inside one function.
pub type RegionId = u32;

/// Re-export the canonical exploration budget from the budget module.
pub use crate::flow::budget::ExplorationBudget;

/// Statistics of one exploration run.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ExplorationStats {
    pub states_explored: usize,
    pub states_deduped: usize,
    pub steps_total: usize,
    pub frames_peak: usize,
    pub exceptions_raised: usize,
}

/// Reference to a call site, from the caller's point of view.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CallSiteRef {
    pub caller: SymbolId,
    pub callee: SymbolId,
    /// Chain position of the callee slot inside the caller.
    pub chain_pos: usize,
    pub line: u32,
    pub into_var: Option<String>,
}

/// Provenance of a transition across a call boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub via: Option<CallSiteRef>,
    pub symbol: SymbolId,
    pub line: u32,
}

/// Exception type as far as the extractor can tell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExceptionType {
    Named(String),
    Unknown { expr: Option<String> },
}

/// Where an exception was raised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub symbol: SymbolId,
    pub file: String,
    pub line: u32,
    pub call_site: Option<CallSiteRef>,
}

/// One exception instance raised during exploration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExceptionRecord {
    pub id: u64,
    pub ty: ExceptionType,
    pub origin: Origin,
    /// Call frames the exception unwound through, outermost last.
    pub propagation: Vec<Provenance>,
    pub relation: ExceptionRelation,
    /// Region whose finally swallowed the previous in-flight exception.
    pub handler: Option<RegionId>,
}

/// How an exception relates to the exception already in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExceptionRelation {
    /// New primary exception; the previous one is discarded (Java finally).
    Replaces { previous: u64 },
    /// Close-time exception attached to the primary (try-with-resources).
    Suppresses { previous: u64 },
    /// `throw e` on a caught binding: same instance, new propagation.
    Rethrows { original: u64 },
    /// No exception was in flight.
    Original,
}

/// Catch clause of a try statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatchRegion {
    pub start: usize,
    /// Exclusive end: the `BRANCH_END` closing the clause body.
    pub end: usize,
    /// Caught types, ordered as written; empty means `catch`-all.
    pub types: Vec<String>,
}

/// Finally clause of a try statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinallyRegion {
    pub start: usize,
    pub end: usize,
}

/// A try/catch/finally statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TryRegion {
    pub id: RegionId,
    /// `(TRY_START, TRY_END)` positions.
    pub body: (usize, usize),
    pub catches: Vec<CatchRegion>,
    pub finally: Option<FinallyRegion>,
    /// First chain position after the whole statement.
    pub span_end: usize,
    pub parent: Option<RegionId>,
}

impl TryRegion {}

/// A call site as stored in `FlowData`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallMeta {
    pub name: String,
    pub line: u32,
    pub condition: Option<String>,
    pub into_var: Option<String>,
    pub effect: EffectType,
    pub args: Vec<String>,
    /// Dynamic-dispatch implementers. The chain slot stays `0` for these call
    /// sites, so the chain alone cannot name the callee.
    pub candidates: Vec<SymbolId>,
    /// How (or whether) the call site resolved.
    pub resolved_via: ResolutionKind,
}

/// Per-function flow data, shared across all states.
#[derive(Debug, Clone)]
pub struct FlowData {
    pub chain: Arc<[u64]>,
    pub calls: HashMap<usize, CallMeta>,
    pub labels: HashMap<usize, String>,
    pub regions: Vec<TryRegion>,
    /// chain position -> innermost region whose statement contains it.
    pub region_of: HashMap<usize, RegionId>,
}

impl FlowData {
    pub fn region(&self, id: RegionId) -> Option<&TryRegion> {
        self.regions.iter().find(|r| r.id == id)
    }
}

/// A value identity: binding plus version.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BindingId {
    pub function: SymbolId,
    /// Declaring symbol (parameter, local, or the function itself).
    pub declaration: SymbolId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueVersion(pub u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueId {
    pub binding: BindingId,
    pub version: ValueVersion,
}

/// How a transformation was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceSource {
    ExplicitEffect,
    ResolvedCallTarget,
    KnownApi,
    NameHeuristic,
    Unknown,
}

/// What happened to a value at a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransformationKind {
    Decode { encoding: String },
    Normalize,
    Parse { target: SymbolId },
    Concat,
    Slice,
    Cast,
    Validate { guard: String, passed: bool },
    Opaque(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transformation {
    pub kind: TransformationKind,
    pub source: EvidenceSource,
    pub file: String,
    pub line: u32,
}

/// Evidence attached to one transition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitionEvidence {
    pub source: usize,
    pub target: u64,
    pub kind: SliceStepKind,
    pub condition: Option<String>,
    pub data_dependencies: SmallVec<[ValueId; 4]>,
    pub transformations: SmallVec<[Transformation; 2]>,
    pub exception_context: Option<u64>,
}

/// Step kinds of an execution slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SliceStepKind {
    Enter,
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
    Exit,
}

/// One transition in an execution slice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceStep {
    pub kind: SliceStepKind,
    pub func: SymbolId,
    pub symbol: SymbolId,
    /// Human-readable name of `symbol`, resolved at exploration time.
    pub symbol_name: String,
    pub file: String,
    pub line: u32,
    pub call_site: Option<CallSiteRef>,
    pub depth: usize,
    pub provenance: Provenance,
}

/// Return value bound at a call site.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReturnBinding {
    pub caller: SymbolId,
    pub callee: SymbolId,
    pub call_site: CallSiteRef,
}

/// Why exploration stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartialReason {
    Budget,               // existing: max_states or max_steps hit
    DepthLimit,           // existing: max_depth hit
    LoopCap,              // NEW: max_loop_iter hit inside a function
    CallerDepth,          // NEW: max_depth hit in trace_full_flow caller chain
    PathCap,              // NEW: max_paths hit
    UnresolvedType,       // existing
    IndeterminateHandler, // existing
    UnresolvedDispatch,   // existing
}

/// Echo of limits and which caps were hit during exploration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FlowLimits {
    pub max_states: usize,
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_loop_iter: usize,
    pub max_paths: usize,
    pub hit: Vec<PartialReason>,
}

/// Overall exploration completeness (limits used + caps hit).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FlowCompleteness {
    pub limits: FlowLimits,
    pub complete: bool,
    pub reasons: Vec<PartialReason>,
}

/// Completeness of a slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SliceStatus {
    Complete,
    Partial { reason: PartialReason },
}

/// The result of exploring one entry function.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionSlice {
    pub entry: SymbolId,
    pub steps: Vec<SliceStep>,
    pub evidence: Vec<TransitionEvidence>,
    pub status: SliceStatus,
    pub calls: Vec<CallSiteRef>,
    pub returns: Vec<ReturnBinding>,
    pub exceptions: Vec<ExceptionRecord>,
    pub stats: ExplorationStats,
    pub completeness: FlowCompleteness,
}

impl ExecutionSlice {
    pub fn empty(entry: SymbolId) -> Self {
        ExecutionSlice {
            entry,
            steps: Vec::new(),
            evidence: Vec::new(),
            status: SliceStatus::Complete,
            calls: Vec::new(),
            returns: Vec::new(),
            exceptions: Vec::new(),
            stats: ExplorationStats::default(),
            completeness: FlowCompleteness::default(),
        }
    }
}

/// What must happen once the current finally body finishes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PendingCompletion {
    Normal,
    Return,
    /// Carries the in-flight exception index so it can be resumed or propagated
    /// after the finally finishes.
    Throw {
        exception: usize,
    },
}

/// Where control resumes after a finally body runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResumeTarget {
    ContinueAt(usize),
    ReturnFromFunction,
    EnterCatch { handler_pos: usize },
    PropagateException,
}

/// One deferred resume point.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompletionFrame {
    pub pending: PendingCompletion,
    pub resume: ResumeTarget,
    pub origin_region: RegionId,
}

/// Handler resolution outcome. Missing metadata is not "no handler".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerResolution {
    Matched(HandlerMatch),
    NoMatch,
    Indeterminate { reason: ResolutionReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionReason {
    UnknownThrownType,
    IncompleteHierarchy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerMatch {
    pub region: RegionId,
    pub handler_pos: usize,
    pub clause_index: usize,
    pub caught: String,
}
