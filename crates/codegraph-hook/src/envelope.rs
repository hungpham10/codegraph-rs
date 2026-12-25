//! Hook envelope normalization.
//!
//! Grok and Claude Code emit hook events under slightly different key spellings
//! (`hookEventName` / `hook_event_name`, `toolName` / `tool_name`, …). This
//! module reads one hook payload from stdin and normalizes it into
//! [`HookPayload`] so the rest of the crate is surface-agnostic. All I/O is
//! bounded and fail-open: malformed input yields [`HookPayload::empty()`], never
//! a panic.

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;

/// Maximum bytes read from stdin — hooks are small JSON envelopes, so 8 MiB is
/// more than enough and bounds a potentially hostile input.
const STDIN_MAX: usize = 8 * 1024 * 1024;

/// Surface that delivered the hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Surface {
    /// A shell/Bash tool invocation (run_terminal_command / Bash / sh -c …).
    #[default]
    Shell,
    /// A native/MCP tool invocation (Grep / grep / …).
    Tool,
}

/// One normalized hook event.
#[derive(Debug, Clone)]
pub struct HookPayload {
    /// `PreToolUse` or `PostToolUse`.
    pub event: String,
    /// `Shell` or `Tool`.
    pub surface: Surface,
    /// Resolved tool name, e.g. `run_terminal_command`, `Bash`, `Grep`, `grep`.
    pub tool_name: String,
    /// Tool input, normalized to string keys.
    pub tool_input: Value,
    /// Tool result (PostToolUse only).
    pub tool_result: Option<Value>,
    /// Absolute cwd of the hook run.
    pub cwd: Option<Utf8PathBuf>,
    /// Resolved workspace root.
    pub workspace_root: Option<Utf8PathBuf>,
    /// The raw command string for shell invocations, if present.
    pub command: Option<String>,
    /// `Stop` / `SubagentStop` only: true when the agent is already continuing
    /// due to a previous stop-hook block this turn.
    pub stop_hook_active: bool,
    /// `Stop` only: the classified end reason (Grok `reason`, Claude `reason`).
    /// Grok also sends an observe-only session-end fire with `reason == "end_turn"`.
    pub stop_reason: Option<String>,
    /// `Stop` only: Grok `sessionId` / Claude `session_id`.
    pub session_id: Option<String>,
    /// `Stop` only: text of the agent's final response this turn.
    pub last_assistant_message: Option<String>,
}

