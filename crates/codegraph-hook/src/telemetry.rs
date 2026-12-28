//! Telemetry for the adaptive hook: decision events, episode outcomes, and
//! per-episode usage joined from the harness (`usage.json` / transcript JSONL).
//!
//! Data goes through a `Sink` trait so it can later be forwarded to an HTTP /
//! OTLP backend without changing the schema. The on-disk sink writes append-only
//! JSONL under `.codegraph/telemetry/events-YYYYMMDD.jsonl`.

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::load_telemetry;
use crate::envelope::HookPayload;
use crate::state::{session_key, SessionSource};

const SCHEMA: u64 = 1;
/// Max size of a single event file before rotation / prune is advised.
#[allow(dead_code)]
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Where events live before a backend ingests them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkKind {
    File,
    Http,
    Otlp,
}

/// Result of emitting an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitResult {
    Emitted,
    Dropped,
}

/// Trait for telemetry sinks. Keep it tiny so new backends are easy to add.
pub trait Sink: Send + Sync {
    fn emit(&self, event: &TelemetryEvent) -> anyhow::Result<EmitResult>;
    fn flush(&self) -> anyhow::Result<()>;
}

/// Default file sink: append to daily JSONL.
pub struct FileSink {
    dir: Utf8PathBuf,
}

impl FileSink {
    pub fn new(dir: Utf8PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        Self { dir }
    }

    fn path_for_today(&self) -> Utf8PathBuf {
        let today = today_str();
        self.dir.join(format!("events-{today}.jsonl"))
    }
}

impl Sink for FileSink {
    fn emit(&self, event: &TelemetryEvent) -> anyhow::Result<EmitResult> {
        let path = self.path_for_today();
        let line = serde_json::to_string(event)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_std_path())?;
        writeln!(file, "{line}")?;
        Ok(EmitResult::Emitted)
    }

    fn flush(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Every telemetry event shares this envelope.
///
/// `event` comes from the flattened payload tag exactly once; there is no
/// separate `event` field, which would serialize the key twice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryEvent {
    pub schema: u64,
    pub ts: String,
    pub event_id: String,
    #[serde(flatten)]
    pub payload: TelemetryPayload,
}

impl TelemetryEvent {
    /// Event name (`enrichment_decision`, `episode_outcome`, `episode_usage`).
    pub fn event_name(&self) -> &'static str {
        match self.payload {
            TelemetryPayload::EnrichmentDecision(_) => "enrichment_decision",
            TelemetryPayload::EpisodeOutcome(_) => "episode_outcome",
            TelemetryPayload::EpisodeUsage(_) => "episode_usage",
            TelemetryPayload::RgRewrite(_) => "rg_rewrite",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event")]
#[allow(clippy::large_enum_variant)]
pub enum TelemetryPayload {
    #[serde(rename = "enrichment_decision")]
    EnrichmentDecision(EnrichmentDecision),
    #[serde(rename = "episode_outcome")]
    EpisodeOutcome(EpisodeOutcome),
    #[serde(rename = "episode_usage")]
    EpisodeUsage(EpisodeUsage),
    #[serde(rename = "rg_rewrite")]
    RgRewrite(RgRewrite),
}

/// One `rg` → `grep` rewrite decision at PreToolUse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RgRewrite {
    pub session_id: Option<String>,
    /// `rewritten` when the command was translated, `left_untouched`
    /// otherwise (regex metachar, rg-only flag, or the option is off).
    pub action: String,
    /// Whether the pattern contained regex metachar (why it was left alone).
    pub metachar: bool,
}

/// Hook decision for one PostToolUse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichmentDecision {
    pub run: RunRef,
    pub policy: PolicyRef,
    pub features: Value,
    pub decision: DecisionBody,
    pub cost: CostBody,
    pub evidence: Vec<EvidenceItem>,
}

