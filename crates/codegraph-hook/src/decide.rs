//! Hook decision logic.
//!
//! `decide_pretooluse` normalizes output flags so the real command emits
//! `file:line:content`. `decide_posttooluse` parses the real result and asks
//! the module to enrich it. Both are fail-open: on any error they return
//! `None` (pass through).
//!
//! Shell commands are split into segments on unquoted `&&`, `||`, `;`, `|`,
//! newline (see `shell::analyze_command`). Each search segment is normalized /
//! enriched independently with its own effective cwd (from literal `cd`
//! segments). Non-search segments are passed through byte-identical.

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::config::{load, load_intel, load_telemetry};
use crate::envelope::HookPayload;
use crate::features::extract;
use crate::intel::IntelEngine;
use crate::modules::{MatchedModule, ModuleHost, Normalized, ToolInvocation};
use crate::route::{decide as route_decide, Level};
use crate::shell::{analyze_command, is_pipe_filter, reassemble_command};
use crate::state::session_key;
use crate::telemetry::{
    decision_event, feature_map, BudgetBody, CostBody, DecisionBody, EvidenceItem, PolicyRef,
    RunRef, Telemetry,
};

/// Action decided by the hook.
#[derive(Debug, Clone, Default)]
pub enum Action {
    /// Emit nothing; run the original invocation unchanged.
    #[default]
    PassThrough,
    /// Emit a normalized command / tool input (updatedInput).
    Normalize(Normalized),
}

/// Build a base shell `ToolInvocation` from a payload without lexing — the
/// shell lexer rejects compound commands, so shell routing is segment-based.
fn shell_invocation_from_payload(payload: &HookPayload) -> Option<ToolInvocation> {
    let raw = payload.command.as_ref()?;
    Some(ToolInvocation {
        surface: crate::envelope::Surface::Shell,
        program: String::new(),
        subcommand: None,
        argv: Vec::new(),
        tool_input: payload.tool_input.clone(),
        cwd: payload.cwd.clone(),
        workspace_root: payload.workspace_root.clone(),
        raw: Some(raw.clone()),
    })
}

/// Route a native tool invocation to its module.
fn route_tool(host: &ModuleHost, inv: &ToolInvocation) -> Option<MatchedModule> {
    host.route(inv)
}

/// Find the segment whose output should be enriched. For a plain pipe filter
/// (`head`, `wc`, …) walk left across filters to the nearest search segment.
/// For `&&` / `;` chains only the final segment counts.
fn target_segment(analysis: &crate::shell::CommandAnalysis) -> Option<usize> {
    let last = analysis.segments.len().saturating_sub(1);
    let last_seg = &analysis.segments[last];
    if is_pipe_filter(last_seg.program.as_deref()) {
        for i in (0..last).rev() {
            let seg = &analysis.segments[i];
            if seg.is_search {
                return Some(i);
            }
            if !is_pipe_filter(seg.program.as_deref()) {
                break;
            }
        }
        None
    } else if last_seg.is_search && !last_seg.unroutable {
        Some(last)
    } else {
        None
    }
}

/// Build a per-segment `ToolInvocation` with the segment's argv and cwd.
fn segment_invocation(
    payload: &HookPayload,
    segment: &crate::shell::CommandSegment,
    cwd: Option<&Utf8PathBuf>,
) -> ToolInvocation {
    ToolInvocation {
        surface: crate::envelope::Surface::Shell,
        program: segment.program.clone().unwrap_or_default(),
        subcommand: None,
        argv: segment.argv.clone().unwrap_or_default(),
        tool_input: payload.tool_input.clone(),
        cwd: cwd.cloned(),
        workspace_root: payload.workspace_root.clone(),
        raw: Some(segment.raw.clone()),
    }
}

