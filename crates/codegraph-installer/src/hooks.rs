//! Hook installation for agent harnesses.
//!
//! `codegraph init` merges hook entries that invoke `codegraph hook` directly
//! into Claude Code's `.claude/settings.local.json`, which Grok Build also
//! reads through its Claude compatibility layer. One config keeps the hook
//! running once per tool call instead of twice. No generated wrapper file is
//! written under `.codegraph/hooks/`. Entries are matched by their CodeGraph
//! hook command so uninstall can remove only CodeGraph's own hooks (including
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

use dirs;

/// Wrapper filename written by older versions of `codegraph init`. Kept so
/// uninstall can still remove references and the file itself.
const LEGACY_WRAPPER: &str = "codegraph-route.sh";
const HOOK_TIMEOUT_PRE: u64 = 5;
const HOOK_TIMEOUT_POST: u64 = 15;
const HOOK_TIMEOUT_STOP: u64 = 120;

/// Install hooks for detected agents (Claude Code; Grok Build reads the same
/// file through its Claude compatibility layer).
pub fn install(root: &Utf8Path, binary: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    install_with_home(root, binary, dirs::home_dir().as_deref(), None)
}

/// Testable variant with an explicit home directory.
///
/// `dialect` is the agent dialect passed to `--agent`; `None` defaults to
/// `"claude"`. Hook entries for a different dialect are replaced in place so
/// `codegraph init --agent grok` keeps grok and rewrites any existing
/// `--agent claude` entry instead of accumulating duplicates.
pub fn install_with_home(
    root: &Utf8Path,
    binary: &Utf8Path,
    _home: Option<&Path>,
    dialect: Option<&str>,
) -> Result<Vec<Utf8PathBuf>> {
    #[cfg(not(target_os = "windows"))]
    {
        let mut written = Vec::new();
        let project_claude = root.join(".claude");
        let has_claude =
            project_claude.is_dir() || _home.map(|h| h.join(".claude").is_dir()).unwrap_or(false);
        if has_claude {
            let settings = root.join(".claude").join("settings.local.json");
            if install_claude(&settings, binary, dialect)? {
                written.push(settings);
            }
        }
        migrate_legacy_grok_hooks(root)?;
        Ok(written)
    }

    #[cfg(target_os = "windows")]
    {
        // Hook files are Unix-only; the Unix branch is the one that reads the
        // dialect.
        let _ = (root, binary, _home, dialect);
        Ok(Vec::new())
    }
}

