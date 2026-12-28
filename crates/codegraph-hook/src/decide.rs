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
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use crate::config::{load, load_intel, load_telemetry};
use crate::enrich::hijack_block;
use crate::envelope::HookPayload;
use crate::features::extract;
use crate::modules::{MatchedModule, ModuleHost, Normalized, ToolInvocation};
use crate::route::{decide as route_decide, Level};
use crate::shell::{analyze_command, is_pipe_filter, reassemble_command};
use crate::state::session_key;
use crate::telemetry::{
    decision_event, feature_map, CostBody, DecisionBody, EvidenceItem, PolicyRef, RunRef, Telemetry,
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
    // (rewritten, pattern_has_metachar) for the first rg segment, for telemetry.
    let mut rg_rewrite: Option<(bool, bool)> = None;

    for (i, seg) in analysis.segments.iter().enumerate() {
        if seg.unroutable || !seg.is_search {
            continue;
        }
        // No ripgrep on this machine: translate the common invocation so the
        // command still runs (and still produces `file:line:content`).
        if hooks.rewrite_rg
            && seg.program.as_deref() == Some("rg")
            && !crate::modules::rg::rg_available()
        {
            if let Some(argv) = seg.argv.as_ref() {
                let metachar = crate::modules::rg::rg_uses_regex(argv);
                if let Some(cmd) = crate::modules::rg::rg_to_grep(argv) {
                    rg_rewrite.get_or_insert((true, metachar));
                    if cmd != seg.raw {
                        replacements.insert(i, cmd.clone());
                        changed = true;
                        explain.push(format!("hook: no rg, rewrote -> {cmd}"));
                    }
                    continue;
                }
                rg_rewrite.get_or_insert((false, metachar));
            }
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

    if let Some((rewritten, metachar)) = rg_rewrite {
        crate::telemetry::emit_rg_rewrite(root, payload, rewritten, metachar);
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
///
/// Returns `None` when nothing is emitted (pass-through). When `hooks.hijack_action`
/// is `"hijack"` and the output is large enough with every hit mapped to a
/// symbol, the model-facing output is replaced by a compact summary instead of
/// only appending a block.
pub async fn decide_posttooluse(
    api: Arc<GraphApi>,
    root: &Utf8PathBuf,
    payload: &HookPayload,
    output: &str,
    stale: &HashSet<String>,
) -> anyhow::Result<Option<crate::enrich::Outcome>> {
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

    // Rule-based decision (P1 table): the enrichment level for this call.
    let rule_decision = route_decide(
        api.as_ref(),
        root,
        payload,
        output,
        &features,
        hooks.budget_bytes,
        hooks.shadow,
    );

    // Mode dispatch for the append path. Hijack is decided separately below.
    let level_for_emission = match hooks.mode.as_str() {
        "off" => return Ok(None),
        "minimal" => Some(Level::L1),
        "adaptive" => Some(match rule_decision.level {
            crate::route::Level::L0 => Level::L0,
            crate::route::Level::L1 => Level::L1,
            crate::route::Level::L2 => Level::L2,
        }),
        _ => None,
    };

    let mut host = ModuleHost::new();
    for (id, raw) in &modules {
        host.apply_settings(id, raw);
    }

    // Only grep/rg/native-grep are candidates for hijack in Phase 1; Read is
    // deliberately excluded until the read-before-edit case is understood.
    // The module decides eligibility, not the tool name: a shell `rg` arrives
    // as `run_terminal_command`.
    let hijack_module: MatchedModule;
    let stale_filtered;

    let emitted_enrichment = if payload.surface == crate::envelope::Surface::Tool {
        let Some(inv) = ToolInvocation::from_payload(payload) else {
            return Ok(None);
        };
        let Some(matched) = route_tool(&host, &inv) else {
            return Ok(None);
        };
        if matched == MatchedModule::Read
            && crate::modules::read::read_path(&inv)
                .map(|p| stale.contains(&crate::enrich::resolve_file_path(&p, &inv)))
                .unwrap_or(false)
        {
            // The file changed after indexing: its line numbers may be wrong.
            return Ok(None);
        }
        let filtered = filter_stale_matches(output, &inv, matched, stale);
        stale_filtered = filtered.is_some();
        let text = filtered.as_deref().unwrap_or(output);
        hijack_module = matched;
        emit_enriched(
            api.as_ref(),
            &host,
            matched,
            &inv,
            text,
            level_for_emission,
            hooks.budget_bytes,
            &scan,
        )
        .await?
    } else {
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
        let filtered = filter_stale_matches(output, &seg_inv, matched, stale);
        stale_filtered = filtered.is_some();
        let text = filtered.as_deref().unwrap_or(output);
        hijack_module = matched;
        emit_enriched(
            api.as_ref(),
            &host,
            matched,
            &seg_inv,
            text,
            level_for_emission,
            hooks.budget_bytes,
            &scan,
        )
        .await?
    };

    // Hijack is per module (`[modules.<id>.settings] action = "hijack"`).
    // `[hooks] hijack_action` is an override: "off" disables it everywhere,
    // "hijack" forces it, anything else defers to the module.
    let family_eligible = matches!(
        hijack_module,
        MatchedModule::Grep | MatchedModule::Rg | MatchedModule::NativeGrep
    );
    let hijack_enabled = match hooks.hijack_action.as_str() {
        "off" => false,
        "hijack" => family_eligible,
        _ => family_eligible && host.action_of(hijack_module) == "hijack",
    };

    // Any grep-family module measures the candidate (shadow) so the threshold
    // comes from data, even when the module only enriches.
    let orig_bytes = output.len();
    let size_candidate = family_eligible && !stale_filtered && orig_bytes >= hooks.hijack_min_bytes;
    // Hits the graph cannot place are kept verbatim in the replacement, so they
    // do not veto hijack. Past a small bound they would dominate the text, and
    // the replacement would be refused by the size check anyway.
    let unmapped: Vec<(String, u32, String)> = if size_candidate {
        let keys: std::collections::HashSet<(String, u32)> = scan
            .unresolved_hits
            .iter()
            .map(|(p, l)| (crate::enrich::normalize_path(p, None), *l))
            .collect();
        crate::enrich::parse_match_lines(output, None)
            .into_iter()
            .filter(|(p, l, _)| keys.contains(&(p.clone(), *l)))
            .collect()
    } else {
        Vec::new()
    };
    let too_many_unmapped = unmapped.len() > 50;

    let mut shadow_verdict: Option<(&'static str, usize)> = None;
    let mut hijack_text: Option<String> = None;
    if size_candidate && too_many_unmapped {
        shadow_verdict = Some(("shadow_no_coverage", 0));
    } else if size_candidate {
        if let Some(enrichment) = &emitted_enrichment {
            let symbols: Vec<serde_json::Value> = match &enrichment.json {
                Some(value) => evidence_symbols(value),
                None => Vec::new(),
            };
            let text = hijack_block(
                enrichment,
                output,
                orig_bytes,
                hooks.hijack_excerpt_lines,
                hooks.hijack_max_symbols,
                &unmapped,
            );
            // A useful replacement needs a symbol, fits the cap, and really
            // saves space (less than half the original output).
            let verdict = if symbols.is_empty() {
                "shadow_no_symbol"
            } else if text.len() > hooks.hijack_max_bytes {
                "shadow_block_too_big"
            } else if text.len() * 2 >= orig_bytes {
                "shadow_no_saving"
            } else {
                "shadow_would_hijack"
            };
            shadow_verdict = Some((verdict, text.len()));
            if hijack_enabled && verdict == "shadow_would_hijack" {
                hijack_text = Some(text);
            }
        }
    }
    if let Some((verdict, emitted)) = shadow_verdict {
        crate::telemetry::emit_shadow_skip(root, payload, &features, verdict, orig_bytes, emitted);
    }

    let outcome = match (hijack_text, emitted_enrichment) {
        (Some(text), _) => crate::enrich::Outcome::Hijack { text, orig_bytes },
        (None, Some(enrichment)) => crate::enrich::Outcome::Enrich {
            block: cap_block(enrich_text(&enrichment), hooks.max_block_bytes),
        },
        (None, None) => crate::enrich::Outcome::Pass,
    };

    let emitted_bytes = match &outcome {
        crate::enrich::Outcome::Hijack { text, .. } => text.len(),
        crate::enrich::Outcome::Enrich { block } => block.len(),
        crate::enrich::Outcome::Pass => 0,
    };

    // Build telemetry event (always, even when we skip enrich).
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
        let policy = PolicyRef {
            version: "rules-0".to_string(),
            mode: hooks.mode.clone(),
            arm: "rules".to_string(),
            propensity: Some(1.0),
            experiment: None,
        };
        let level = match &outcome {
            crate::enrich::Outcome::Hijack { .. } => "hijack",
            crate::enrich::Outcome::Enrich { .. } => "enrich",
            crate::enrich::Outcome::Pass => "pass",
        };
        let decision_body = DecisionBody {
            level: level.to_string(),
            reasons: vec![level.to_string()],
            budget: None,
            p_success: None,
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

    Ok(Some(outcome))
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

/// Cut an enrichment block at a line boundary when it exceeds `cap` bytes.
///
/// A 20 KB block next to a grep result costs more input than the result itself,
/// so the cap keeps the head (the symbols already ranked) and points at the
/// query tools for the rest. `cap == 0` keeps the block whole.
fn cap_block(text: String, cap: usize) -> String {
    if cap == 0 || text.len() <= cap {
        return text;
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(nl) = text[..end].rfind('\n') {
        end = nl;
    }
    let mut out = text;
    out.truncate(end);
    out.push_str("\n… block truncated (codegraph_symbol / codegraph_callers have the detail)\n");
    out
}

/// Drop match lines whose file changed after indexing.
///
/// Only line-oriented match output is filtered; the original result the agent
/// sees is untouched, because this text is what the enricher reads. Returns
/// `None` when nothing was dropped, so callers can keep the borrowed original.
fn filter_stale_matches(
    output: &str,
    inv: &ToolInvocation,
    matched: MatchedModule,
    stale: &HashSet<String>,
) -> Option<String> {
    if stale.is_empty()
        || !matches!(
            matched,
            MatchedModule::Grep
                | MatchedModule::Rg
                | MatchedModule::NativeGrep
                | MatchedModule::Find
                | MatchedModule::Sed
        )
    {
        return None;
    }
    let mut kept = String::with_capacity(output.len());
    let mut dropped = false;
    for line in output.lines() {
        let skip = crate::enrich::split_match_line(line)
            .map(|(path, _, _)| stale.contains(&crate::enrich::resolve_file_path(path, inv)))
            .unwrap_or(false);
        if skip {
            dropped = true;
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    dropped.then_some(kept)
}

/// Text to append for an enrichment: the rendered block, else its JSON payload
/// (`format = "json"` renders no block but still has data to emit).
fn enrich_text(enrichment: &crate::enrich::Enrichment) -> String {
    enrichment
        .block
        .clone()
        .filter(|b| !b.is_empty())
        .or_else(|| {
            enrichment
                .json
                .as_ref()
                .and_then(|j| serde_json::to_string(j).ok())
        })
        .unwrap_or_default()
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
