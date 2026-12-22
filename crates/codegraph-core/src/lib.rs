//! Core types shared across codegraph crates: NodeKind, EdgeKind, Node, Edge, errors.
//!
//! Model cũ (`Node`/`Edge`/`NodeKind`/`EdgeKind`) đang dần bị thay bằng model
//! semgraph (`semgraph` module) — wire breaking đã chốt ở plan.

mod error;
pub mod jev;
pub mod module;
mod prof;
mod route;
mod semgraph;

pub use prof::{enabled, stage, stage_done};

pub use error::{Error, Result};
pub use jev::{
    jev_config, set_jev_config, JevConfig, DEFAULT_API_KEY_ENV, DEFAULT_ENDPOINT, DEFAULT_MODEL,
    NONE_OPTION,
};
pub use module::{
    builtin, resolve_plan, Capabilities, Dataset, FeaturePlan, FlowBinding, GraphKind,
    ModuleBinding, ModuleKind, ModuleSpec, RepositoryRef, RoleBindings, Settings,
};
pub use route::StorageRoute;
pub use semgraph::{
    is_marker, marker_id, marker_name, Annotation, BranchLabel, CallRecord, CallSite,
    CallSiteResult, ClassInfo, DbStats as SemgraphStats, DependenciesReport, Dependency,
    EffectCallPattern, EffectRule, EffectType, FileInfo, FlowCall, FlowCompleteness, FlowLimits,
    FlowMarker, FlowResult, FlowStep, FullFlowPath, FunctionScope, Marker, MemberInfo,
    PartialReason, PathEnding, ResolutionKind, ResolveResult, ScopeLevel, SearchFlowResult, Symbol,
    SymbolId, SymbolKind, SymbolMatch, TraceAction, MARKER_AWAIT, MARKER_BRANCH_END, MARKER_BREAK,
    MARKER_CALL_ENTER, MARKER_CALL_EXIT, MARKER_CATCH_START, MARKER_CONTINUE, MARKER_DEFER,
    MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_GO, MARKER_IF_FALSE, MARKER_IF_TRUE,
    MARKER_LOOP, MARKER_LOOP_BACK, MARKER_REC_CALL, MARKER_RETURN, MARKER_STMT_END,
    MARKER_SWITCH_CASE, MARKER_SWITCH_CLOSE, MARKER_SWITCH_END, MARKER_SWITCH_START, MARKER_THROW,
    MARKER_TRY_END, MARKER_TRY_START, SYMBOL_BASE,
};
