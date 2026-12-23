//! Hook decision logic.
//!
//! `decide_pretooluse` normalizes output flags so the real command emits
//! `file:line:content`. `decide_posttooluse` parses the real result and asks
//! the module to enrich it. Both are fail-open: on any error they return
//! `None` (pass through).

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;
use std::sync::Arc;

use crate::config::load;
use crate::modules::{MatchedModule, ModuleHost, Normalized, ToolInvocation, ToolModule};

use crate::envelope::HookPayload;

/// Action decided by the hook.
#[derive(Debug, Clone, Default)]
pub enum Action {
    /// Emit nothing; run the original invocation unchanged.
    #[default]
    PassThrough,
    /// Emit a normalized command / tool input (updatedInput).
    Normalize(Normalized),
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

    let inv = match ToolInvocation::from_payload(payload) {
        Some(i) => i,
        None => return Ok(Action::PassThrough),
    };

    let Some(matched) = host.route(&inv) else {
        return Ok(Action::PassThrough);
    };

    let normalized = match matched {
        MatchedModule::Grep => host.grep.normalize(&inv)?,
        MatchedModule::Rg => host.rg.normalize(&inv)?,
        MatchedModule::Find => host.find.normalize(&inv)?,
        MatchedModule::Sed => host.sed.normalize(&inv)?,
    };
    if normalized.is_none() {
        return Ok(Action::PassThrough);
    }
    Ok(Action::Normalize(normalized.unwrap_or_default()))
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

    let inv = match ToolInvocation::from_payload(payload) {
        Some(i) => i,
        None => return Ok(None),
    };

    let Some(matched) = host.route(&inv) else {
        return Ok(None);
    };

    let enrichment = match matched {
        MatchedModule::Grep => host.grep.enrich(&api, &inv, output).await?,
        MatchedModule::Rg => host.rg.enrich(&api, &inv, output).await?,
        MatchedModule::Find => host.find.enrich(&api, &inv, output).await?,
        MatchedModule::Sed => host.sed.enrich(&api, &inv, output).await?,
    };
    Ok(enrichment)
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
        assert!(n.command.is_some());
        let cmd = n.command.unwrap();
        assert!(cmd.contains("-n"));
        assert!(cmd.contains("-H"));
        assert!(cmd.contains("--color=never"));
    }
}
