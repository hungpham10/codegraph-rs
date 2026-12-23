//! Hook installation for agent harnesses.
//!
//! `codegraph init` merges hook entries that invoke `codegraph hook` directly
//! into the agent configs that exist. No generated wrapper file is written
//! under `.codegraph/hooks/`. Entries are matched by their CodeGraph hook
//! command so uninstall can remove only CodeGraph's own hooks (including
//! legacy entries that pointed at `.codegraph/hooks/codegraph-route.sh`).
//!
//! Agent hook entries are Unix-only; the helper functions are compiled but
//! unused on Windows. Windows users should rely on the MCP server and skills.

#![allow(dead_code)]

use crate::targets::jsonutil;
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::{json, Value};
use std::path::Path;

/// Wrapper filename written by older versions of `codegraph init`. Kept so
/// uninstall can still remove references and the file itself.
const LEGACY_WRAPPER: &str = "codegraph-route.sh";
const HOOK_TIMEOUT_PRE: u64 = 5;
const HOOK_TIMEOUT_POST: u64 = 15;

/// Install hooks for detected agents (Claude Code, Grok Build).
pub fn install(root: &Utf8Path, binary: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    install_with_home(root, binary, dirs::home_dir().as_deref())
}

/// Testable variant with an explicit home directory.
pub fn install_with_home(
    root: &Utf8Path,
    binary: &Utf8Path,
    _home: Option<&Path>,
) -> Result<Vec<Utf8PathBuf>> {
    #[cfg(not(target_os = "windows"))]
    {
        let mut written = Vec::new();
        let project_claude = root.join(".claude");
        let has_claude =
            project_claude.is_dir() || _home.map(|h| h.join(".claude").is_dir()).unwrap_or(false);
        if has_claude {
            let settings = root.join(".claude").join("settings.local.json");
            if install_claude(&settings, binary)? {
                written.push(settings);
            }
        }

        let project_grok = root.join(".grok");
        let has_grok =
            project_grok.is_dir() || _home.map(|h| h.join(".grok").is_dir()).unwrap_or(false);
        if has_grok {
            let hooks = root.join(".grok").join("hooks").join("codegraph.json");
            if install_grok(&hooks, binary)? {
                written.push(hooks);
            }
        }
        Ok(written)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = (root, binary, _home);
        Ok(Vec::new())
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Shell command that runs the hook handler directly, preferring the binary
/// that ran `init` and falling back to `codegraph` on PATH.
fn agent_command(binary: &Utf8Path, agent: &str) -> String {
    let binary = shell_single_quote(binary.as_str());
    format!(
        "if [ -x {binary} ]; then exec {binary} hook --agent {agent}; fi; \
         exec codegraph hook --agent {agent}"
    )
}

fn claude_command(binary: &Utf8Path) -> String {
    agent_command(binary, "claude")
}

fn grok_command(binary: &Utf8Path) -> String {
    agent_command(binary, "grok")
}

fn install_claude(settings: &Utf8Path, binary: &Utf8Path) -> Result<bool> {
    let mut value = if settings.exists() {
        jsonutil::read_or_default(settings)?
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
    let mut changed = false;
    for (event, timeout) in [
        ("PreToolUse", HOOK_TIMEOUT_PRE),
        ("PostToolUse", HOOK_TIMEOUT_POST),
    ] {
        let arr = obj
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("{settings}: {event} is not an array"))?;
        if !has_codegraph_hook(arr) {
            arr.push(json!({
                "matcher": ".*",
                "hooks": [{ "type": "command", "command": claude_command(binary), "timeout": timeout }]
            }));
            changed = true;
        }
    }
    if changed {
        jsonutil::write_pretty(settings, &value)?;
    }
    Ok(changed)
}

fn install_grok(hooks_path: &Utf8Path, binary: &Utf8Path) -> Result<bool> {
    if let Some(parent) = hooks_path.parent() {
        std::fs::create_dir_all(parent.as_std_path())?;
    }
    let mut value = if hooks_path.exists() {
        jsonutil::read_or_default(hooks_path)?
    } else {
        json!({ "hooks": {} })
    };
    let obj = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{hooks_path} is not a JSON object"))?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{hooks_path}: hooks is not an object"))?;
    let mut changed = false;
    for (event, timeout) in [
        ("PreToolUse", HOOK_TIMEOUT_PRE),
        ("PostToolUse", HOOK_TIMEOUT_POST),
    ] {
        let arr = obj
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("{hooks_path}: {event} is not an array"))?;
        if !has_codegraph_hook(arr) {
            arr.push(json!({
                "hooks": [{ "type": "command", "command": grok_command(binary), "timeout": timeout }]
            }));
            changed = true;
        }
    }
    if changed || !hooks_path.exists() {
        jsonutil::write_pretty(hooks_path, &value)?;
    }
    Ok(changed || !hooks_path.exists())
}