/// True when Claude's settings already carry CodeGraph hook entries, so
/// `init` can report an existing install instead of "no config detected".
pub fn is_installed(root: &Utf8Path) -> bool {
    let settings = root.join(".claude").join("settings.local.json");
    let Ok(value) = jsonutil::read_or_default(&settings) else {
        return false;
    };
    let Some(hooks) = value.get("hooks").and_then(Value::as_object) else {
        return false;
    };
    ["PreToolUse", "PostToolUse", "Stop"].iter().all(|event| {
        hooks
            .get(*event)
            .and_then(Value::as_array)
            .map(|arr| has_codegraph_hook(arr))
            .unwrap_or(false)
    })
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

fn install_claude(settings: &Utf8Path, binary: &Utf8Path, dialect: Option<&str>) -> Result<bool> {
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
    let agent = dialect.unwrap_or("claude");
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
                        .map(is_codegraph_hook_command)
                        .unwrap_or(false)
                })
            });
            match (is_codegraph, existing_idx) {
                (Some(true), None) => existing_idx = Some(i),
                (Some(true), Some(_)) => other_agent_idxs.push(i),
                _ => {}
            }
        }
        // Remove duplicate/other-agent CodeGraph entries first (highest index first).
        for i in other_agent_idxs.into_iter().rev() {
            arr.remove(i);
        }
        let command = agent_command(binary, agent);
        match existing_idx {
            Some(i) => {
                // Rewrite the existing entry's command to the chosen dialect.
                if let Some(entry) = arr.get_mut(i) {
                    if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                        if let Some(h) = hooks.iter_mut().find(|h| {
                            h.get("command")
                                .and_then(Value::as_str)
                                .map(is_codegraph_hook_command)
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
        jsonutil::write_pretty(settings, &value)?;
    }
    Ok(changed)
}

/// Older versions wrote `.grok/hooks/codegraph.json` as well, so Grok ran
/// every hook twice: once from that file, once from Claude's compatibility
/// layer. Strip CodeGraph's entries and delete the file when nothing else
/// lives in it.
fn migrate_legacy_grok_hooks(root: &Utf8Path) -> Result<()> {
    let grok = root.join(".grok").join("hooks").join("codegraph.json");
    if !grok.exists() {
        return Ok(());
    }
    remove_from(&grok, &["PreToolUse", "PostToolUse"])?;
    if prune_empty_hook_file(&grok)? {
        std::fs::remove_file(grok.as_std_path())?;
    }
    Ok(())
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
    if settings.exists() && remove_from(&settings, &["PreToolUse", "PostToolUse", "Stop"])? {
        changed.push(settings);
    }
    let grok = root.join(".grok").join("hooks").join("codegraph.json");
    if grok.exists() && remove_from(&grok, &["PreToolUse", "PostToolUse", "Stop"])? {
        // Older versions wrote this file for Grok alongside Claude's settings,
        // which ran every hook twice. Drop it once CodeGraph's entries are gone
        // and nothing else lives in it.
        if prune_empty_hook_file(&grok)? {
            std::fs::remove_file(grok.as_std_path())?;
        }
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

/// True when a hook file holds nothing but an empty `hooks` object, so the
/// file only existed for CodeGraph's entries.
fn prune_empty_hook_file(path: &Utf8Path) -> Result<bool> {
    let value = jsonutil::read_or_default(path)?;
    let Some(obj) = value.as_object() else {
        return Ok(false);
    };
    if obj.keys().any(|k| k != "hooks") {
        return Ok(false);
    }
    let Some(hooks) = obj.get("hooks").and_then(Value::as_object) else {
        return Ok(false);
    };
    Ok(hooks
        .values()
        .all(|entries| entries.as_array().map(Vec::is_empty).unwrap_or(false)))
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
        assert!(install_with_home(root, binary, None, None)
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
        install_with_home(root, binary, None, None).unwrap();
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), first);
        // Uninstall removes only our entries.
        uninstall(root).unwrap();
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(after.contains("echo user"));
        assert!(!after.contains("hook --agent claude"));
    }

    #[test]
    fn init_does_not_write_grok_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".grok")).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, None).unwrap();
        assert!(
            !root.join(".grok/hooks/codegraph.json").exists(),
            "hooks live in Claude's settings; Grok reads them through its compat layer"
        );
        let settings = std::fs::read_to_string(root.join(".claude/settings.local.json")).unwrap();
        assert!(settings.contains("hook --agent claude"));
        assert!(!root.join(".codegraph/hooks").exists());
    }

    #[test]
    fn init_removes_legacy_grok_hooks_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent grok","timeout":5}]}]}}"#,
        )
        .unwrap();

        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        let written = install_with_home(root, binary, None, None).unwrap();
        assert!(
            !grok.exists(),
            "init must clear the legacy Grok hook file so hooks run once"
        );
        assert!(written.contains(&root.join(".claude/settings.local.json")));
    }

    #[test]
    fn uninstall_removes_legacy_grok_hooks_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent grok","timeout":5}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent grok","timeout":15}]}]}}"#,
        )
        .unwrap();

        uninstall(root).unwrap();
        assert!(!grok.exists(), "empty CodeGraph-only hook file is removed");
    }

    #[test]
    fn uninstall_keeps_user_entries_in_grok_hooks_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent grok","timeout":5}]},{"hooks":[{"type":"command","command":"echo user","timeout":5}]}]}}"#,
        )
        .unwrap();

        uninstall(root).unwrap();
        let text = std::fs::read_to_string(&grok).unwrap();
        assert!(text.contains("echo user"));
        assert!(!text.contains("hook --agent grok"));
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

    #[test]
    fn init_agent_grok_keeps_grok_dialect() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let settings = root.join(".claude").join("settings.local.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, Some("grok")).unwrap();
        let text = std::fs::read_to_string(&settings).unwrap();
        assert!(text.contains("hook --agent grok"));
        assert!(!text.contains("hook --agent claude"));
    }

    #[test]
    fn init_agent_grok_replaces_existing_claude_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let settings = root.join(".claude").join("settings.local.json");
        std::fs::write(
            &settings,
            r#"{"hooks":{"PreToolUse":[{"matcher":".*","hooks":[{"type":"command","command":"codegraph hook --agent claude","timeout":5}]}]}}"#,
        )
        .unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, Some("grok")).unwrap();
        let text = std::fs::read_to_string(&settings).unwrap();
        assert!(text.contains("hook --agent grok"));
        assert!(!text.contains("hook --agent claude"));
    }

    #[test]
    fn init_default_agent_is_claude() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let settings = root.join(".claude").join("settings.local.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, None).unwrap();
        let text = std::fs::read_to_string(&settings).unwrap();
        assert!(text.contains("hook --agent claude"));
        assert!(!text.contains("hook --agent grok"));
    }
}
