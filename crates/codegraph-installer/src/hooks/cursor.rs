//! Grok Build Agents Window / Cursor hooks — `.cursor/hooks.json`.
//!
//! The file is a `version: 1` object whose `hooks` map is keyed by camelCase
//! event names (`preToolUse`, `postToolUse`, `stop`). Each event holds an array
//! of hook definitions directly (`{ command, timeout, matcher? }`), not Claude's
//! `{ matcher, hooks: [...] }` groups.

use super::agent_command;
use anyhow::Result;
use camino::Utf8Path;
use serde_json::{json, Value};

const HOOK_TIMEOUT_PRE: u64 = 5;
const HOOK_TIMEOUT_POST: u64 = 15;
const HOOK_TIMEOUT_STOP: u64 = 120;

fn is_codegraph(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .map(super::is_codegraph_hook_command)
        .unwrap_or(false)
}

/// Install CodeGraph hook entries for `agent` into `path` (`.cursor/hooks.json`).
pub fn install(path: &Utf8Path, binary: &Utf8Path, agent: &str) -> Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut value = if path.exists() {
        super::jsonutil::read_or_default(path)?
    } else {
        json!({ "version": 1, "hooks": {} })
    };
    let hooks = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path} is not a JSON object"))?
        .entry("hooks")
        .or_insert_with(|| Value::Object(Default::default()));
    let obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path}: hooks is not an object"))?;
    let command = agent_command(binary, agent);
    let mut changed = false;
    for (event, timeout) in [
        ("preToolUse", HOOK_TIMEOUT_PRE),
        ("postToolUse", HOOK_TIMEOUT_POST),
        ("stop", HOOK_TIMEOUT_STOP),
    ] {
        let arr = obj
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("{path}: {event} is not an array"))?;
        // Keep one CodeGraph entry; drop duplicates.
        match arr.iter().position(is_codegraph) {
            Some(i) => {
                if arr[i].get("command").and_then(Value::as_str) != Some(&command) {
                    arr[i]["command"] = json!(command);
                    changed = true;
                }
                let mut dupes: Vec<usize> = arr
                    .iter()
                    .enumerate()
                    .filter(|(j, h)| *j != i && is_codegraph(h))
                    .map(|(j, _)| j)
                    .collect();
                for j in dupes.drain(..).rev() {
                    arr.remove(j);
                }
            }
            None => {
                arr.push(json!({
                    "command": command,
                    "timeout": timeout
                }));
                changed = true;
            }
        }
    }
    if value.get("version").is_none() {
        value["version"] = json!(1);
        changed = true;
    }
    if changed {
        super::jsonutil::write_pretty(path, &value)?;
    }
    Ok(changed)
}

/// Uninstall CodeGraph hook entries for the given events.
pub fn uninstall(path: &Utf8Path, events: &[&str]) -> Result<bool> {
    let mut value = super::jsonutil::read_or_default(path)?;
    let Some(hooks) = value.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    let mut changed = false;
    for event in events {
        if let Some(arr) = hooks.get_mut(*event).and_then(Value::as_array_mut) {
            let before = arr.len();
            arr.retain(|h| !is_codegraph(h));
            if arr.len() != before {
                changed = true;
            }
        }
    }
    if changed {
        super::jsonutil::write_pretty(path, &value)?;
    }
    Ok(changed)
}