fn is_codegraph_hook_command(command: &str) -> bool {
    command.contains(LEGACY_WRAPPER) || command.contains(" hook --agent ")
}

fn has_codegraph_hook(entries: &[Value]) -> bool {
    entries.iter().any(|entry| {
        entry
            .get("hooks")
            .and_then(Value::as_array)
            .map(|hooks| {
                hooks.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .map(is_codegraph_hook_command)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    })
}

/// Remove CodeGraph hook entries, returning the files changed.
pub fn uninstall(root: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    let mut changed = Vec::new();
    let settings = root.join(".claude").join("settings.local.json");
    if settings.exists() && remove_from(&settings, &["PreToolUse", "PostToolUse"])? {
        changed.push(settings);
    }
    let grok = root.join(".grok").join("hooks").join("codegraph.json");
    if grok.exists() && remove_from(&grok, &["PreToolUse", "PostToolUse"])? {
        changed.push(grok);
    }
    let hooks_dir = root.join(".codegraph").join("hooks");
    let wrapper = hooks_dir.join(LEGACY_WRAPPER);
    if wrapper.exists() {
        std::fs::remove_file(wrapper.as_std_path())?;
        changed.push(wrapper);
    }
    // Remove the legacy directory only when empty; never touch user files.
    let _ = std::fs::remove_dir(hooks_dir.as_std_path());
    Ok(changed)
}

fn remove_from(path: &Utf8Path, events: &[&str]) -> Result<bool> {
    let mut value = jsonutil::read_or_default(path)?;
    let Some(hooks) = value.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    let mut changed = false;
    for event in events {
        if let Some(arr) = hooks.get_mut(*event).and_then(Value::as_array_mut) {
            let before = arr.len();
            arr.retain(|entry| !has_codegraph_hook(std::slice::from_ref(entry)));
            if arr.len() != before {
                changed = true;
            }
        }
    }
    if changed {
        jsonutil::write_pretty(path, &value)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks_are_idempotent_and_preserve_user_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let settings = root.join(".claude").join("settings.local.json");
        std::fs::write(
            &settings,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo user"}]}]}}"#,
        )
        .unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        assert!(install_with_home(root, binary, None)
            .unwrap()
            .contains(&settings));
        let first = std::fs::read_to_string(&settings).unwrap();
        assert!(first.contains("echo user"));
        assert!(first.contains("hook --agent claude"));
        assert!(
            !root.join(".codegraph/hooks/codegraph-route.sh").exists(),
            "init must not generate .codegraph/hooks/codegraph-route.sh"
        );
        assert!(
            !root.join(".codegraph/hooks").exists(),
            "init must not create .codegraph/hooks/"
        );
        // Second run is byte-identical.
        install_with_home(root, binary, None).unwrap();
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), first);
        // Uninstall removes only our entries.
        uninstall(root).unwrap();
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(after.contains("echo user"));
        assert!(!after.contains("hook --agent claude"));
    }

    #[test]
    fn grok_hooks_file_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".grok")).unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None).unwrap();
        let path = root.join(".grok").join("hooks").join("codegraph.json");
        assert!(path.exists());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hook --agent grok"));
        assert!(!root.join(".codegraph/hooks").exists());
    }

    #[test]
    fn uninstall_removes_legacy_wrapper_entries_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let settings = root.join(".claude").join("settings.local.json");
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::write(
            &settings,
            r#"{"hooks":{"PostToolUse":[{"matcher":".*","hooks":[{"type":"command","command":"[ -x \"$CLAUDE_PROJECT_DIR/.codegraph/hooks/codegraph-route.sh\" ] && exec \"$CLAUDE_PROJECT_DIR/.codegraph/hooks/codegraph-route.sh\" claude || true"}]}]}}"#,
        )
        .unwrap();
        let wrapper = root.join(".codegraph").join("hooks").join(LEGACY_WRAPPER);
        std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        std::fs::write(&wrapper, "#!/bin/sh\n").unwrap();

        uninstall(root).unwrap();
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(!after.contains(LEGACY_WRAPPER));
        assert!(!wrapper.exists());
        assert!(!root.join(".codegraph/hooks").exists());
    }
}
