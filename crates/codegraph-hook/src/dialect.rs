//! Agent dialect translation for hook responses.
//!
//! Each agent expects hook results under its own envelope schema (event naming,
//! key spelling, and the fields it honors). [`Dialect`] renders the JSON a hook
//! handler should print to stdout for each event: `PreToolUse` (rewrite tool
//! input), `PostToolUse` (append/replace output), and `Stop` (continue / block).
//!
//! Fail-open throughout: on malformed input the renderer emits `None` so the
//! caller falls back to passing through unchanged.

use serde_json::{json, Value};

use crate::envelope::HookPayload;

/// Which agent surface is receiving this hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dialect {
    #[default]
    Claude,
    Grok,
    /// Cursor / Grok Build Agents Window (share `.cursor/hooks.json` shape).
    Cursor,
    Codex,
    Antigravity,
}

impl Dialect {
    pub fn parse(agent: &str) -> Option<Self> {
        match agent.to_ascii_lowercase().as_str() {
            "claude" | "" => Some(Self::Claude),
            "grok" => Some(Self::Grok),
            "cursor" | "agentswindow" | "agents-window" => Some(Self::Cursor),
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    /// Render the stdout a `PreToolUse` hook should print.
    ///
    /// `input` is the (possibly rewritten) tool input object. Returns `None`
    /// when the dialect wants the call to proceed unchanged (no decision).
    pub fn render_pre(&self, tool_name: &str, input: &Value) -> Option<Value> {
        let _ = tool_name;
        match self {
            Self::Claude | Self::Grok => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": input,
                }
            })),
            Self::Cursor => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "preToolUse",
                    "permission": "allow",
                    "updated_input": input,
                }
            })),
            Self::Codex => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "updatedInput": input,
                }
            })),
            Self::Antigravity => {
                // Antigravity overwrites top-level args; only the changed key
                // (CommandLine for shell) is meaningful here.
                let mut overwrite = serde_json::Map::new();
                if let Some(cmd) = input.get("command").and_then(Value::as_str) {
                    overwrite.insert("CommandLine".to_string(), Value::String(cmd.to_string()));
                }
                if overwrite.is_empty() {
                    // Nothing to rewrite — proceed unchanged.
                    return None;
                }
                Some(json!({
                    "decision": "allow",
                    "overwrite": overwrite,
                }))
            }
        }
    }

    /// Render the stdout a `PostToolUse` hook should print.
    ///
    /// `block` is the enrichment text to inject; `result` is the original tool
    /// result value. Returns `None` when nothing should be emitted.
    pub fn render_post(&self, tool_name: &str, block: &str, result: &Value) -> Option<Value> {
        if block.is_empty() {
            return None;
        }
        match self {
            Self::Claude | Self::Grok => {
                // Grok validates built-in Read results against the tool schema,
                // so appending to the object makes it drop `updatedToolOutput`.
                // Send the block as `additionalContext` instead.
                let grok_read = *self == Self::Grok
                    && (tool_name.eq_ignore_ascii_case("read_file")
                        || tool_name.eq_ignore_ascii_case("Read"));
                let truncated = result
                    .as_object()
                    .map(|m| {
                        m.get("toolResultTruncated")
                            .or_else(|| m.get("tool_response_truncated"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if grok_read || truncated {
                    return Some(json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PostToolUse",
                            "additionalContext": block,
                        }
                    }));
                }
                // Append into model-facing text.
                let mut updated = result.clone();
                if append_text(&mut updated, block) {
                    Some(json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PostToolUse",
                            "updatedToolOutput": updated,
                        }
                    }))
                } else {
                    Some(json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PostToolUse",
                            "additionalContext": block,
                        }
                    }))
                }
            }
            Self::Cursor => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "postToolUse",
                    "additional_context": block,
                }
            })),
            Self::Codex => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "additionalContext": block,
                }
            })),
            Self::Antigravity => {
                let original = collect_text(result);
                let replaced = format!("{original}\n{block}");
                Some(json!({
                    "overwriteResult": replaced,
                }))
            }
        }
    }

    /// Render the stdout a `Stop` hook should print.
    ///
    /// `reason` is the message to feed back; when `allow` is true the turn
    /// continues, otherwise the stop is allowed to proceed (emit nothing).
    pub fn render_stop(&self, reason: &str, allow: bool) -> Option<Value> {
        if !allow {
            return None;
        }
        match self {
            Self::Claude | Self::Grok => Some(json!({
                "decision": "block",
                "reason": reason,
            })),
            Self::Cursor => Some(json!({
                "followup_message": reason,
            })),
            Self::Codex => Some(json!({
                "decision": "block",
                "reason": reason,
            })),
            Self::Antigravity => Some(json!({
                "decision": "continue",
                "reason": reason,
            })),
        }
    }
}

/// Default envelope builder when no dialect matches.
pub fn default_envelope(event: &str, payload: &Value) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "updatedToolOutput": payload,
        }
    })
}

