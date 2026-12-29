//! Claude Code / Grok Build TUI hooks — `.claude/settings.local.json`.
//!
//! Grok Build reads `.claude/settings.local.json` through its Claude
//! compatibility layer, so a single config keeps the hook running once per
//! tool call instead of twice (once from `.grok/hooks/codegraph.json`, once
//! from Claude's settings).

use super::{agent_command, has_codegraph_hook, remove_from};
use anyhow::Result;
use camino::Utf8Path;
use serde_json::{json, Value};

pub const HOOK_TIMEOUT_PRE: u64 = 5;
pub const HOOK_TIMEOUT_POST: u64 = 15;
pub const HOOK_TIMEOUT_STOP: u64 = 120;

/// Install CodeGraph hook entries for `agent` into `settings`, invoking `binary`.
pub fn install(settings: &Utf8Path, binary: &Utf8Path, agent: &str) -> Result<bool> {
    if let Some(parent) = settings.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut value = if settings.exists() {
        super::jsonutil::read_or_default(settings)?
    } else {
        Value::Object(Default::default())
    };
    let hooks = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{settings} is not a JSON object"))?
        .entry("hooks")
        .or_insert_with(|| json!({}));
    let obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{settings}: hooks is not an object"))?;
    let command = agent_command(binary, agent);
    let mut changed = false;
    for (event, timeout) in [
        ("PreToolUse", HOOK_TIMEOUT_PRE),
        ("PostToolUse", HOOK_TIMEOUT_POST),
        ("Stop", HOOK_TIMEOUT_STOP),
    ] {
        let arr = obj
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("{settings}: {event} is not an array"))?;
        let mut existing_idx: Option<usize> = None;
        let mut other_agent_idxs: Vec<usize> = Vec::new();
        for (i, entry) in arr.iter().enumerate() {
            let hooks = entry.get("hooks").and_then(Value::as_array);
            let is_codegraph = hooks.map(|hs| {
                hs.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .map(super::is_codegraph_hook_command)
                        .unwrap_or(false)
                })
            });
            match (is_codegraph, existing_idx) {
                (Some(true), None) => existing_idx = Some(i),
                (Some(true), Some(_)) => other_agent_idxs.push(i),
                _ => {}
            }
        }
        for i in other_agent_idxs.into_iter().rev() {
            arr.remove(i);
        }
        match existing_idx {
            Some(i) => {
                if let Some(entry) = arr.get_mut(i) {
                    if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                        if let Some(h) = hooks.iter_mut().find(|h| {
                            h.get("command")
                                .and_then(Value::as_str)
                                .map(super::is_codegraph_hook_command)
                                .unwrap_or(false)
                        }) {
                            if h.get("command").and_then(Value::as_str) != Some(&command) {
                                h["command"] = json!(command);
                                changed = true;
                            }
                        } else {
                            hooks.push(json!({
                                "type": "command",
                                "command": command,
                                "timeout": timeout
                            }));
                            changed = true;
                        }
                    }
                }
            }
            None => {
                if !has_codegraph_hook(arr) {
                    arr.push(json!({
                        "matcher": ".*",
                        "hooks": [{ "type": "command", "command": command, "timeout": timeout }]
                    }));
                    changed = true;
                }
            }
        }
    }
    if changed {
        super::jsonutil::write_pretty(settings, &value)?;
    }
    Ok(changed)
}

/// Uninstall CodeGraph hook entries for the given events.
pub fn uninstall(settings: &Utf8Path, events: &[&str]) -> Result<bool> {
    remove_from(settings, events)
}
