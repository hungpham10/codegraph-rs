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
    /// `toolUseId` / `tool_use_id` / `toolCallId` when the harness provides it —
    /// used to correlate a decision event with its tool call and later events.
    pub tool_call_id: Option<String>,
    /// `promptId` / `prompt_id` when the harness provides it — identifies the
    /// user turn / prompt that triggered this tool call.
    pub prompt_id: Option<String>,
    /// `turnId` / `turn_id` when the harness provides it — sequence of this turn
    /// inside the session.
    pub turn_id: Option<String>,
    /// `loop_count` (Cursor stop / follow-up) when provided.
    pub loop_count: Option<u64>,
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
            tool_call_id: None,
            prompt_id: None,
            turn_id: None,
            loop_count: None,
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
    /// snake_case (Claude Code) key spellings. Also normalizes Antigravity
    /// (`toolCall`/`result`/`workspacePaths`), Cursor (`tool_input`/`tool_output`),
    /// and Codex (`tool_response`) envelopes into the shared shape.
    pub fn from_value(raw: Value) -> Self {
        let obj = match raw.as_object() {
            Some(o) => o,
            None => return Self::empty(),
        };

        // Antigravity sends `toolCall.name` / `toolCall.args` and a string
        // `result`; Cursor uses `tool_input`/`tool_output`; Codex uses
        // `tool_response`. Normalize onto the shared keys first.
        let normalized = if obj.get("tool_name").is_none()
            && obj.get("toolName").is_none()
            && obj.get("toolCall").and_then(Value::as_object).is_some()
        {
            let mut m = obj.clone();
            if let Some(tc) = obj.get("toolCall").and_then(Value::as_object) {
                if let Some(name) = tc.get("name").and_then(Value::as_str) {
                    m.insert("tool_name".into(), Value::String(name.to_string()));
                }
                if let Some(args) = tc.get("args") {
                    m.insert("tool_input".into(), args.clone());
                }
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    m.insert("tool_call_id".into(), Value::String(id.to_string()));
                }
            }
            if obj.get("tool_input").is_none() {
                if let Some(args) = obj
                    .get("toolCall")
                    .and_then(Value::as_object)
                    .and_then(|t| t.get("args"))
                {
                    m.insert("tool_input".into(), args.clone());
                }
            }
            m
        } else {
            obj.clone()
        };
        let obj = &normalized;

        // Antigravity `result`/`tool_output`/`tool_response` → `tool_result`;
        // wrap a string result into a value.
        let tool_result = obj
            .get("tool_result")
            .or_else(|| obj.get("toolResult"))
            .or_else(|| obj.get("tool_response"))
            .or_else(|| obj.get("toolResponse"))
            .or_else(|| obj.get("result"))
            .or_else(|| obj.get("tool_output"))
            .cloned();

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
            || tool_name == "run_command"
            || tool_name == "Bash"
            || tool_name == "Shell"
            || tool_name == "shell"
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

        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(Utf8PathBuf::from);

        let workspace_root = obj
            .get("workspace_root")
            .and_then(Value::as_str)
            .or_else(|| obj.get("workspaceRoot").and_then(Value::as_str))
            .or_else(|| {
                obj.get("workspacePaths")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first().and_then(|v| v.as_str()))
            })
            .map(Utf8PathBuf::from);

        let command = tool_input
            .get("command")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .or_else(|| {
                tool_input
                    .get("CommandLine")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
            });

        let stop_hook_active = obj
            .get("stop_hook_active")
            .or_else(|| obj.get("stopHookActive"))
            .or_else(|| obj.get("continuationActive"))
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
            .or_else(|| obj.get("conversationId"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let last_assistant_message = obj
            .get("last_assistant_message")
            .or_else(|| obj.get("lastAssistantMessage"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let tool_call_id = obj
            .get("tool_call_id")
            .or_else(|| obj.get("tool_use_id"))
            .or_else(|| obj.get("toolCallId"))
            .or_else(|| obj.get("toolUseId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let prompt_id = obj
            .get("prompt_id")
            .or_else(|| obj.get("promptId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let turn_id = obj
            .get("turn_id")
            .or_else(|| obj.get("turnId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let loop_count = obj
            .get("loop_count")
            .or_else(|| obj.get("loopCount"))
            .and_then(Value::as_u64);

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
            tool_call_id,
            prompt_id,
            turn_id,
            loop_count,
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
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(14))?;
        map.serialize_key("event")?;
        map.serialize_value(&self.event)?;
        map.serialize_key("surface")?;
        map.serialize_value(&match self.surface {
            Surface::Shell => "shell",
            Surface::Tool => "tool",
        })?;
        map.serialize_key("tool_name")?;
        map.serialize_value(&self.tool_name)?;
        map.serialize_key("tool_input")?;
        map.serialize_value(&self.tool_input)?;
        if let Some(r) = &self.tool_result {
            map.serialize_key("tool_result")?;
            map.serialize_value(r)?;
        }
        map.serialize_key("stop_hook_active")?;
        map.serialize_value(&self.stop_hook_active)?;
        if let Some(c) = self.cwd.as_deref() {
            map.serialize_key("cwd")?;
            map.serialize_value(&c.to_string())?;
        }
        if let Some(r) = self.workspace_root.as_deref() {
            map.serialize_key("workspace_root")?;
            map.serialize_value(&r.to_string())?;
        }
        if let Some(c) = self.command.as_deref() {
            map.serialize_key("command")?;
            map.serialize_value(c)?;
        }
        if let Some(r) = self.stop_reason.as_deref() {
            map.serialize_key("stop_reason")?;
            map.serialize_value(r)?;
        }
        if let Some(sid) = self.session_id.as_deref() {
            map.serialize_key("session_id")?;
            map.serialize_value(sid)?;
        }
        if let Some(m2) = self.last_assistant_message.as_deref() {
            map.serialize_key("last_assistant_message")?;
            map.serialize_value(m2)?;
        }
        if let Some(t) = self.tool_call_id.as_deref() {
            map.serialize_key("tool_call_id")?;
            map.serialize_value(t)?;
        }
        if let Some(p) = self.prompt_id.as_deref() {
            map.serialize_key("prompt_id")?;
            map.serialize_value(p)?;
        }
        if let Some(t) = self.turn_id.as_deref() {
            map.serialize_key("turn_id")?;
            map.serialize_value(t)?;
        }
        if let Some(n) = self.loop_count {
            map.serialize_key("loop_count")?;
            map.serialize_value(&n)?;
        }
        map.end()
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
        m.insert("stop_hook_active".into(), Value::Bool(p.stop_hook_active));
        if let Some(r) = p.stop_reason.as_deref() {
            m.insert("stop_reason".into(), Value::String(r.to_string()));
        }
        if let Some(s) = p.session_id.as_deref() {
            m.insert("session_id".into(), Value::String(s.to_string()));
        }
        if let Some(m2) = p.last_assistant_message.as_deref() {
            m.insert(
                "last_assistant_message".into(),
                Value::String(m2.to_string()),
            );
        }
        if let Some(t) = p.tool_call_id.as_deref() {
            m.insert("tool_call_id".into(), Value::String(t.to_string()));
        }
        if let Some(p) = p.prompt_id.as_deref() {
            m.insert("prompt_id".into(), Value::String(p.to_string()));
        }
        if let Some(t) = p.turn_id.as_deref() {
            m.insert("turn_id".into(), Value::String(t.to_string()));
        }
        if let Some(n) = p.loop_count {
            m.insert("loop_count".into(), Value::Number(n.into()));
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
            "sessionId": "session_1",
            "promptId": "prompt_1",
            "turnId": "turn_2",
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.event, "PostToolUse");
        assert_eq!(p.surface, Surface::Tool);
        assert_eq!(p.tool_name, "Grep");
        assert!(p.tool_result.is_some());
        assert_eq!(p.tool_call_id.as_deref(), Some("tu_1"));
        assert_eq!(p.session_id.as_deref(), Some("session_1"));
        assert_eq!(p.prompt_id.as_deref(), Some("prompt_1"));
        assert_eq!(p.turn_id.as_deref(), Some("turn_2"));
    }

    #[test]
    fn round_trip_keeps_new_fields() {
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "read_file",
            "tool_input": { "target_file": "a.rs" },
            "tool_call_id": "tu_9",
            "prompt_id": "prompt_3",
            "turn_id": "turn_4",
        });
        let p = HookPayload::from_value(raw);
        let back: Value = serde_json::to_value(p).unwrap();
        assert_eq!(back["tool_call_id"], "tu_9");
        assert_eq!(back["prompt_id"], "prompt_3");
        assert_eq!(back["turn_id"], "turn_4");
    }

    #[test]
    fn malformed_input_is_empty() {
        let p = HookPayload::from_value(serde_json::json!({"not": "a hook"}));
        assert!(p.is_empty());
    }

    #[test]
    fn reads_antigravity_payload() {
        let raw = serde_json::json!({
            "hookEventName": "PostToolUse",
            "toolCall": {
                "id": "toolu_01",
                "name": "run_command",
                "args": { "CommandLine": "grep -n foo src/a.rs" }
            },
            "result": "src/a.rs:3:foo",
            "cwd": "/repo",
            "workspacePaths": ["/repo"],
            "conversationId": "conv-1"
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.event, "PostToolUse");
        assert_eq!(p.surface, Surface::Shell);
        assert_eq!(p.tool_name, "run_command");
        assert_eq!(p.command.as_deref(), Some("grep -n foo src/a.rs"));
        assert_eq!(p.root().map(|r| r.as_str()), Some("/repo"));
        assert_eq!(p.tool_call_id.as_deref(), Some("toolu_01"));
        assert_eq!(p.session_id.as_deref(), Some("conv-1"));
        assert_eq!(
            p.tool_result.as_ref().and_then(Value::as_str),
            Some("src/a.rs:3:foo")
        );
    }

    #[test]
    fn reads_cursor_payload() {
        let raw = serde_json::json!({
            "hook_event_name": "postToolUse",
            "tool_name": "Shell",
            "tool_input": { "command": "grep -n foo src/a.rs" },
            "tool_output": "src/a.rs:3:foo",
            "cwd": "/repo"
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.event, "postToolUse");
        assert_eq!(p.surface, Surface::Shell);
        assert_eq!(p.command.as_deref(), Some("grep -n foo src/a.rs"));
        assert_eq!(
            p.tool_result.as_ref().and_then(Value::as_str),
            Some("src/a.rs:3:foo")
        );
    }

    #[test]
    fn reads_codex_payload() {
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "grep -n foo src/a.rs" },
            "tool_response": { "output": "src/a.rs:3:foo" }
        });
        let p = HookPayload::from_value(raw);
        assert_eq!(p.surface, Surface::Shell);
        assert_eq!(p.tool_name, "Bash");
        assert!(p.tool_result.is_some());
    }
}