/// PreToolUse decision: only normalization happens here. Enrichment is
/// PostToolUse.
pub fn decide_pretooluse(root: &Utf8PathBuf, payload: &HookPayload) -> anyhow::Result<Action> {
    let (hooks, modules) = load(root);
    if !hooks.enabled {
        return Ok(Action::PassThrough);
    }
    let mut host = ModuleHost::new();
    for (id, raw) in &modules {
        host.apply_settings(id, raw);
    }

    // Native tool path: single program, unchanged behaviour.
    if payload.surface == crate::envelope::Surface::Tool {
        let Some(inv) = ToolInvocation::from_payload(payload) else {
            return Ok(Action::PassThrough);
        };
        let Some(matched) = route_tool(&host, &inv) else {
            return Ok(Action::PassThrough);
        };
        let normalized = host.normalize(matched, &inv)?;
        if normalized.is_none() {
            return Ok(Action::PassThrough);
        }
        return Ok(Action::Normalize(normalized.unwrap_or_default()));
    }

    // Shell path: segment-aware. Build the base invocation without lexing so
    // compound commands are not rejected up front.
    let Some(inv) = shell_invocation_from_payload(payload) else {
        return Ok(Action::PassThrough);
    };
    let base_cwd = inv.root();
    let analysis = analyze_command(inv.raw.as_deref().unwrap_or_default(), base_cwd);

    let mut replacements: HashMap<usize, String> = HashMap::new();
    let mut changed = false;
    let mut explain: Vec<String> = Vec::new();

    for (i, seg) in analysis.segments.iter().enumerate() {
        if seg.unroutable || !seg.is_search {
            continue;
        }
        let seg_inv = segment_invocation(payload, seg, analysis.segment_cwd[i].as_ref());
        // Route through the host so `programs` and `enabled` are honoured.
        let Some(matched) = host.route(&seg_inv) else {
            continue;
        };
        let normalized = host.normalize(matched, &seg_inv)?;
        if let Some(n) = normalized {
            if let Some(cmd) = n.command {
                if cmd != seg.raw {
                    replacements.insert(i, cmd);
                    changed = true;
                }
            }
            explain.extend(n.explain);
        }
    }

    if !changed {
        return Ok(Action::PassThrough);
    }
    let new_command = reassemble_command(&analysis.segments, &replacements);
    explain.push(format!(
        "hook: normalized compound command -> {}",
        new_command
    ));
    Ok(Action::Normalize(Normalized {
        command: Some(new_command),
        tool_input: None,
        explain,
    }))
}

/// Does this payload run a shell `grep`/`rg` search?
///
/// Used to label an empty result: a search that matched nothing is normal, but
/// one that should have matched and came back empty is an environment failure
/// (a shell function shadowing the binary), and it must not be folded into the
/// hook's cost.
pub fn is_grep_command(payload: &HookPayload) -> bool {
    let Some(cmd) = payload.command.as_deref() else {
        return false;
    };
    crate::shell::analyze_command(cmd, None)
        .segments
        .iter()
        .any(|s| {
            s.is_search
                && matches!(
                    s.program.as_deref(),
                    Some("grep" | "egrep" | "fgrep" | "rg")
                )
        })
}

/// Decide, from the text alone, that a shell search needs no block.
///
/// Reading the graph means loading the whole index into the hook process
/// (~1.6 s on a mid-size repo), which dwarfs everything else the hook does. A
/// one-to-three-line shell `grep` has already shown the agent the enclosing
/// line, so the block adds rows the agent did not ask for at the cost of a full
/// index load. Anything the router escalates on — ambiguity, a mock or fixture
/// hit, a failing test, an unresolved path — needs the graph and is left to
/// [`decide_posttooluse`].
pub fn prescreen_skip(
    root: &Utf8PathBuf,
    payload: &HookPayload,
    output: &str,
) -> Option<&'static str> {
    let (hooks, _) = load(root);
    if !hooks.enabled || !hooks.skip_trivial_shell {
        return None;
    }
    // Shadow mode exists to record what a policy would have decided, which
    // needs the features the graph supplies.
    if !matches!(hooks.mode.as_str(), "full" | "adaptive") {
        return None;
    }
    if payload.surface != crate::envelope::Surface::Shell || !is_grep_command(payload) {
        return None;
    }
    let matches = crate::enrich::parse_match_lines(output, None);
    if matches.is_empty() || matches.len() > 3 {
        return None;
    }
    let file = &matches[0].0;
    if matches.iter().any(|(path, _, _)| path != file) {
        return None;
    }
    let low = file.to_ascii_lowercase();
    if ["mock", "fake", "stub", "fixture", "test", "spec"]
        .iter()
        .any(|needle| low.contains(needle))
    {
        return None;
    }
    Some("trivial_shell_search")
}