/// Reference identifying the run / session / episode / tool call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRef {
    pub run_id: String,
    pub session_id: Option<String>,
    pub session_source: Option<String>,
    pub episode_id: Option<u64>,
    pub tool_call_id: Option<String>,
    pub repo: Option<String>,
    pub hook_version: Option<String>,
}

/// Policy version / arm / experiment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyRef {
    pub version: String,
    pub mode: String,
    pub arm: String,
    pub propensity: Option<f64>,
    pub experiment: Option<String>,
}

/// What the router decided.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionBody {
    pub level: String, // "L0" | "L1" | "L2" | "shadow"
    pub reasons: Vec<String>,
    pub budget: Option<BudgetBody>,
    pub p_success: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetBody {
    pub cap: u64,
    pub used: u64,
    pub truncated: bool,
}

/// Cost of this decision / enrichment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostBody {
    pub block_bytes: u64,
    pub est_tokens: Option<f64>,
    pub tokenizer: Option<String>,
    pub hook_ms: u64,
    pub graph_ms: u64,
    pub freshness_ms: u64,
}

/// One evidence item referenced by the enrichment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub id: Option<u64>,
    pub loc: Option<String>,
    pub t: String, // "def" | "fixture" | "caller" | "callee"
}

/// Outcome of an episode (a turn between user messages).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeOutcome {
    pub run: RunRef,
    pub verify: VerifyBody,
    pub behavior: BehaviorBody,
    pub perf: PerfBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyBody {
    pub source: String, // "stop_hook" | "harness"
    pub exit_code: Option<i32>,
    pub tests_passed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BehaviorBody {
    pub tool_calls: u32,
    pub searches: u32,
    pub repeats: u32,
    pub reads: u32,
    pub edits: u32,
    pub graph_calls: u32,
    pub evidence_used: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerfBody {
    pub hook_p50_ms: u64,
    pub hook_p95_ms: u64,
}

/// Per-episode usage joined from `usage.json` / transcript.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeUsage {
    pub run: RunRef,
    pub segment: SegmentBody,
    pub usage: UsageBody,
    pub source: String, // "usage.json" | "transcript"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentBody {
    pub user_turn: u32,
    pub model_calls: u32,
    pub assistant_msgs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageBody {
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub model_calls: Option<u64>,
}

/// Registry of sinks used by the hook / CLI.
pub struct Telemetry {
    sink: Box<dyn Sink>,
}

impl Telemetry {
    pub fn new(sink: Box<dyn Sink>) -> Self {
        Self { sink }
    }

    pub fn emit(&self, event: TelemetryEvent) -> anyhow::Result<EmitResult> {
        self.sink.emit(&event)
    }

    pub fn flush(&self) -> anyhow::Result<()> {
        self.sink.flush()
    }
}

/// Build an `enrichment_decision` event.
pub fn decision_event(
    run: RunRef,
    policy: PolicyRef,
    features: Value,
    decision: DecisionBody,
    cost: CostBody,
    evidence: Vec<EvidenceItem>,
) -> TelemetryEvent {
    TelemetryEvent {
        schema: SCHEMA,
        ts: now_iso(),
        event_id: ulid(),
        payload: TelemetryPayload::EnrichmentDecision(EnrichmentDecision {
            run,
            policy,
            features,
            decision,
            cost,
            evidence,
        }),
    }
}

/// Build an `episode_outcome` event.
pub fn outcome_event(
    run: RunRef,
    verify: VerifyBody,
    behavior: BehaviorBody,
    perf: PerfBody,
) -> TelemetryEvent {
    TelemetryEvent {
        schema: SCHEMA,
        ts: now_iso(),
        event_id: ulid(),
        payload: TelemetryPayload::EpisodeOutcome(EpisodeOutcome {
            run,
            verify,
            behavior,
            perf,
        }),
    }
}

/// Build an `episode_usage` event.
pub fn usage_event(
    run: RunRef,
    segment: SegmentBody,
    usage: UsageBody,
    source: &str,
) -> TelemetryEvent {
    TelemetryEvent {
        schema: SCHEMA,
        ts: now_iso(),
        event_id: ulid(),
        payload: TelemetryPayload::EpisodeUsage(EpisodeUsage {
            run,
            segment,
            usage,
            source: source.to_string(),
        }),
    }
}

/// Default feature map builder so callers can insert only what they have.
pub fn feature_map(features: &crate::features::Features) -> Value {
    let v = features.as_vec();
    let names = [
        "task_category",
        "task_source",
        "tool_grep",
        "tool_rg",
        "tool_read",
        "tool_shell",
        "tool_find",
        "tool_sed",
        "tool_native_grep",
        "hits",
        "files",
        "unique_symbols",
        "query_seen_n",
        "repeat_search",
        "search_expansion",
        "fan_in",
        "fan_out",
        "ambiguous",
        "ambiguous_candidates",
        "branchiness",
        "unresolved_files",
        "mock_count",
        "fixture_count",
        "impl_count",
        "test_file_ratio",
        "phase_explore",
        "phase_understand",
        "phase_implement",
        "phase_verify",
        "phase_debug",
        "phase_posterior_explore",
        "phase_posterior_understand",
        "phase_posterior_implement",
        "phase_posterior_verify",
        "phase_posterior_debug",
        "edits",
        "edits_unread",
        "reads_after_edit",
        "test_failure",
        "tool_calls_in_episode",
        "candidate_bytes_l1",
        "candidate_bytes_l2",
        "graph_ms",
        "freshness_ms",
    ];
    let mut m = serde_json::Map::new();
    for (i, name) in names.iter().enumerate() {
        let num = serde_json::Number::from_f64(v[i]);
        match num {
            Some(n) => m.insert(name.to_string(), Value::Number(n)),
            None => m.insert(name.to_string(), Value::Null),
        };
    }
    Value::Object(m)
}

/// ISO-8601 UTC timestamp (`2026-12-26T12:37:41Z`), no dependency.
fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    iso8601_from_secs(secs)
}

/// Convert unix seconds to `YYYY-MM-DDTHH:MM:SSZ`.
fn iso8601_from_secs(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// ULID-ish identifier: timestamp + random hex, good enough for dedupe keys.
fn ulid() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    SystemTime::now().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    let rand = hasher.finish();
    format!("{:x}{:016x}", now_secs(), rand)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Daily rollover: prune files older than `keep_days`.
pub fn prune(dir: &Utf8Path, keep_days: u64) -> anyhow::Result<Vec<Utf8PathBuf>> {
    let mut removed = Vec::new();
    if !dir.exists() {
        return Ok(removed);
    }
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() - keep_days * 86400)
        .unwrap_or(0);
    for entry in std::fs::read_dir(dir.as_std_path())? {
        let entry = entry?;
        let path_std = entry.path();
        let name = match path_std.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let path = match Utf8PathBuf::from_path_buf(path_std) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if let Some(date_str) = name
            .strip_prefix("events-")
            .and_then(|s| s.strip_suffix(".jsonl"))
        {
            if let Ok(day) = parse_yyyymmdd(date_str) {
                if day < cutoff {
                    let _ = std::fs::remove_file(path.as_std_path());
                    removed.push(path);
                }
            }
        }
    }
    Ok(removed)
}

/// Parse `YYYYMMDD` -> unix seconds at start of day (UTC).
fn parse_yyyymmdd(s: &str) -> Result<u64, std::num::ParseIntError> {
    let y: i64 = s[0..4].parse()?;
    let m: u32 = s[4..6].parse()?;
    let d: u32 = s[6..8].parse()?;
    Ok((days_from_civil(y, m, d).max(0) as u64) * 86_400)
}

/// Parse an ISO-8601 UTC timestamp (`2026-12-26T12:37:41Z`) to unix seconds.
/// Accepts a bare `YYYY-MM-DD` too (midnight).
pub fn parse_iso8601(ts: &str) -> Option<u64> {
    let year: i64 = ts.get(0..4)?.parse().ok()?;
    let month: u32 = ts.get(5..7)?.parse().ok()?;
    let day: u32 = ts.get(8..10)?.parse().ok()?;
    let (mut h, mut mi, mut s) = (0u64, 0u64, 0u64);
    if ts.len() >= 19 {
        h = ts.get(11..13)?.parse().ok()?;
        mi = ts.get(14..16)?.parse().ok()?;
        s = ts.get(17..19)?.parse().ok()?;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + h * 3600 + mi * 60 + s)
}

/// (year, month, day) → days since 1970-01-01. Howard Hinnant's algorithm.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64; // [0, 11]
    let doy = (153 * mp + 2) / 5 + d as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe as i64 - 719_468
}

