//! `read_file` / `Read` tool module.
//!
//! A file read has no line anchors, so enrichment is a file-level summary: the
//! symbols defined in the file plus their call-graph context. The real file
//! content is always the body; the block is appended after it.

use codegraph_api::GraphApi;

use crate::config::ToolModuleRaw;
use crate::enrich::{relativize_path, render_flow, resolve_file_path, EnrichedSymbol, Enrichment};
use crate::modules::{tools_from_raw, Normalized, ToolInvocation, ToolModule};
use crate::render::render_block;
use std::collections::BTreeMap;

/// Input keys that carry the target file path, most specific first.
const PATH_KEYS: &[&str] = &["target_file", "file_path", "filePath", "path", "file"];

/// `read_file` / `Read`.
pub struct ReadModule {
    settings: ReadSettings,
}

#[derive(Debug, Clone)]
struct ReadSettings {
    tools: Vec<String>,
    action: String,
    /// Emit a one-line-per-symbol pointer (location, kind, caller/callee
    /// counts) instead of listing every caller/callee name. A read block is
    /// appended to file content the agent asked for, so names rarely match the
    /// requested window and the full list is pure cost.
    pointer_only: bool,
    include_symbol: bool,
    include_callers: bool,
    callers_depth: usize,
    include_callees: bool,
    include_flow: bool,
    format: String,
    max_symbols: usize,
    max_callers: usize,
    max_callees: usize,
    max_flow_steps: usize,
    code_files_only: bool,
}

impl ReadModule {
    pub fn new() -> Self {
        Self {
            settings: ReadSettings {
                tools: default_tools(),
                action: "enrich".to_string(),
                pointer_only: true,
                include_symbol: true,
                include_callers: true,
                callers_depth: 1,
                include_callees: true,
                include_flow: false,
                format: "block".to_string(),
                max_symbols: 12,
                max_callers: 5,
                max_callees: 5,
                max_flow_steps: 10,
                code_files_only: true,
            },
        }
    }