/// Walk a tool result and append `block` into the first text-holding field.
fn append_text(value: &mut Value, block: &str) -> bool {
    match value {
        Value::String(s) => {
            s.push_str(block);
            true
        }
        Value::Array(items) => items.iter_mut().any(|v| append_text(v, block)),
        Value::Object(map) => {
            const KEYS: &[&str] = &[
                "output_for_prompt",
                "stdout",
                "output",
                "content",
                "text",
                "result",
            ];
            for key in KEYS {
                if let Some(v) = map.get_mut(*key) {
                    if append_text(v, block) {
                        return true;
                    }
                }
            }
            for v in map.values_mut() {
                if append_text(v, block) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Concatenate every string field found in `result` (used by Antigravity to
/// keep the original output when replacing it).
fn collect_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(collect_text)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            const KEYS: &[&str] = &[
                "output_for_prompt",
                "stdout",
                "output",
                "content",
                "text",
                "result",
            ];
            for key in KEYS {
                if let Some(v) = map.get(*key) {
                    let text = collect_text(v);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            let mut out = String::new();
            for v in map.values() {
                let text = collect_text(v);
                if !text.is_empty() {
                    out.push_str(&text);
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Compatibility accessor: expose [`HookPayload::root`] as `&std::path::Path`.
impl HookPayload {
    pub fn root_path(&self) -> Option<&std::path::Path> {
        self.workspace_root
            .as_deref()
            .or(self.cwd.as_deref())
            .map(|p| p.as_std_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_rewrite_shape_per_agent() {
        let input = json!({ "command": "grep -n foo a.rs" });

        let claude = Dialect::Claude
            .render_pre("run_terminal_command", &input)
            .unwrap();
        assert_eq!(
            claude["hookSpecificOutput"]["updatedInput"]["command"],
            "grep -n foo a.rs"
        );

        let cursor = Dialect::Cursor.render_pre("Shell", &input).unwrap();
        assert_eq!(cursor["hookSpecificOutput"]["permission"], "allow");
        assert_eq!(
            cursor["hookSpecificOutput"]["updated_input"]["command"],
            "grep -n foo a.rs"
        );

        let codex = Dialect::Codex.render_pre("Bash", &input).unwrap();
        assert_eq!(codex["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(
            codex["hookSpecificOutput"]["updatedInput"]["command"],
            "grep -n foo a.rs"
        );

        let agy = Dialect::Antigravity
            .render_pre("run_command", &input)
            .unwrap();
        assert_eq!(agy["decision"], "allow");
        assert_eq!(agy["overwrite"]["CommandLine"], "grep -n foo a.rs");

        // Nothing to rewrite → no output.
        assert!(Dialect::Antigravity
            .render_pre("read_file", &json!({ "Path": "a.rs" }))
            .is_none());
    }

    #[test]
    fn post_enrichment_shape_per_agent() {
        let result = json!({ "output": "a.rs:1:foo" });
        let block = "-- codegraph enrichment --";

        let claude = Dialect::Claude.render_post("Bash", block, &result).unwrap();
        assert!(claude["hookSpecificOutput"]["updatedToolOutput"]["output"]
            .as_str()
            .unwrap()
            .contains(block));

        let cursor = Dialect::Cursor
            .render_post("Shell", block, &result)
            .unwrap();
        assert_eq!(cursor["hookSpecificOutput"]["additional_context"], block);

        let codex = Dialect::Codex.render_post("Bash", block, &result).unwrap();
        assert_eq!(codex["hookSpecificOutput"]["additionalContext"], block);

        let agy = Dialect::Antigravity
            .render_post("run_command", block, &result)
            .unwrap();
        assert_eq!(agy["overwriteResult"], format!("a.rs:1:foo\n{block}"));

        assert!(Dialect::Claude.render_post("Bash", "", &result).is_none());
    }

    #[test]
    fn stop_shape_per_agent() {
        assert_eq!(
            Dialect::Claude.render_stop("fix it", true).unwrap()["decision"],
            "block"
        );
        assert_eq!(
            Dialect::Cursor.render_stop("fix it", true).unwrap()["followup_message"],
            "fix it"
        );
        assert_eq!(
            Dialect::Codex.render_stop("fix it", true).unwrap()["decision"],
            "block"
        );
        assert_eq!(
            Dialect::Antigravity.render_stop("fix it", true).unwrap()["decision"],
            "continue"
        );
        assert!(Dialect::Claude.render_stop("fix it", false).is_none());
    }

    #[test]
    fn parses_agent_names() {
        assert_eq!(Dialect::parse("claude"), Some(Dialect::Claude));
        assert_eq!(Dialect::parse("grok"), Some(Dialect::Grok));
        assert_eq!(Dialect::parse("cursor"), Some(Dialect::Cursor));
        assert_eq!(Dialect::parse("codex"), Some(Dialect::Codex));
        assert_eq!(Dialect::parse("antigravity"), Some(Dialect::Antigravity));
        assert_eq!(Dialect::parse("nope"), None);
    }
}
