//! Grok Build TUI hooks — `.grok/hooks/codegraph.json`.
//!
//! Grok Build discovers `*.json` files under `<project>/.grok/hooks/` and runs
//! them for trusted projects. Writing here natively (rather than relying only
//! on Claude's compatibility layer) avoids double-running hooks.

use super::{agent_command, has_codegraph_hook, prune_empty_hook_file, remove_from};
use anyhow::Result;
use camino::Utf8Path;
use serde_json::{json, Value};

const HOOK_TIMEOUT_PRE: u64 = 5;
const HOOK_TIMEOUT_POST: u64 = 15;
const HOOK_TIMEOUT_STOP: u64 = 120;

/// Install CodeGraph hook entries for `agent` into `path` (`codegraph.json`).
pub fn install(path: &Utf8Path, binary: &Utf8Path, agent: &str) -> Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut value = if path.exists() {
        super::jsonutil::read_or_default(path)?
    } else {
        Value::Object(Default::default())
    };
    let hooks = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path} is not a JSON object"))?
        .entry("hooks")
        .or_insert_with(|| json!({}));
    let obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path}: hooks is not an object"))?;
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
            .ok_or_else(|| anyhow::anyhow!("{path}: {event} is not an array"))?;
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
        super::jsonutil::write_pretty(path, &value)?;
    }
    Ok(changed)
}

/// Uninstall CodeGraph hook entries for the given events.
pub fn uninstall(path: &Utf8Path, events: &[&str]) -> Result<bool> {
    remove_from(path, events)
}

/// Remove the legacy CodeGraph-only hook file when nothing else lives in it.
pub fn prune(path: &Utf8Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    if prune_empty_hook_file(path)? {
        std::fs::remove_file(path.as_std_path())?;
        Ok(true)
    } else {
        Ok(false)
    }
}