    pub fn from_raw(raw: &ToolModuleRaw) -> Self {
        let s = &raw.settings;
        Self {
            settings: ReadSettings {
                tools: tools_from_raw(raw, &default_tools()),
                action: s
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("enrich")
                    .to_string(),
                pointer_only: s
                    .get("pointer_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                include_symbol: s
                    .get("include_symbol")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                include_callers: s
                    .get("include_callers")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                callers_depth: s.get("callers_depth").and_then(|v| v.as_i64()).unwrap_or(1)
                    as usize,
                include_callees: s
                    .get("include_callees")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                include_flow: s
                    .get("include_flow")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                format: s
                    .get("format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("block")
                    .to_string(),
                max_symbols: s.get("max_symbols").and_then(|v| v.as_i64()).unwrap_or(12) as usize,
                max_callers: s.get("max_callers").and_then(|v| v.as_i64()).unwrap_or(5) as usize,
                max_callees: s.get("max_callees").and_then(|v| v.as_i64()).unwrap_or(5) as usize,
                max_flow_steps: s
                    .get("max_flow_steps")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(10) as usize,
                code_files_only: s
                    .get("code_files_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            },
        }
    }
}

impl Default for ReadModule {
    fn default() -> Self {
        Self::new()
    }
}

fn default_tools() -> Vec<String> {
    vec!["read_file".to_string(), "Read".to_string()]
}

impl ToolModule for ReadModule {
    fn id(&self) -> &str {
        "read"
    }

    fn action(&self) -> &str {
        &self.settings.action
    }

    fn matches(&self, inv: &ToolInvocation) -> bool {
        inv.surface == crate::envelope::Surface::Tool
            && self.settings.tools.iter().any(|t| t == &inv.program)
    }

    fn normalize(&self, _inv: &ToolInvocation) -> anyhow::Result<Option<Normalized>> {
        Ok(None)
    }

    async fn enrich(
        &self,
        api: &GraphApi,
        inv: &ToolInvocation,
        _output: &str,
    ) -> anyhow::Result<Option<Enrichment>> {
        if !matches!(self.settings.action.as_str(), "enrich" | "hijack")
            || self.settings.format == "off"
        {
            return Ok(None);
        }
        let Some(path) = read_path(inv) else {
            return Ok(None);
        };
        let norm = resolve_file_path(&path, inv);
        if norm.is_empty() {
            return Ok(None);
        }

        // Gate: only files present in the graph are worth summarizing.
        if self.settings.code_files_only && api.file_at(&norm).await.is_none() {
            return Ok(None);
        }

        let symbols = api.symbols_in_file(&norm, self.settings.max_symbols).await;
        if symbols.is_empty() {
            return Ok(None);
        }

        // A windowed read (`offset`/`limit`) sees only those lines, so
        // summarizing the whole file hands the agent the head of the file it
        // just chose not to read. Keep the symbols that intersect the window.
        let window = read_window(inv);
        let symbols: Vec<_> = match window {
            Some((start, end)) => symbols
                .into_iter()
                .filter(|sym| sym.line <= end && sym.end_line >= start)
                .collect(),
            None => symbols,
        };
        if symbols.is_empty() {
            return Ok(None);
        }

        let mut by_symbol: BTreeMap<String, Vec<EnrichedSymbol>> = BTreeMap::new();
        for sym in symbols.iter().take(self.settings.max_symbols) {
            let mut enriched = EnrichedSymbol {
                symbol: Some(sym.clone()),
                file: norm.clone(),
                line: sym.line,
                end_line: sym.end_line,
                show_symbol: self.settings.include_symbol,
                file_only: false,
                callers: Vec::new(),
                callees: Vec::new(),
                callers_truncated: false,
                callees_truncated: false,
                flow: None,
                referenced: None,
                explain: Vec::new(),
            };

            if self.settings.include_callers {
                let callers = api
                    .callers(sym.id, self.settings.callers_depth as u32)
                    .await
                    .unwrap_or_default();
                let truncated = callers.len() > self.settings.max_callers;
                enriched.callers = callers
                    .into_iter()
                    .take(self.settings.max_callers + 1)
                    .map(|mut c| {
                        c.file = relativize_path(&c.file, inv.root());
                        c
                    })
                    .collect();
                enriched.callers_truncated = truncated;
            }
            if self.settings.include_callees {
                let callees = api.callees(sym.id).await.unwrap_or_default();
                let truncated = callees.len() > self.settings.max_callees;
                enriched.callees = callees
                    .into_iter()
                    .take(self.settings.max_callees + 1)
                    .map(|mut c| {
                        c.file = relativize_path(&c.file, inv.root());
                        c
                    })
                    .collect();
                enriched.callees_truncated = truncated;
            }
            if self.settings.include_flow {
                enriched.flow = api.flow(sym.id).await.ok().and_then(|f| {
                    let text = render_flow(&f, self.settings.max_flow_steps);
                    (!text.is_empty()).then_some(text)
                });
            }

            // Line-prefixed key keeps the block in source order.
            by_symbol.insert(format!("{:08}:{}", sym.line, sym.name), vec![enriched]);
        }

        if by_symbol.is_empty() {
            return Ok(None);
        }
        let block = if self.settings.pointer_only && self.settings.format == "block" {
            render_pointer(&by_symbol)
        } else {
            render_block(&by_symbol, &self.settings.format)
        };
        if block.is_empty() {
            return Ok(None);
        }
        let json = Some(serde_json::to_value(&by_symbol)?);
        Ok(Some(Enrichment {
            block: Some(block),
            json,
            explain: vec![format!(
                "read module: summarized {} symbols in {norm}",
                by_symbol.len()
            )],
        }))
    }
}

/// One line per symbol: location, kind, and caller/callee counts.
///
/// A read block is appended to content the agent already asked for, so listing
/// caller names adds cost without answering the read. Counts still tell the
/// agent whether a symbol is worth a `codegraph_callers` call.
fn render_pointer(by_symbol: &BTreeMap<String, Vec<EnrichedSymbol>>) -> String {
    let mut out = String::new();
    out.push_str("\n-- codegraph enrichment --\n");
    for entries in by_symbol.values() {
        let Some(e) = entries.first() else {
            continue;
        };
        match &e.symbol {
            Some(sym) => {
                out.push_str(&format!(
                    "{}:{}-{}  {} [{}]",
                    e.file,
                    sym.line,
                    e.end_line,
                    sym.name,
                    sym.kind.as_str()
                ));
            }
            None => out.push_str(&format!("{}:{}", e.file, e.line)),
        }
        if !e.callers.is_empty() || e.callers_truncated {
            let total = e.callers.len() + usize::from(e.callers_truncated);
            out.push_str(&format!("  callers({total})"));
        }
        if !e.callees.is_empty() || e.callees_truncated {
            let total = e.callees.len() + usize::from(e.callees_truncated);
            out.push_str(&format!("  callees({total})"));
        }
        out.push('\n');
    }
    out
}

/// Line window a `read_file` / `Read` call asked for, as an inclusive range.
///
/// `None` when the call has neither `offset` nor `limit`: a whole-file read has
/// no window to intersect, so every symbol in the file is relevant.
fn read_window(inv: &ToolInvocation) -> Option<(u32, u32)> {
    let obj = inv.tool_input.as_object()?;
    let offset = obj
        .get("offset")
        .and_then(|v| v.as_u64())
        .filter(|v| *v > 0);
    let limit = obj.get("limit").and_then(|v| v.as_u64()).filter(|v| *v > 0);
    if offset.is_none() && limit.is_none() {
        return None;
    }
    let start = offset.unwrap_or(1) as u32;
    let end = limit
        .map(|l| {
            start
                .saturating_add(u32::try_from(l).unwrap_or(u32::MAX))
                .saturating_sub(1)
        })
        .unwrap_or(u32::MAX);
    Some((start, end))
}

/// Target file path from a `read_file` / `Read` tool input.
pub(crate) fn read_path(inv: &ToolInvocation) -> Option<String> {
    let obj = inv.tool_input.as_object()?;
    for key in PATH_KEYS {
        if let Some(v) = obj.get(*key).and_then(|v| v.as_str()) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::Surface;

    fn tool_inv(input: serde_json::Value) -> ToolInvocation {
        ToolInvocation {
            surface: Surface::Tool,
            program: "read_file".to_string(),
            subcommand: None,
            argv: Vec::new(),
            tool_input: input,
            cwd: None,
            workspace_root: None,
            raw: None,
        }
    }

    #[test]
    fn matches_read_tools_only() {
        let m = ReadModule::new();
        assert!(m.matches(&tool_inv(serde_json::json!({ "target_file": "a.rs" }))));

        let mut claude = tool_inv(serde_json::json!({ "file_path": "a.rs" }));
        claude.program = "Read".to_string();
        assert!(m.matches(&claude));

        let mut other = tool_inv(serde_json::json!({ "path": "a.rs" }));
        other.program = "Grep".to_string();
        assert!(!m.matches(&other));

        let mut shell = tool_inv(serde_json::json!({ "path": "a.rs" }));
        shell.surface = Surface::Shell;
        assert!(!m.matches(&shell));
    }

    #[test]
    fn extracts_path_from_known_keys() {
        assert_eq!(
            read_path(&tool_inv(serde_json::json!({ "target_file": "src/a.rs" }))).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            read_path(&tool_inv(serde_json::json!({ "file_path": "src/b.rs" }))).as_deref(),
            Some("src/b.rs")
        );
        assert_eq!(
            read_path(&tool_inv(serde_json::json!({ "path": "src/c.rs" }))).as_deref(),
            Some("src/c.rs")
        );
        assert!(read_path(&tool_inv(serde_json::json!({ "pattern": "foo" }))).is_none());
    }

    #[test]
    fn default_settings_are_cheap() {
        let m = ReadModule::new();
        assert!(!m.settings.include_flow);
        assert_eq!(m.settings.max_symbols, 12);
        assert_eq!(m.settings.max_callers, 5);
    }

    #[test]
    fn window_comes_from_offset_and_limit() {
        assert_eq!(
            read_window(&tool_inv(serde_json::json!({ "offset": 40, "limit": 20 }))),
            Some((40, 59))
        );
        assert_eq!(
            read_window(&tool_inv(serde_json::json!({ "offset": 40 }))),
            Some((40, u32::MAX))
        );
        assert_eq!(
            read_window(&tool_inv(serde_json::json!({ "limit": 20 }))),
            Some((1, 20))
        );
    }

    #[test]
    fn whole_file_read_has_no_window() {
        assert_eq!(
            read_window(&tool_inv(serde_json::json!({ "target_file": "a.rs" }))),
            None
        );
        // Zero is not a window: Grok's schema default means "unset".
        assert_eq!(
            read_window(&tool_inv(serde_json::json!({ "offset": 0, "limit": 0 }))),
            None
        );
    }
}