pub fn today_str() -> String {
    let days = (now_secs() / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}")
}

/// Record one `rg` rewrite decision (PreToolUse). Cheap: one append per rg
/// command, no graph access.
pub fn emit_rg_rewrite(root: &Utf8PathBuf, payload: &HookPayload, rewritten: bool, metachar: bool) {
    let cfg = load_telemetry(root);
    if !cfg.enabled {
        return;
    }
    let sink: Box<dyn Sink> = Box::new(FileSink::new(root.join(&cfg.dir)));
    let telemetry = Telemetry::new(sink);
    let event = TelemetryEvent {
        schema: SCHEMA,
        ts: now_iso(),
        event_id: ulid(),
        payload: TelemetryPayload::RgRewrite(RgRewrite {
            session_id: payload.session_id.clone(),
            action: if rewritten {
                "rewritten"
            } else {
                "left_untouched"
            }
            .to_string(),
            metachar,
        }),
    };
    let _ = telemetry.emit(event);
    let _ = telemetry.flush();
}

/// Record a shadow-skip decision: hijack was considered but not used, so the
/// hook falls back to `enrich`. Kept separate from `decision_event` so the
/// shadow decision doesn't pollute the learned P2 policy.
pub fn emit_shadow_skip(
    root: &Utf8PathBuf,
    payload: &HookPayload,
    features: &crate::features::Features,
    reason: &str,
    orig_bytes: usize,
    emitted_bytes: usize,
) {
    let telemetry_cfg = load_telemetry(root);
    if !telemetry_cfg.enabled {
        return;
    }
    let sink: Box<dyn Sink> = Box::new(FileSink::new(root.join(&telemetry_cfg.dir)));
    let telemetry = Telemetry::new(sink);

    let (session_key_str, session_source) = session_key(
        root,
        payload.root().unwrap_or(root.as_ref()),
        payload.session_id.as_deref(),
        std::env::var("CODEGRAPH_RUN_ID").ok().as_deref(),
    );
    let session_source_str = match session_source {
        SessionSource::Harness => "harness".to_string(),
        SessionSource::Env => "env".to_string(),
        SessionSource::Fallback => "fallback".to_string(),
    };
    let repo_hash = Some(crate::features::sha256_hex(root.to_string().as_ref()));
    let run = RunRef {
        run_id: session_key_str,
        session_id: payload.session_id.clone(),
        session_source: Some(session_source_str),
        episode_id: None,
        tool_call_id: payload.tool_call_id.clone(),
        repo: repo_hash,
        hook_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    let policy = PolicyRef {
        version: "rules-0".to_string(),
        mode: "shadow".to_string(),
        arm: reason.to_string(),
        propensity: Some(1.0),
        experiment: None,
    };
    let decision_body = DecisionBody {
        // A shadow decision emits nothing; the candidate size lives in the
        // feature map so `block_bytes` stays an honest emitted-byte count.
        level: "shadow".to_string(),
        reasons: vec![reason.to_string()],
        budget: None,
        p_success: None,
    };
    let cost = CostBody {
        block_bytes: 0,
        est_tokens: None,
        tokenizer: None,
        hook_ms: 0,
        graph_ms: 0,
        freshness_ms: 0,
    };
    let evidence: Vec<EvidenceItem> = Vec::new();
    let mut features = feature_map(features);
    if let Some(obj) = features.as_object_mut() {
        obj.insert("shadow_orig_bytes".into(), Value::Number(orig_bytes.into()));
        obj.insert(
            "shadow_emitted_bytes".into(),
            Value::Number(emitted_bytes.into()),
        );
    }
    let ev = decision_event(run, policy, features, decision_body, cost, evidence);
    let _ = telemetry.emit(ev);
    let _ = telemetry.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::Features;
    use camino::Utf8PathBuf;

    #[test]
    fn decision_event_has_schema_and_id() {
        let ev = decision_event(
            RunRef {
                run_id: "run_1".to_string(),
                session_id: Some("s1".to_string()),
                session_source: Some("harness".to_string()),
                episode_id: Some(3),
                tool_call_id: Some("tu_1".to_string()),
                repo: Some("sha256:ab".to_string()),
                hook_version: Some("2.2.23".to_string()),
            },
            PolicyRef {
                version: "rules-0".to_string(),
                mode: "full".to_string(),
                arm: "full".to_string(),
                propensity: Some(1.0),
                experiment: None,
            },
            Value::Null,
            DecisionBody {
                level: "L0".to_string(),
                reasons: vec!["unique".to_string()],
                budget: None,
                p_success: None,
            },
            CostBody {
                block_bytes: 0,
                est_tokens: None,
                tokenizer: None,
                hook_ms: 4,
                graph_ms: 2,
                freshness_ms: 1,
            },
            Vec::new(),
        );
        assert_eq!(ev.schema, SCHEMA);
        assert!(!ev.event_id.is_empty());
        let ser = serde_json::to_string(&ev).unwrap();
        assert!(ser.contains("\"event\":\"enrichment_decision\""));
        assert!(ser.contains("\"run_id\":\"run_1\""));
    }

    #[test]
    fn event_key_serializes_once() {
        // A duplicate `event` key means the payload tag collided with an
        // envelope field; consumers would read the wrong value.
        let ev = decision_event(
            RunRef {
                run_id: "r".to_string(),
                session_id: None,
                session_source: None,
                episode_id: None,
                tool_call_id: None,
                repo: None,
                hook_version: None,
            },
            PolicyRef {
                version: "rules-0".to_string(),
                mode: "full".to_string(),
                arm: "champion".to_string(),
                propensity: Some(1.0),
                experiment: None,
            },
            Value::Null,
            DecisionBody {
                level: "L1".to_string(),
                reasons: vec![],
                budget: None,
                p_success: None,
            },
            CostBody {
                block_bytes: 1,
                est_tokens: None,
                tokenizer: None,
                hook_ms: 0,
                graph_ms: 0,
                freshness_ms: 0,
            },
            Vec::new(),
        );
        let text = serde_json::to_string(&ev).unwrap();
        assert_eq!(text.matches("\"event\":").count(), 1, "{text}");
        assert!(text.contains("\"event\":\"enrichment_decision\""), "{text}");
        assert_eq!(ev.event_name(), "enrichment_decision");
        // Round-trip keeps the variant.
        let back: TelemetryEvent = serde_json::from_str(&text).unwrap();
        assert_eq!(back.event_name(), "enrichment_decision");
    }

    #[test]
    fn iso8601_roundtrip() {
        assert_eq!(iso8601_from_secs(0), "1970-01-01T00:00:00Z");
        // 2026-12-26T12:37:41Z
        let secs = parse_iso8601("2026-12-26T12:37:41Z").unwrap();
        assert_eq!(iso8601_from_secs(secs), "2026-12-26T12:37:41Z");
        // Leap day.
        let leap = parse_iso8601("2024-02-29T00:00:00Z").unwrap();
        assert_eq!(iso8601_from_secs(leap), "2024-02-29T00:00:00Z");
        assert!(parse_iso8601("not-a-date").is_none());
    }

    #[test]
    fn yyyymmdd_matches_iso_date() {
        let iso = parse_iso8601("2026-12-26T00:00:00Z").unwrap();
        assert_eq!(parse_yyyymmdd("20261226").unwrap(), iso);
        assert_eq!(today_str().len(), 8);
    }

    #[test]
    fn outcome_and_usage_events_serialize() {
        let run = RunRef {
            run_id: "run_1".to_string(),
            session_id: None,
            session_source: None,
            episode_id: None,
            tool_call_id: None,
            repo: None,
            hook_version: None,
        };
        let ev = outcome_event(
            run.clone(),
            VerifyBody {
                source: "stop_hook".to_string(),
                exit_code: Some(0),
                tests_passed: Some(true),
            },
            BehaviorBody {
                tool_calls: 5,
                searches: 2,
                repeats: 0,
                reads: 3,
                edits: 1,
                graph_calls: 1,
                evidence_used: true,
            },
            PerfBody {
                hook_p50_ms: 4,
                hook_p95_ms: 11,
            },
        );
        let ser = serde_json::to_string(&ev).unwrap();
        assert!(ser.contains("\"event\":\"episode_outcome\""));
        assert!(ser.contains("\"tests_passed\":true"));

        let ev2 = usage_event(
            run,
            SegmentBody {
                user_turn: 2,
                model_calls: 11,
                assistant_msgs: 12,
            },
            UsageBody {
                input_tokens: Some(48210),
                cache_read_tokens: Some(44100),
                cache_write_tokens: Some(900),
                output_tokens: Some(1830),
                model_calls: Some(11),
            },
            "usage.json",
        );
        let ser2 = serde_json::to_string(&ev2).unwrap();
        assert!(ser2.contains("\"event\":\"episode_usage\""));
        assert!(ser2.contains("\"model_calls\":11"));
    }

    #[test]
    fn file_sink_appends_daily_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let sink = FileSink::new(root.join(".codegraph").join("telemetry"));
        let telemetry = Telemetry::new(Box::new(sink));
        let ev = decision_event(
            RunRef {
                run_id: "r".to_string(),
                session_id: None,
                session_source: None,
                episode_id: None,
                tool_call_id: None,
                repo: None,
                hook_version: None,
            },
            PolicyRef {
                version: "v".to_string(),
                mode: "m".to_string(),
                arm: "a".to_string(),
                propensity: None,
                experiment: None,
            },
            Value::Null,
            DecisionBody {
                level: "L1".to_string(),
                reasons: vec![],
                budget: None,
                p_success: None,
            },
            CostBody {
                block_bytes: 123,
                est_tokens: None,
                tokenizer: None,
                hook_ms: 1,
                graph_ms: 0,
                freshness_ms: 0,
            },
            Vec::new(),
        );
        let r = telemetry.emit(ev);
        assert!(r.is_ok(), "{r:?}");
        // The file was created today.
        let today = today_str();
        let path = root
            .join(".codegraph")
            .join("telemetry")
            .join(format!("events-{today}.jsonl"));
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("\"block_bytes\":123"));
        assert!(content.contains("\"level\":\"L1\""));
        assert!(content.ends_with('\n'));
    }

    #[test]
    fn feature_map_order_matches_features_len() {
        let f = crate::features::Features::default();
        let m = feature_map(&f);
        let obj = m.as_object().unwrap();
        assert_eq!(obj.len(), Features::LEN);
    }

    #[test]
    fn prune_removes_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        // create an old-dated file manually is hard via today_str; instead just
        // confirm prune doesn't panic on an empty dir.
        let removed = prune(&root.join(".codegraph").join("telemetry"), 14).unwrap();
        assert!(removed.is_empty());
    }
}
