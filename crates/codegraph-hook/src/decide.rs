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

use crate::config::load;
use crate::envelope::HookPayload;
use crate::modules::{MatchedModule, ModuleHost, Normalized, ToolInvocation, ToolModule};
use crate::shell::{analyze_command, is_pipe_filter, reassemble_command};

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

/// Normalize a native tool invocation.
fn normalize_native(
    host: &ModuleHost,
    matched: MatchedModule,
    inv: &ToolInvocation,
) -> anyhow::Result<Option<Normalized>> {
    match matched {
        MatchedModule::Grep => host.grep.normalize(inv),
        MatchedModule::Rg => host.rg.normalize(inv),
        MatchedModule::Find => host.find.normalize(inv),
        MatchedModule::Sed => host.sed.normalize(inv),
    }
}

/// Enrich a native tool invocation.
async fn enrich_native(
    api: &GraphApi,
    host: &ModuleHost,
    matched: MatchedModule,
    inv: &ToolInvocation,
    output: &str,
) -> anyhow::Result<Option<crate::enrich::Enrichment>> {
    match matched {
        MatchedModule::Grep => host.grep.enrich(api, inv, output).await,
        MatchedModule::Rg => host.rg.enrich(api, inv, output).await,
        MatchedModule::Find => host.find.enrich(api, inv, output).await,
        MatchedModule::Sed => host.sed.enrich(api, inv, output).await,
    }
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

/// Module id for a shell segment program.
fn segment_module(program: Option<&str>) -> Option<MatchedModule> {
    match program {
        Some("grep" | "egrep" | "fgrep") => Some(MatchedModule::Grep),
        Some("rg") => Some(MatchedModule::Rg),
        Some("find") => Some(MatchedModule::Find),
        Some("sed") => Some(MatchedModule::Sed),
        _ => None,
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
        let normalized = normalize_native(&host, matched, &inv)?;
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
        let Some(matched) = segment_module(seg.program.as_deref()) else {
            continue;
        };
        if host.is_disabled(matched) {
            continue;
        }
        let seg_inv = segment_invocation(payload, seg, analysis.segment_cwd[i].as_ref());
        let normalized = match matched {
            MatchedModule::Grep => host.grep.normalize(&seg_inv)?,
            MatchedModule::Rg => host.rg.normalize(&seg_inv)?,
            MatchedModule::Find => host.find.normalize(&seg_inv)?,
            MatchedModule::Sed => host.sed.normalize(&seg_inv)?,
        };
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
        return enrich_native(api.as_ref(), &host, matched, &inv, output).await;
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
    let Some(matched) = segment_module(seg.program.as_deref()) else {
        return Ok(None);
    };
    if host.is_disabled(matched) {
        return Ok(None);
    }

    let seg_inv = segment_invocation(payload, seg, analysis.segment_cwd[target].as_ref());
    match matched {
        MatchedModule::Grep => host.grep.enrich(api.as_ref(), &seg_inv, output).await,
        MatchedModule::Rg => host.rg.enrich(api.as_ref(), &seg_inv, output).await,
        MatchedModule::Find => host.find.enrich(api.as_ref(), &seg_inv, output).await,
        MatchedModule::Sed => host.sed.enrich(api.as_ref(), &seg_inv, output).await,
    }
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
