//! Hook installation for agent harnesses.
//!
//! `codegraph init` merges hook entries that invoke `codegraph hook` into each
//! agent's native config. Shared sources (Claude settings, `.grok/hooks`,
//! `.cursor/hooks.json`) run `codegraph hook --agent auto`, and the handler
//! deduplicates repeated deliveries by tool call. No generated wrapper file is
//! written under `.codegraph/hooks/`. Entries are matched by their CodeGraph
//! hook command so uninstall can remove only CodeGraph's own hooks (including
//! legacy entries that pointed at `.codegraph/hooks/codegraph-route.sh`).
//!
//! Per-agent installers live in `hooks/`:
//! - `claude` — `.claude/settings.local.json` (also read by Grok Build TUI)
//! - `grok` — `.grok/hooks/codegraph.json`
//! - `cursor` — `.cursor/hooks.json` (Grok Agents Window shares this shape)
//! - `codex` — `.codex/hooks.json`
//! - `antigravity` — `.agents/hooks.json`
//!
//! Agent hook entries are Unix-only; the helper functions are compiled but
//! unused on Windows. Windows users should rely on the MCP server and skills.

#![allow(dead_code)]

mod antigravity;
mod claude;
mod codex;
mod cursor;
mod grok;

use crate::targets::jsonutil;
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::Value;
use std::path::Path;

/// Shell-quote a value for single-quoted shell strings.
pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// True when `command` references a CodeGraph hook handler (current or legacy).
pub(crate) fn is_codegraph_hook_command(command: &str) -> bool {
    command.contains(" hook --agent ") || command.contains("codegraph-route.sh")
}