/// Log that enrichment was skipped for an operational reason (`stale_index`).
///
/// Telemetry must keep flowing while the agent edits code — that is exactly
/// when the index is stale and most tool calls happen. Text-only features are
/// still useful (hits, files, tool, session), so the decision is recorded with
/// graph-backed features left at zero.
pub fn log_skipped(root: &Utf8PathBuf, payload: &HookPayload, output: &str, reason: &str) {
    let (hooks, _) = load(root);
    if !hooks.enabled {
        return;
    }
    let telemetry_cfg = load_telemetry(root);
    if !telemetry_cfg.enabled {
        return;
    }

    let (session_key_str, session_source) = session_key(
        root,
        payload.root().unwrap_or(root.as_ref()),
        payload.session_id.as_deref(),
        std::env::var("CODEGRAPH_RUN_ID").ok().as_deref(),
    );
    let source = match session_source {
        crate::state::SessionSource::Harness => "harness",
        crate::state::SessionSource::Env => "env",
        crate::state::SessionSource::Fallback => "fallback",
    };

    let cwd = payload.root().map(|p| p.to_path_buf());
    let matches = crate::enrich::parse_match_lines(output, cwd.as_ref());
    let mut files: Vec<&str> = matches.iter().map(|(p, _, _)| p.as_str()).collect();
    files.sort_unstable();
    files.dedup();

    let features = crate::features::Features {
        hits: matches.len() as f64,
        files: files.len() as f64,
        tool_grep: u8::from(
            payload
                .command
                .as_deref()
                .is_some_and(|c| c.contains("grep")),
        ),
        tool_read: u8::from(matches!(payload.tool_name.as_str(), "read_file" | "Read")),
        ..Default::default()
    };

    let run = RunRef {
        run_id: session_key_str,
        session_id: payload.session_id.clone(),
        session_source: Some(source.to_string()),
        episode_id: None,
        tool_call_id: payload.tool_call_id.clone(),
        repo: Some(crate::features::sha256_hex(root.as_str())),
        hook_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    let policy = PolicyRef {
        version: "rules-0".to_string(),
        mode: hooks.mode.clone(),
        arm: "skipped".to_string(),
        propensity: Some(1.0),
        experiment: None,
    };
    let decision = DecisionBody {
        level: "L0".to_string(),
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

    let sink: Box<dyn crate::telemetry::Sink> = Box::new(crate::telemetry::FileSink::new(
        root.join(&telemetry_cfg.dir),
    ));
    let telemetry = Telemetry::new(sink);
    let _ = telemetry.emit(decision_event(
        run,
        policy,
        feature_map(&features),
        decision,
        cost,
        Vec::new(),
    ));
    let _ = telemetry.flush();
}

/// PostToolUse decision: enrich the real result.
///
/// P0 behavior: telemetry + shadow decision are computed, but output is only
/// changed when `mode == "full"` (current behavior). `mode == "adaptive"`
/// does not yet alter output; it logs what it would have done.
pub async fn decide_posttooluse(
    api: Arc<GraphApi>,
    root: &Utf8PathBuf,
    payload: &HookPayload,
    output: &str,
) -> anyhow::Result<Option<crate::enrich::Enrichment>> {
    let (hooks, modules) = load(root);
    if !hooks.enabled || output.is_empty() {
        return Ok(None);
    }

    let telemetry_cfg = load_telemetry(root);
    let intel_cfg = load_intel(root);
    let started = Instant::now();

    // Session key: harness session_id > CODEGRAPH_RUN_ID > fallback bucket.
    let (session_key_str, session_source) = session_key(
        root,
        payload.root().unwrap_or(root.as_ref()),
        payload.session_id.as_deref(),
        std::env::var("CODEGRAPH_RUN_ID").ok().as_deref(),
    );
    let session_source_str = match session_source {
        crate::state::SessionSource::Harness => "harness".to_string(),
        crate::state::SessionSource::Env => "env".to_string(),
        crate::state::SessionSource::Fallback => "fallback".to_string(),
    };

    // Feature extraction (async: calls graph for fan_in/fan_out/etc).
    // Persisted session state so `repeat_search`, `tool_calls_in_episode`,
    // `edits_unread` and the episode boundary reflect real history instead of
    // being zero on every invocation. Saved again after each decision below.
    let mut state = crate::state::load(root, &session_key_str, session_source);
    state.inc_tool_calls();
    let (features, scan) = extract(
        api.as_ref(),
        root,
        payload,
        output,
        &mut state,
        started,
        &intel_cfg.state_model,
    )
    .await;

    // Rule-based decision (P1 table). Used as fallback and as champion input at P2.
    let rule_decision = route_decide(
        api.as_ref(),
        root,
        payload,
        output,
        &features,
        hooks.budget_bytes,
        hooks.shadow,
    );

    // P2 intelligence engine: champion + epsilon-greedy explorer.
    let mut engine = IntelEngine::new(
        root.join(".codegraph")
            .join("intel")
            .as_std_path()
            .to_path_buf(),
        intel_cfg.epsilon,
        intel_cfg.epsilon_cap_per_session,
        intel_cfg.p_min,
    );

    // Feature vector for decision model (scores derived from rule decision + costs).
    let scores = [
        rule_level_score(&rule_decision, &features, 0),
        rule_level_score(&rule_decision, &features, 1),
        rule_level_score(&rule_decision, &features, 2),
    ];

    // Explore/exploit pick, masked by P(success) ≥ P_min.
    let pick = engine.pick(&scores);

    // Emptiness is decided by the emitting module, not by the feature scan:
    // `scan.facts` only describes grep output, so a Read payload (no
    // `file:line` lines) would look empty even though the read module can
    // summarize its symbols. `emit_evidence` returns `None` when the module
    // yields no symbols, and telemetry below reports the level that was
    // actually emitted.

    // Mode dispatch:
    //   off        -> pass through (no enrichment)
    //   full       -> current behaviour (block + caller/callee/flow)
    //   minimal    -> Level 1 pointer only (id, loc, counts)
    //   adaptive   -> P2 pick (rule-based fallback if no engine)
    //   shadow     -> emit like full, decision already logged
    let mut level_for_emission = match hooks.mode.as_str() {
        "off" => return Ok(None),
        "full" => None,
        "minimal" => Some(Level::L1),
        "shadow" => None,
        "adaptive" => pick.map(|p| match p.action {
            0 => Level::L0,
            1 => Level::L1,
            _ => Level::L2,
        }),
        _ => None,
    };
    if hooks.mode == "adaptive" && pick.is_none() {
        // All actions masked by P_min — fall back to the rule table's verdict so
        // telemetry still fires and the agent gets a consistent response.
        level_for_emission = Some(match rule_decision.level {
            crate::route::Level::L0 => Level::L0,
            crate::route::Level::L1 => Level::L1,
            crate::route::Level::L2 => Level::L2,
        });
    }

    let mut host = ModuleHost::new();
    for (id, raw) in &modules {
        host.apply_settings(id, raw);
    }

    // Emit enrichment (native tool path or shell path), capturing real bytes.
    let emitted_enrichment = if payload.surface == crate::envelope::Surface::Tool {
        let Some(inv) = ToolInvocation::from_payload(payload) else {
            return Ok(None);
        };
        let Some(matched) = route_tool(&host, &inv) else {
            return Ok(None);
        };
        emit_enriched(
            api.as_ref(),
            &host,
            matched,
            &inv,
            output,
            level_for_emission,
            hooks.budget_bytes,
            &scan,
        )
        .await?
    } else {
        // Shell path.
        let Some(inv) = shell_invocation_from_payload(payload) else {
            return Ok(None);
        };
        let base_cwd = inv.root();
        let analysis = analyze_command(inv.raw.as_deref().unwrap_or_default(), base_cwd);

        let Some(target) = target_segment(&analysis) else {
            return Ok(None);
        };
        let seg = &analysis.segments[target];
        if seg.unroutable {
            return Ok(None);
        }
        let seg_inv = segment_invocation(payload, seg, analysis.segment_cwd[target].as_ref());
        let Some(matched) = host.route(&seg_inv) else {
            return Ok(None);
        };
        emit_enriched(
            api.as_ref(),
            &host,
            matched,
            &seg_inv,
            output,
            level_for_emission,
            hooks.budget_bytes,
            &scan,
        )
        .await?
    };
    let emitted_bytes = emitted_enrichment
        .as_ref()
        .and_then(|e| e.block.as_ref())
        .map(|b| b.len())
        .unwrap_or(0);

    // Record a decision sample for reward labeling (P2): action taken,
    // level emitted, real bytes. `emitted_level` is the level that actually
    // produced output: when the module yielded no symbols the hook emits
    // nothing, so the transcript and telemetry both see L0.
    let planned_level = pick
        .map(|p| level_to_str(p.action).to_string())
        .unwrap_or_else(|| format!("{:?}", rule_decision.level));
    let emitted_level = if emitted_bytes == 0 {
        "L0".to_string()
    } else if planned_level == "L2"
        && !emitted_enrichment
            .as_ref()
            .and_then(|e| e.block.as_ref())
            .map(|b| b.contains("\"v\":1"))
            .unwrap_or(false)
    {
        // L2 evidence exceeded the budget and degraded to the pointer block.
        "L1".to_string()
    } else {
        planned_level.clone()
    };
    let emitted_action = match emitted_level.as_str() {
        "L0" => 0,
        "L1" => 1,
        _ => 2,
    };
    let mut emitted_reasons = rule_decision.reasons.clone();
    if emitted_bytes == 0 && planned_level != "L0" {
        emitted_reasons.push("no_symbol".to_string());
    }

    state.record_decision(emitted_action, &emitted_level, emitted_bytes as u64);

    // Update session counters with real emitted bytes so cost telemetry and
    // per-episode counters reflect actual hook output.
    state.inc_emit();
    state.inc_bytes(emitted_bytes as u64);

    // P2 reward label: reward = 1.0 when a block was emitted (agent got
    // context), 0.0 when nothing was emitted. This is a heuristic prior — the
    // real reward (block actually used vs agent refetched) is learned from
    // repeat reads / searches in Phase 4.
    let reward = if emitted_bytes > 0 { 1.0 } else { 0.0 };
    let lr = 0.1;
    let feats = features.as_vec();
    engine.update(&feats, emitted_action, reward, lr);
    let _ = engine.save();
    let _ = crate::state::save(root, &state);

    // Build telemetry event (always, even when we skip enrich), now with real
    // block bytes. Safe because mode==off returned above.
    if telemetry_cfg.enabled {
        let sink: Box<dyn crate::telemetry::Sink> = Box::new(crate::telemetry::FileSink::new(
            root.join(&telemetry_cfg.dir),
        ));
        let telemetry = Telemetry::new(sink);
        let repo_hash = Some(crate::features::sha256_hex(root.to_string().as_ref()));
        let run = RunRef {
            run_id: session_key_str.clone(),
            session_id: payload.session_id.clone(),
            session_source: Some(session_source_str.clone()),
            episode_id: Some(state.episode),
            tool_call_id: payload.tool_call_id.clone(),
            repo: repo_hash,
            hook_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        };
        // Without a trained champion the pick is the rule table's verdict; label
        // it as such instead of claiming a learned policy acted.
        let has_champion = engine.champion.is_some();
        let (arm, propensity) = match (&pick, has_champion) {
            (Some(p), true) => (
                match p.arm {
                    crate::intel::Arm::Champion => "champion".to_string(),
                    crate::intel::Arm::Explore => "explore".to_string(),
                },
                p.propensity,
            ),
            _ => ("rules".to_string(), 1.0),
        };
        let policy = PolicyRef {
            version: if has_champion { "champion" } else { "rules-0" }.to_string(),
            mode: hooks.mode.clone(),
            arm,
            propensity: Some(propensity),
            experiment: None,
        };
        let decision_body = DecisionBody {
            level: emitted_level.clone(),
            reasons: emitted_reasons.clone(),
            budget: if hooks.budget_bytes > 0 {
                Some(BudgetBody {
                    cap: hooks.budget_bytes as u64,
                    used: emitted_bytes as u64,
                    truncated: emitted_bytes > hooks.budget_bytes,
                })
            } else {
                None
            },
            // Only meaningful once a champion exists: the rule table's score is a
            // heuristic prior, not a calibrated success probability.
            p_success: if has_champion {
                pick.map(|p| sigmoid(p.scores[p.action as usize]))
            } else {
                None
            },
        };
        let cost = CostBody {
            block_bytes: emitted_bytes as u64,
            est_tokens: None,
            tokenizer: None,
            hook_ms: started.elapsed().as_millis() as u64,
            graph_ms: 0,
            freshness_ms: features.freshness_ms as u64,
        };
        let evidence: Vec<EvidenceItem> = Vec::new();
        let ev = decision_event(
            run,
            policy,
            feature_map(&features),
            decision_body,
            cost,
            evidence,
        );
        let _ = telemetry.emit(ev);
        let _ = telemetry.flush();
    }

    Ok(emitted_enrichment)
}

/// Emit enrichment through the matched module, honouring `level`:
/// - `None` -> full block (current behaviour).
/// - `Some(Level::L0)` -> skip (pass through).
/// - `Some(Level::L1)` -> compact pointer block.
/// - `Some(Level::L2)` -> evidence block (budget-capped).
#[allow(clippy::too_many_arguments)]
async fn emit_enriched(
    api: &GraphApi,
    host: &ModuleHost,
    matched: MatchedModule,
    inv: &ToolInvocation,
    output: &str,
    level: Option<Level>,
    budget_bytes: usize,
    scan: &crate::features::GraphScan,
) -> anyhow::Result<Option<crate::enrich::Enrichment>> {
    match level {
        Some(Level::L0) => return Ok(None),
        Some(Level::L2) => {
            return emit_evidence(api, host, matched, inv, output, budget_bytes, scan).await;
        }
        _ => {}
    }
    let Some(full) = host.enrich_module(matched, api, inv, output).await? else {
        return Ok(None);
    };
    match level {
        Some(Level::L1) => {
            // Replace block with compact pointer; keep explain.
            let pointer = render_pointer_block(&full);
            Ok(Some(crate::enrich::Enrichment {
                block: pointer,
                json: full.json,
                explain: full.explain,
            }))
        }
        _ => Ok(Some(full)),
    }
}

/// Render a compact L1 pointer block: symbol id/location + caller/callee/impl counts.
fn render_pointer_block(enrichment: &crate::enrich::Enrichment) -> Option<String> {
    let Some(block) = &enrichment.block else {
        return None;
    };
    let mut out = String::new();
    out.push_str("\n-- codegraph enrichment --\n");
    // The full block is `-- codegraph enrichment --\n{symbol}:{file}:{line}-{end} [{kind}]\n...`;
    // Extract symbol header lines (skip the leading banner) and compress to id/loc/counts.
    let mut header = String::new();
    for line in block.lines() {
        // The module block starts with a blank line and the banner; neither is
        // symbol text, and keeping the banner produced a doubled header.
        if line.trim().is_empty() || line.trim() == "-- codegraph enrichment --" {
            continue;
        }
        if line.starts_with("  callers")
            || line.starts_with("  callees")
            || line.starts_with("  flow")
        {
            continue;
        }
        header.push_str(line);
        header.push(' ');
    }
    if header.trim().is_empty() {
        return None;
    }
    out.push_str(header.trim());
    out.push('\n');
    if !enrichment.explain.is_empty() {
        out.push_str(&format!("  explain: {}\n", enrichment.explain.join("; ")));
    }
    // The pointer is a budgeted level: keep it short so a file with many
    // symbols does not turn L1 into a block larger than the L2 it replaced.
    let cap = crate::route::L1_MAX_BYTES as usize;
    if out.len() > cap {
        let mut end = cap;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push('…');
        out.push('\n');
    }
    Some(out)
}

/// Flatten a module's enrichment JSON into a symbol list.
///
/// Modules emit either `{"sym": [...]}` (evidence shape) or a symbol-keyed map
/// of per-symbol arrays (`aggregate` output used by grep/read). An empty map
/// means the module resolved nothing, which must not become a block.
fn evidence_symbols(value: &serde_json::Value) -> Vec<serde_json::Value> {
    if let Some(arr) = value.get("sym").and_then(|s| s.as_array()) {
        return arr.clone();
    }
    match value {
        serde_json::Value::Object(map) => {
            let mut out = Vec::new();
            for v in map.values() {
                match v {
                    serde_json::Value::Array(items) => out.extend(items.iter().cloned()),
                    other => out.push(other.clone()),
                }
            }
            out
        }
        serde_json::Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    }
}

/// Emit L2 evidence JSON compact block, budget-capped.
///
/// The module's own enrichment (`full.json`) is preferred because it carries
/// the symbols that module actually resolved. Falls back to the feature scan
/// facts only when the module produced no JSON. If there are no symbols at
/// all, returns `Ok(None)` so an empty block never reaches the model.
///
/// Budget is enforced by degrading to the L1 pointer when the evidence block
/// would exceed `budget_bytes`; it never slices the JSON mid-codepoint.
async fn emit_evidence(
    api: &GraphApi,
    host: &ModuleHost,
    matched: MatchedModule,
    inv: &ToolInvocation,
    output: &str,
    budget_bytes: usize,
    scan: &crate::features::GraphScan,
) -> anyhow::Result<Option<crate::enrich::Enrichment>> {
    let Some(full) = host.enrich_module(matched, api, inv, output).await? else {
        return Ok(None);
    };

    // Prefer the module's own symbol JSON; fall back to feature-scan facts.
    let module_json = full.json.clone();
    let symbols: Vec<serde_json::Value> = match module_json {
        Some(value) if !value.is_null() => evidence_symbols(&value),
        _ => scan
            .facts
            .iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "name": s.name,
                    "kind": s.kind,
                    "loc": s.loc,
                    "rel": {
                        "callers": s.fan_in,
                        "callees": s.fan_out,
                    },
                    "ev": [
                        {"t": "def", "loc": s.def_loc}
                    ],
                })
            })
            .collect(),
    };

    if symbols.is_empty() {
        // No symbols to report — emitting an empty body wastes a turn and a
        // full index load. Let the caller fall back to L1 pointer or nothing.
        return Ok(None);
    }

    let evidence = serde_json::json!({
        "v": 1,
        "trunc": false,
        "sym": symbols,
    });
    let evidence_str = serde_json::to_string(&evidence)?;
    let too_big = budget_bytes > 0 && evidence_str.len() > budget_bytes;
    let block = if too_big {
        // Degrade to the L1 pointer instead of slicing invalid JSON.
        return Ok(Some(crate::enrich::Enrichment {
            block: render_pointer_block(&full),
            json: full.json,
            explain: full.explain,
        }));
    } else {
        format!("\n-- codegraph enrichment --\n{}", evidence_str)
    };

    Ok(Some(crate::enrich::Enrichment {
        block: Some(block),
        json: Some(evidence),
        explain: full.explain,
    }))
}

