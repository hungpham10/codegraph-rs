//! Antigravity App / CLI / IDE hooks — `.agents/hooks.json`.
//!
//! A `hooks.json` maps named hook definitions to lifecycle events.
//! `PreToolUse` and `PostToolUse` wrap handlers in `{ "matcher", "hooks" }`
//! groups; `Stop` lists handler objects directly under the event key.

use super::{agent_command, has_codegraph_hook};
use anyhow::Result;
use camino::Utf8Path;
use serde_json::{json, Value};

const HOOK_TIMEOUT_PRE: u64 = 5;
const HOOK_TIMEOUT_POST: u64 = 15;
const HOOK_TIMEOUT_STOP: u64 = 120;

/// Install CodeGraph hook entries for `agent` into `path` (`.agents/hooks.json`).
pub fn install(path: &Utf8Path, binary: &Utf8Path, agent: &str) -> Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut value = if path.exists() {
        super::jsonutil::read_or_default(path)?
    } else {
        Value::Object(Default::default())
    };
    let defs = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path} is not a JSON object"))?
        .entry("codegraph")
        .or_insert_with(|| json!({ "enabled": true }));
    let obj = defs
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path}: codegraph entry is not an object"))?;
    let command = agent_command(binary, agent);
    let mut changed = false;
    // PreToolUse / PostToolUse use matcher groups.
    for (event, timeout) in [
        ("PreToolUse", HOOK_TIMEOUT_PRE),
        ("PostToolUse", HOOK_TIMEOUT_POST),
    ] {
        let arr = obj
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("{path}: codegraph.{event} is not an array"))?;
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
                        "matcher": "run_command|read_file",
                        "hooks": [{ "type": "command", "command": command, "timeout": timeout }]
                    }));
                    changed = true;
                }
            }
        }
    }
    // Stop lists handlers directly under the event key.
    let stop_arr = obj
        .entry("Stop")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("{path}: codegraph.Stop is not an array"))?;
    if !stop_arr.iter().any(|h| {
        h.get("command")
            .and_then(Value::as_str)
            .map(super::is_codegraph_hook_command)
            .unwrap_or(false)
    }) {
        stop_arr.push(json!({
            "type": "command",
            "command": command,
            "timeout": HOOK_TIMEOUT_STOP
        }));
        changed = true;
    } else {
        // Rewrite any existing CodeGraph Stop command to the chosen dialect.
        for h in stop_arr.iter_mut() {
            if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                if super::is_codegraph_hook_command(cmd) && cmd != command {
                    h["command"] = json!(command);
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
pub fn uninstall(path: &Utf8Path, _events: &[&str]) -> Result<bool> {
    // Antigravity groups everything under the "codegraph" named definition.
    let mut value = super::jsonutil::read_or_default(path)?;
    let Some(obj) = value.as_object_mut() else {
        return Ok(false);
    };
    let changed = obj.remove("codegraph").is_some();
    if changed {
        super::jsonutil::write_pretty(path, &value)?;
    }
    Ok(changed)
}