/// True when an array of hook matcher groups contains a CodeGraph hook.
pub(crate) fn has_codegraph_hook(entries: &[Value]) -> bool {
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

/// Remove CodeGraph hook entries from `path` for the given events.
pub(crate) fn remove_from(path: &Utf8Path, events: &[&str]) -> Result<bool> {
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

/// True when a hook file holds nothing but an empty `hooks` object.
pub(crate) fn prune_empty_hook_file(path: &Utf8Path) -> Result<bool> {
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

/// Shell command that runs the hook handler directly, preferring the binary
/// that ran `init` and falling back to `codegraph` on PATH.
pub(crate) fn agent_command(binary: &Utf8Path, agent: &str) -> String {
    let binary = shell_single_quote(binary.as_str());
    format!(
        "if [ -x {binary} ]; then exec {binary} hook --agent {agent}; fi; \
         exec codegraph hook --agent {agent}"
    )
}

/// Resolve the hook config file for `agent` at project or global scope.
pub(crate) fn hook_path(
    agent: &str,
    root: &Utf8Path,
    home: Option<&Path>,
    global: bool,
) -> Option<Utf8PathBuf> {
    let home_path = |suffix: &str| -> Option<Utf8PathBuf> {
        let home = home?;
        Some(
            Utf8PathBuf::from_path_buf(home.to_path_buf())
                .ok()?
                .join(suffix),
        )
    };
    Some(match agent {
        "claude" => {
            if global {
                home_path(".claude/settings.json")?
            } else {
                root.join(".claude").join("settings.local.json")
            }
        }
        "grok" => {
            if global {
                home_path(".grok/hooks/codegraph.json")?
            } else {
                root.join(".grok").join("hooks").join("codegraph.json")
            }
        }
        "cursor" => {
            if global {
                home_path(".cursor/hooks.json")?
            } else {
                root.join(".cursor").join("hooks.json")
            }
        }
        "codex" => {
            if global {
                home_path(".codex/hooks.json")?
            } else {
                root.join(".codex").join("hooks.json")
            }
        }
        "antigravity" => {
            if global {
                home_path(".gemini/config/hooks.json")?
            } else {
                root.join(".agents").join("hooks.json")
            }
        }
        _ => return None,
    })
}

/// Install hook entries for the given agents (defaults to `["claude"]`).
///
/// `agents` selects which agent configs to touch; `global` targets the user's
/// home directory instead of the project. Returns the files written.
pub fn install(
    root: &Utf8Path,
    binary: &Utf8Path,
    home: Option<&Path>,
    agents: Option<&[&str]>,
    global: bool,
) -> Result<Vec<Utf8PathBuf>> {
    let agents = agents.unwrap_or(&["claude"]);
    let mut written = Vec::new();
    for agent in agents {
        let Some(path) = hook_path(agent, root, home, global) else {
            continue;
        };
        // Shared sources (Claude settings, .grok/hooks, .cursor/hooks.json) can
        // be read by more than one harness. `auto` lets the handler pick the
        // dialect from the payload, so whichever source fires emits the right
        // shape.
        let dialect = match *agent {
            "claude" | "grok" | "cursor" => "auto",
            other => other,
        };
        let changed = match *agent {
            "claude" => claude::install(&path, binary, dialect)?,
            "grok" => grok::install(&path, binary, dialect)?,
            "cursor" => cursor::install(&path, binary, dialect)?,
            "codex" => codex::install(&path, binary, dialect)?,
            "antigravity" => antigravity::install(&path, binary, dialect)?,
            _ => false,
        };
        if changed {
            written.push(path);
        }
    }
    Ok(written)
}

/// Uninstall CodeGraph hook entries for the given agents.
///
/// When `agents` is `None`, uninstall from all known agent configs so `codegraph
/// uninstall` without `--target` removes every CodeGraph hook entry.
pub fn uninstall(
    root: &Utf8Path,
    binary: &Utf8Path,
    home: Option<&Path>,
    agents: Option<&[&str]>,
    global: bool,
) -> Result<Vec<Utf8PathBuf>> {
    let agents = agents.unwrap_or(&["claude", "grok", "cursor", "codex", "antigravity"]);
    let _ = binary;
    let mut changed = Vec::new();
    for agent in agents {
        let Some(path) = hook_path(agent, root, home, global) else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let removed = match *agent {
            "claude" => claude::uninstall(&path, &["PreToolUse", "PostToolUse", "Stop"])?,
            "grok" => {
                let removed = grok::uninstall(&path, &["PreToolUse", "PostToolUse", "Stop"])?;
                let _ = grok::prune(&path)?;
                removed
            }
            "cursor" => cursor::uninstall(&path, &["preToolUse", "postToolUse", "stop"])?,
            "codex" => codex::uninstall(&path, &["PreToolUse", "PostToolUse", "Stop"])?,
            "antigravity" => antigravity::uninstall(&path, &["PreToolUse", "PostToolUse", "Stop"])?,
            _ => false,
        };
        if removed {
            changed.push(path);
        }
    }
    if !global {
        // Remove the legacy wrapper file (project scope only).
        let wrapper = root
            .join(".codegraph")
            .join("hooks")
            .join("codegraph-route.sh");
        if wrapper.exists() {
            std::fs::remove_file(wrapper.as_std_path())?;
            changed.push(wrapper);
        }
        // Remove the legacy directory only when empty; never touch user files.
        let _ = std::fs::remove_dir(root.join(".codegraph").join("hooks").as_std_path());
    }
    Ok(changed)
}

/// True when Claude's settings already carry CodeGraph hook entries.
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

/// Install hooks for detected agents (Claude Code; Grok Build reads the same
/// file through its Claude compatibility layer).
pub fn install_root(root: &Utf8Path, binary: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    install_with_home(root, binary, dirs::home_dir().as_deref(), None)
}

/// Testable variant with an explicit home directory.
///
/// `agents` selects which agent configs to install into; `None` defaults to
/// `["claude"]`. Hook entries for each chosen dialect are installed in place.
pub fn install_with_home(
    root: &Utf8Path,
    binary: &Utf8Path,
    home: Option<&Path>,
    agents: Option<&[&str]>,
) -> Result<Vec<Utf8PathBuf>> {
    let written = install(root, binary, home, agents, false)?;
    Ok(written)
}

/// Install hooks at user scope (home directory) for the given agents.
pub fn install_global(
    root: &Utf8Path,
    binary: &Utf8Path,
    home: Option<&Path>,
    agents: Option<&[&str]>,
) -> Result<Vec<Utf8PathBuf>> {
    install(root, binary, home, agents, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;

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
        assert!(first.contains("hook --agent auto"));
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
        uninstall(root, binary, None, None, false).unwrap();
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(after.contains("echo user"));
        assert!(!after.contains("hook --agent auto"));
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
        assert!(settings.contains("hook --agent auto"));
        assert!(!root.join(".codegraph/hooks").exists());
    }

    #[test]
    fn init_agent_grok_rewrites_legacy_file_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent auto","timeout":5}]}]}}"#,
        )
        .unwrap();

        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        let written = install_with_home(root, binary, None, Some(&["grok"])).unwrap();
        assert!(
            grok.exists(),
            "native grok config is installed, not deleted"
        );
        assert!(written.contains(&grok));
        let text = std::fs::read_to_string(&grok).unwrap();
        assert!(text.contains("PostToolUse"), "{text}");
        assert!(text.contains("hook --agent auto"), "{text}");
    }

    #[test]
    fn uninstall_removes_legacy_grok_hooks_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent auto","timeout":5}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent auto","timeout":15}]}]}}"#,
        )
        .unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");

        uninstall(root, binary, None, None, false).unwrap();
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
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"codegraph hook --agent auto","timeout":5}]},{"hooks":[{"type":"command","command":"echo user","timeout":5}]}]}}"#,
        )
        .unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");

        uninstall(root, binary, None, None, false).unwrap();
        let text = std::fs::read_to_string(&grok).unwrap();
        assert!(text.contains("echo user"));
        assert!(!text.contains("hook --agent codex"));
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
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        let wrapper = root
            .join(".codegraph")
            .join("hooks")
            .join("codegraph-route.sh");
        std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        std::fs::write(&wrapper, "#!/bin/sh\n").unwrap();

        uninstall(root, binary, None, None, false).unwrap();
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(!after.contains("codegraph-route.sh"));
        assert!(!wrapper.exists());
        assert!(!root.join(".codegraph/hooks").exists());
    }

    #[test]
    fn init_agent_grok_keeps_grok_dialect() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::create_dir_all(grok.parent().unwrap()).unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, Some(&["grok"])).unwrap();
        let text = std::fs::read_to_string(&grok).unwrap();
        assert!(text.contains("hook --agent auto"));
        assert!(!text.contains("hook --agent codex"));
    }

    #[test]
    fn init_agent_grok_replaces_existing_claude_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".grok").join("hooks")).unwrap();
        let grok = root.join(".grok").join("hooks").join("codegraph.json");
        std::fs::write(
            &grok,
            r#"{"hooks":{"PreToolUse":[{"matcher":".*","hooks":[{"type":"command","command":"codegraph hook --agent auto","timeout":5}]}]}}"#,
        )
        .unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install_with_home(root, binary, None, Some(&["grok"])).unwrap();
        let text = std::fs::read_to_string(&grok).unwrap();
        assert!(text.contains("hook --agent auto"));
        assert!(!text.contains("hook --agent codex"));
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
        assert!(text.contains("hook --agent auto"));
        assert!(!text.contains("hook --agent codex"));
    }

    #[test]
    fn grok_native_file_is_installed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let path = root.join(".grok/hooks/codegraph.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install(root, binary, None, Some(&["grok"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hook --agent auto"));
        assert!(text.contains("PreToolUse") && text.contains("PostToolUse"));
        // Idempotent.
        assert!(install(root, binary, None, Some(&["grok"]), false)
            .unwrap()
            .is_empty());
        uninstall(root, binary, None, Some(&["grok"]), false).unwrap();
        assert!(!path.exists(), "codegraph-only grok file is removed");
    }

    #[test]
    fn cursor_native_file_has_version_and_camel_case_events() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let path = root.join(".cursor/hooks.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install(root, binary, None, Some(&["cursor"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("preToolUse"));
        assert!(text.contains("postToolUse"));
        assert!(text.contains("\"stop\""));
        assert!(text.contains("hook --agent auto"));
        uninstall(root, binary, None, Some(&["cursor"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hook --agent codex"));
    }

    #[test]
    fn codex_native_file_is_installed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let path = root.join(".codex/hooks.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install(root, binary, None, Some(&["codex"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hook --agent codex"));
        assert!(text.contains("PreToolUse") && text.contains("PostToolUse"));
        uninstall(root, binary, None, Some(&["codex"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hook --agent codex"));
    }

    #[test]
    fn antigravity_named_entry_is_installed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let path = root.join(".agents/hooks.json");
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        install(root, binary, None, Some(&["antigravity"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"codegraph\""));
        assert!(text.contains("\"enabled\": true"));
        assert!(text.contains("run_command|read_file"));
        assert!(text.contains("hook --agent antigravity"));
        uninstall(root, binary, None, Some(&["antigravity"]), false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hook --agent antigravity"));
    }

    #[test]
    fn global_scope_targets_home_configs() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let home = tempfile::tempdir().unwrap();
        let binary = Utf8Path::new("/usr/local/bin/codegraph");
        let written = install(
            root,
            binary,
            Some(home.path()),
            Some(&["claude", "antigravity"]),
            true,
        )
        .unwrap();
        assert!(written
            .iter()
            .any(|p| p.as_str().ends_with(".claude/settings.json")));
        assert!(written
            .iter()
            .any(|p| p.as_str().ends_with(".gemini/config/hooks.json")));
        assert!(!root.join(".claude").exists());
    }
}