impl HookPayload {
    /// Empty payload for malformed input — everything downstream skips routing.
    pub fn empty() -> Self {
        Self {
            event: String::new(),
            surface: Surface::Shell,
            tool_name: String::new(),
            tool_input: Value::Null,
            tool_result: None,
            cwd: None,
            workspace_root: None,
            command: None,
            stop_hook_active: false,
            stop_reason: None,
            session_id: None,
            last_assistant_message: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.event.is_empty() && self.tool_name.is_empty()
    }

    /// Read exactly one JSON hook envelope from stdin, bounded by [`STDIN_MAX`].
    pub fn read_stdin() -> anyhow::Result<Self> {
        let mut buf = Vec::new();
        let stdin = std::io::stdin();
        let handle = stdin.lock();
        handle
            .take(STDIN_MAX as u64)
            .read_to_end(&mut buf)
            .map_err(|e| anyhow::anyhow!("reading hook stdin: {e}"))?;
        let raw: Value =
            serde_json::from_slice(&buf).map_err(|e| anyhow::anyhow!("parsing hook JSON: {e}"))?;
        Ok(Self::from_value(raw))
    }

    /// Build from a parsed JSON value, tolerating either camelCase (Grok) or
    /// snake_case (Claude Code) key spellings.
    pub fn from_value(raw: Value) -> Self {
        let obj = match raw.as_object() {
            Some(o) => o,
            None => return Self::empty(),
        };

        let event = obj
            .get("hook_event_name")
            .or_else(|| obj.get("hookEventName"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let tool_name = obj
            .get("tool_name")
            .or_else(|| obj.get("toolName"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let surface = if tool_name == "run_terminal_command"
            || tool_name == "Bash"
            || tool_name.starts_with("bash")
            || tool_name.starts_with("sh")
            || tool_name.starts_with("zsh")
        {
            Surface::Shell
        } else {
            Surface::Tool
        };

        let tool_input = obj
            .get("tool_input")
            .or_else(|| obj.get("toolInput"))
            .cloned()
            .unwrap_or(Value::Null);

        let tool_result = obj
            .get("tool_result")
            .or_else(|| obj.get("toolResult"))
            .or_else(|| obj.get("tool_response"))
            .or_else(|| obj.get("toolResponse"))
            .cloned();

        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(Utf8PathBuf::from);

        let workspace_root = obj
            .get("workspace_root")
            .or_else(|| obj.get("workspaceRoot"))
            .and_then(Value::as_str)
            .map(Utf8PathBuf::from);

        let command = tool_input
            .get("command")
            .and_then(Value::as_str)
            .map(|s| s.to_string());

        let stop_hook_active = obj
            .get("stop_hook_active")
            .or_else(|| obj.get("stopHookActive"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let stop_reason = obj
            .get("stop_reason")
            .or_else(|| obj.get("reason"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let session_id = obj
            .get("session_id")
            .or_else(|| obj.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let last_assistant_message = obj
            .get("last_assistant_message")
            .or_else(|| obj.get("lastAssistantMessage"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Self {
            event,
            surface,
            tool_name,
            tool_input,
            tool_result,
            cwd,
            workspace_root,
            command,
            stop_hook_active,
            stop_reason,
            session_id,
            last_assistant_message,
        }
    }

    /// The resolved workspace root, falling back to cwd, then `None`.
    pub fn root(&self) -> Option<&Utf8Path> {
        self.workspace_root.as_deref().or(self.cwd.as_deref())
    }
}

impl Default for HookPayload {
    fn default() -> Self {
        Self::empty()
    }
}

impl<'de> Deserialize<'de> for HookPayload {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(d)?;
        Ok(Self::from_value(raw))
    }
}

impl Serialize for HookPayload {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde_json::to_value(self)
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
}

impl From<HookPayload> for Value {
    fn from(p: HookPayload) -> Self {
        let mut m = serde_json::Map::new();
        m.insert("event".into(), Value::String(p.event));
        m.insert(
            "surface".into(),
            Value::String(match p.surface {
                Surface::Shell => "shell".to_string(),
                Surface::Tool => "tool".to_string(),
            }),
        );
        m.insert("tool_name".into(), Value::String(p.tool_name));
        m.insert("tool_input".into(), p.tool_input);
        if let Some(r) = p.tool_result {
            m.insert("tool_result".into(), r);
        }
        if let Some(c) = p.cwd.as_deref() {
            m.insert("cwd".into(), Value::String(c.to_string()));
        }
        if let Some(r) = p.workspace_root.as_deref() {
            m.insert("workspace_root".into(), Value::String(r.to_string()));
        }
        if let Some(c) = p.command.as_deref() {
            m.insert("command".into(), Value::String(c.to_string()));
        }
        Value::Object(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_payload() {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_terminal_command",
            "tool_input": { "command": "grep -rn foo src/", "timeout": 5 },
            "cwd": "/repo",
            "workspace_root": "/repo",
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.event, "PreToolUse");
        assert_eq!(p.surface, Surface::Shell);
        assert_eq!(p.tool_name, "run_terminal_command");
        assert_eq!(p.command.as_deref(), Some("grep -rn foo src/"));
        assert_eq!(p.root().map(|r| r.as_str()), Some("/repo"));
    }

    #[test]
    fn reads_grok_payload() {
        let raw = serde_json::json!({
            "hookEventName": "PostToolUse",
            "toolName": "Grep",
            "toolInput": { "pattern": "foo", "path": "src" },
            "toolResult": { "type": "Grep", "content": "src/a.rs:1:foo" },
            "toolUseId": "tu_1",
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.event, "PostToolUse");
        assert_eq!(p.surface, Surface::Tool);
        assert_eq!(p.tool_name, "Grep");
        assert!(p.tool_result.is_some());
    }

    #[test]
    fn malformed_input_is_empty() {
        let p = HookPayload::from_value(serde_json::json!({"not": "a hook"}));
        assert!(p.is_empty());
    }
}
