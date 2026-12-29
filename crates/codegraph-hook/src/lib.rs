//! CodeGraph tool-enrichment hook.
//!
//! Intercepts agent shell/tool calls (grep, rg, find, sed, native Grep,
//! read_file) and enriches their real output with CodeGraph call-graph context
//! — the real command always runs; nothing is substituted or fabricated.
//!
//! Two hook points:
//! - `PreToolUse`: normalize output flags (add `-n -H` to grep, etc.) so the
//!   result can be mapped back to `file:line:content`.
//! - `PostToolUse`: parse the real output, map each line to its enclosing
//!   symbol via `codegraph-api::symbol_at`, and append callers/callees/flow.

pub mod config;
pub mod decide;
pub mod dialect;
pub mod enrich;
pub mod envelope;
pub mod features;
pub mod hmm;
pub mod intel;
pub mod modules;
pub mod render;
pub mod route;
pub mod shell;
pub mod stamp;
pub mod state;
pub mod telemetry;

pub use config::{load, HooksConfig, ToolModuleRaw};
pub use decide::{decide_posttooluse, decide_pretooluse, Action};
pub use dialect::Dialect;
pub use enrich::{hijack_block, Outcome};
pub use envelope::HookPayload;
pub use features::Features;
pub use modules::ToolInvocation;
pub use state::{session_key, SessionSource};
pub use telemetry::{decision_event, feature_map, outcome_event, usage_event};
pub use telemetry::{
    CostBody, DecisionBody, EnrichmentDecision, EpisodeOutcome, EpisodeUsage, EvidenceItem,
    PerfBody, PolicyRef, RunRef, SegmentBody, Telemetry, TelemetryEvent, TelemetryPayload,
    VerifyBody,
};