/// Score for each level given the rule decision + features. Higher = more likely useful.
fn rule_level_score(
    decision: &crate::route::Decision,
    features: &crate::features::Features,
    action: u32,
) -> f64 {
    // Action 0=L0 (skip), 1=L1 (pointer), 2=L2 (evidence).
    // Use rule decision level as prior, adjusted by cost/ambiguity signals.
    let rule_level = match decision.level {
        crate::route::Level::L0 => 0u32,
        crate::route::Level::L1 => 1u32,
        crate::route::Level::L2 => 2u32,
    };
    let mut score = if action == rule_level { 1.0 } else { -1.0 };
    // Penalize expensive actions.
    let cost_penalty = (decision.est_bytes as f64) / 1000.0;
    score -= cost_penalty
        * match action {
            0 => 0.0,
            1 => 0.5,
            _ => 1.0,
        };
    // Boost L2 when ambiguity/mock present.
    if action == 2 && (features.ambiguous > 0.0 || features.mock_count > 0.0) {
        score += 2.0;
    }
    // Boost L0 when unique low fan-in.
    if action == 0 && features.unique_symbols <= 1.0 && features.fan_in <= 1.0 {
        score += 1.0;
    }
    score
}

/// Map action id to Level string.
fn level_to_str(action: u32) -> &'static str {
    match action {
        0 => "L0",
        1 => "L1",
        _ => "L2",
    }
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_config_passes_through() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = false\n",
        )
        .unwrap();
        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep foo src/" },
        }));
        assert!(matches!(
            decide_pretooluse(&root, &payload).unwrap(),
            Action::PassThrough
        ));
    }

    #[test]
    fn stale_index_still_logs_a_decision() {
        // Losing samples while the agent edits code would bias the dataset;
        // a stale index must record the skip, not go silent.
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();
        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "run_terminal_command",
            "cwd": root,
            "tool_input": { "command": "grep -nH foo src/a.rs" },
            "tool_result": "src/a.rs:1:fn foo() {}\nsrc/a.rs:9:foo();",
            "session_id": "s-stale",
        }));
        log_skipped(
            &root,
            &payload,
            "src/a.rs:1:fn foo() {}\nsrc/a.rs:9:foo();",
            "stale_index",
        );

        let telemetry_dir = root.join(".codegraph").join("telemetry");
        let mut text = String::new();
        for entry in std::fs::read_dir(&telemetry_dir).unwrap().flatten() {
            if let Ok(content) = std::fs::read_to_string(entry.path()) {
                text.push_str(&content);
            }
        }
        assert!(text.contains("\"reasons\":[\"stale_index\"]"), "{text}");
        assert_eq!(text.matches("\"event\":").count(), 1, "{text}");
        assert!(text.contains("\"hits\":2"), "{text}");
        assert!(text.contains("\"files\":1"), "{text}");
    }

    #[test]
    fn stale_skip_is_silent_when_hooks_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = false\n",
        )
        .unwrap();
        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "run_terminal_command",
            "cwd": root,
            "tool_input": { "command": "grep -nH foo a.rs" },
            "tool_result": "a.rs:1:fn foo() {}",
        }));
        log_skipped(&root, &payload, "a.rs:1:fn foo() {}", "stale_index");
        assert!(
            !root.join(".codegraph").join("telemetry").exists(),
            "disabled hooks must not write telemetry"
        );
    }

    #[test]
    fn disabled_module_passes_through() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n[modules.grep]\nkind = \"tool\"\nenabled = false\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep foo src/" },
        }));
        assert!(matches!(
            decide_pretooluse(&root, &payload).unwrap(),
            Action::PassThrough
        ));
    }

    #[test]
    fn normalize_grep_adds_flags() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep foo src/" },
        }));
        let action = decide_pretooluse(&root, &payload).unwrap();
        let Action::Normalize(n) = action else {
            panic!("expected Normalize, got {action:?}");
        };
        let cmd = n.command.unwrap();
        assert!(cmd.contains("-n"), "{cmd}");
        assert!(cmd.contains("-H"), "{cmd}");
        assert!(cmd.contains("--color=never"), "{cmd}");
        // Flags are in the option section, before the operands.
        let color = cmd.find("--color=never").unwrap();
        let pattern = cmd.find("foo").unwrap();
        assert!(color < pattern, "{cmd}");
    }

    #[test]
    fn normalize_compound_cd_grep() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph").join("src")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "cd src && grep -n foo ." },
            "cwd": root,
        }));
        let action = decide_pretooluse(&root, &payload).unwrap();
        let Action::Normalize(n) = action else {
            panic!("expected Normalize, got {action:?}");
        };
        let cmd = n.command.unwrap();
        assert!(cmd.contains("cd src && command grep"), "{cmd}");
        assert!(cmd.contains("--color=never"), "{cmd}");
    }

    #[test]
    fn pipe_to_head_normalizes_grep_segment() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "cat a.rs | grep foo | head" },
            "cwd": root,
        }));
        let action = decide_pretooluse(&root, &payload).unwrap();
        let Action::Normalize(n) = action else {
            panic!("expected Normalize, got {action:?}");
        };
        let cmd = n.command.unwrap();
        assert!(cmd.contains("cat a.rs | command grep"), "{cmd}");
        assert!(cmd.ends_with("| head"), "{cmd}");
    }

    #[test]
    fn semicolon_chain_normalizes_grep_segment_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep a; echo done" },
            "cwd": root,
        }));
        let action = decide_pretooluse(&root, &payload).unwrap();
        let Action::Normalize(n) = action else {
            panic!("expected Normalize, got {action:?}");
        };
        let cmd = n.command.unwrap();
        assert!(cmd.contains("grep"), "{cmd}");
        assert!(cmd.ends_with("; echo done"), "{cmd}");
    }

    #[test]
    fn var_assignment_prefix_routes() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "VAR=1 rg foo src/" },
            "cwd": root,
        }));
        let action = decide_pretooluse(&root, &payload).unwrap();
        let Action::Normalize(n) = action else {
            panic!("expected Normalize, got {action:?}");
        };
        let cmd = n.command.unwrap();
        assert!(cmd.contains("rg"), "{cmd}");
    }

    #[test]
    fn redirect_segment_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep foo > out.txt && echo done" },
            "cwd": root,
        }));
        // The grep segment has a redirect (unroutable), echo is not search:
        // nothing to normalize.
        assert!(matches!(
            decide_pretooluse(&root, &payload).unwrap(),
            Action::PassThrough
        ));
    }

    #[test]
    fn dynamic_cd_passes_through() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            "[hooks]\nenabled = true\n",
        )
        .unwrap();

        let payload = HookPayload::from_value(serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "cd \"$DIR\" && grep foo" },
            "cwd": root,
        }));
        assert!(matches!(
            decide_pretooluse(&root, &payload).unwrap(),
            Action::PassThrough
        ));
    }

    #[test]
    fn pointer_block_carries_def_label() {
        // An L2 block whose definition range differs from the hit line must keep
        // the `def:` label even when degraded to the L1 pointer by the budget.
        let full = crate::enrich::Enrichment {
            block: Some("report.rs def:73-105 hit:83  check_closeness  [function]\n".to_string()),
            json: None,
            explain: Vec::new(),
        };
        let pointer = render_pointer_block(&full).expect("pointer present");
        assert!(pointer.contains("def:73-105"), "{pointer}");
        assert!(pointer.contains("hit:83"), "{pointer}");
    }
}
