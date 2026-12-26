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

use crate::config::{load, load_telemetry};
use crate::envelope::HookPayload;
use crate::features::extract;
use crate::modules::{MatchedModule, ModuleHost, Normalized, ToolInvocation};
use crate::route::decide as route_decide;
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
    let state =
        crate::state::SessionState::new(session_key_str.clone(), session_source_str.clone());
    let features = extract(api.as_ref(), root, payload, output, &state, started).await;

    // Rule-based decision (shadow at P0).
    let decision = route_decide(
        api.as_ref(),
        root,
        payload,
        output,
        &features,
        hooks.budget_bytes,
        hooks.shadow,
    );

    // Build telemetry event (always, even when we skip enrich).
    if telemetry_cfg.enabled {
        let sink: Box<dyn crate::telemetry::Sink> = Box::new(crate::telemetry::FileSink::new(
            root.join(".codegraph").join(&telemetry_cfg.dir),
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
            arm: if hooks.mode == "adaptive" {
                "adaptive".to_string()
            } else {
                hooks.mode.clone()
            },
            propensity: Some(1.0),
            experiment: None,
        };
        let decision_body = DecisionBody {
            level: decision.level.as_str().to_string(),
            reasons: decision.reasons.clone(),
            budget: if hooks.budget_bytes > 0 {
                Some(BudgetBody {
                    cap: hooks.budget_bytes as u64,
                    used: decision.est_bytes,
                    truncated: decision.est_bytes > hooks.budget_bytes as u64,
                })
            } else {
                None
            },
            p_success: None,
        };
        let cost = CostBody {
            block_bytes: decision.est_bytes,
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

    // Only emit enrichment when mode == "full". Adaptive/shadow does not change output at P0.
    if hooks.mode != "full" {
        return Ok(None);
    }

    let mut host = ModuleHost::new();
    for (id, raw) in &modules {
        host.apply_settings(id, raw);
    }

    // Native tool path: unchanged behaviour.
    if payload.surface == crate::envelope::Surface::Tool {
        let Some(inv) = ToolInvocation::from_payload(payload) else {
            return Ok(None);
        };
        let Some(matched) = route_tool(&host, &inv) else {
            return Ok(None);
        };
        return host
            .enrich_module(matched, api.as_ref(), &inv, output)
            .await;
    }

    // Shell path: enrich the segment that produced the result.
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
    host.enrich_module(matched, api.as_ref(), &seg_inv, output)
        .await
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
        assert!(cmd.contains("cd src && grep"), "{cmd}");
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
        assert!(cmd.contains("cat a.rs | grep"), "{cmd}");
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
}
