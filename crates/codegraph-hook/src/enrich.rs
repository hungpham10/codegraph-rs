//! Shared enrichment logic: map `file:line` matches to symbols and query the
//! call graph. Used by grep/rg modules; find/sed modules have their own.
//!
//! Enrichment is gated on "is this an indexed code file?". A hit outside any
//! enclosing symbol still gets a file-level enrichment when the file is code.

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;
use codegraph_core::{FlowResult, Symbol};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

use crate::modules::ToolInvocation;

/// Parse `path:line:content` lines (grep/rg style) into unique `(path, line, content)`.
pub fn parse_match_lines(output: &str, root: Option<&Utf8PathBuf>) -> Vec<(String, u32, String)> {
    let mut seen: std::collections::HashSet<(String, u32)> = std::collections::HashSet::new();
    let mut out: Vec<(String, u32, String)> = Vec::new();
    for line in output.lines() {
        let Some((path, line_str, content)) = split_match_line(line) else {
            continue;
        };
        let norm = normalize_path(path, root);
        if seen.insert((norm.clone(), line_str)) {
            out.push((norm, line_str, content.to_string()));
        }
    }
    out
}

/// Parse a single `path:line:content` line into (path, line, content).
pub fn split_match_line(s: &str) -> Option<(&str, u32, &str)> {
    let start = if s.len() >= 2 && s.as_bytes()[1] == b':' {
        2
    } else {
        0
    };
    let colon = s[start..].find(':')?;
    let colon = start + colon;
    let path = &s[..colon];
    let rest = &s[colon + 1..];
    let line_colon = rest.find(':')?;
    let ln = rest[..line_colon].parse::<u32>().ok()?;
    Some((path, ln, &rest[line_colon + 1..]))
}

/// Append-only enrichment result.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Enrichment {
    /// Block of text to append to the tool result.
    pub block: Option<String>,
    /// JSON payload for `format = "json"` consumers.
    pub json: Option<Value>,
    /// Decision trace for `--explain`.
    pub explain: Vec<String>,
}

/// One enriched symbol: the enclosing code unit plus its call-graph context.
/// When `symbol` is `None` this is a file-level enrichment (no enclosing
/// symbol at the matched line, but the file itself is code).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedSymbol {
    pub symbol: Option<Symbol>,
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    /// Render the symbol name/kind header (config `include_symbol`).
    #[serde(default = "default_true")]
    pub show_symbol: bool,
    /// True when this entry is a file-level header with no symbol.
    #[serde(default)]
    pub file_only: bool,
    pub callers: Vec<Symbol>,
    pub callees: Vec<Symbol>,
    /// True when the caller list was capped at max_callers + 1.
    #[serde(default, skip_serializing_if = "is_false")]
    pub callers_truncated: bool,
    /// True when the callee list was capped at max_callees + 1.
    #[serde(default, skip_serializing_if = "is_false")]
    pub callees_truncated: bool,
    pub flow: Option<String>,
    pub referenced: Option<Symbol>,
    /// Per-match explain lines collected for `--explain`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explain: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Enrichment options shared by the grep/rg modules.
#[derive(Debug, Clone)]
pub struct EnrichOptions {
    pub callers_depth: usize,
    pub include_symbol: bool,
    pub include_callers: bool,
    pub include_callees: bool,
    pub include_flow: bool,
    pub flow: String,
    pub max_symbols: usize,
    pub max_callers: usize,
    pub max_callees: usize,
    pub max_flow_steps: usize,
    /// Only enrich hits inside indexed code files. When false, restore the
    /// legacy symbol-only behaviour (skip hits with no enclosing symbol).
    pub code_files_only: bool,
}

impl Default for EnrichOptions {
    fn default() -> Self {
        Self {
            callers_depth: 1,
            include_symbol: true,
            include_callers: true,
            include_callees: true,
            include_flow: true,
            flow: "chain".to_string(),
            max_symbols: 20,
            max_callers: 10,
            max_callees: 10,
            max_flow_steps: 20,
            code_files_only: true,
        }
    }
}

/// Build enrichments for every unique `(file, line)` match in the output.
pub async fn enrich_matches(
    api: &GraphApi,
    inv: &ToolInvocation,
    matches: &[(String, u32, String)], // (path, line, content)
    opts: &EnrichOptions,
) -> anyhow::Result<Vec<EnrichedSymbol>> {
    let mut seen_symbols: HashSet<u64> = HashSet::new();
    let mut out: Vec<EnrichedSymbol> = Vec::new();

    for (path, line, _content) in matches {
        if seen_symbols.len() >= opts.max_symbols && !opts.code_files_only {
            break;
        }

        // Resolve relative grep output against the segment's cwd (e.g. `cd src
        // && grep -n foo .` prints `a.rs`, which resolves to `src/a.rs`),
        // then normalize against the workspace root so it matches graph paths.
        let norm = resolve_file_path(path, inv);

        // Gate: is this an indexed code file? Non-code files are skipped.
        if opts.code_files_only {
            let file_info = api.file_at(&norm).await;
            if file_info.is_none() {
                continue;
            }
        }

        let sym = match api.symbol_at(&norm, *line).await {
            Some(s) => s,
            None => {
                // No enclosing symbol at this line. If the file is code, fall
                // back to the nearest preceding symbol, else a file header.
                let prev = nearest_preceding_symbol(api, &norm, *line).await;
                match prev {
                    Some(s) => s,
                    None => {
                        out.push(EnrichedSymbol {
                            symbol: None,
                            file: norm.clone(),
                            line: *line,
                            end_line: *line,
                            show_symbol: opts.include_symbol,
                            file_only: true,
                            callers: Vec::new(),
                            callees: Vec::new(),
                            callers_truncated: false,
                            callees_truncated: false,
                            flow: None,
                            referenced: None,
                            explain: vec![format!(
                                "file-level enrichment: no enclosing symbol at {norm}:{line}"
                            )],
                        });
                        continue;
                    }
                }
            }
        };

        if seen_symbols.contains(&sym.id) {
            continue;
        }
        seen_symbols.insert(sym.id);

        let end_line = sym.end_line;
        let mut enriched = EnrichedSymbol {
            symbol: Some(sym.clone()),
            file: norm.clone(),
            line: *line,
            end_line,
            show_symbol: opts.include_symbol,
            file_only: false,
            callers: Vec::new(),
            callees: Vec::new(),
            callers_truncated: false,
            callees_truncated: false,
            flow: None,
            referenced: None,
            explain: Vec::new(),
        };

        if opts.include_callers {
            // Fetch max_callers + 1 so the render layer can disclose when the
            // list was capped (e.g. "callers (10/37) +27 more"). Agents that
            // read the first 10 callers must not mistake them for the full set.
            let callers = api
                .callers(sym.id, opts.callers_depth as u32)
                .await
                .unwrap_or_default();
            let truncated = callers.len() > opts.max_callers;
            enriched.callers = callers
                .into_iter()
                .take(opts.max_callers + 1)
                .map(|mut c| {
                    c.file = relativize_path(&c.file, inv.root());
                    c
                })
                .collect();
            enriched.callers_truncated = truncated;
        }
        if opts.include_callees {
            let callees = api.callees(sym.id).await.unwrap_or_default();
            let truncated = callees.len() > opts.max_callees;
            enriched.callees = callees
                .into_iter()
                .take(opts.max_callees + 1)
                .map(|mut c| {
                    c.file = relativize_path(&c.file, inv.root());
                    c
                })
                .collect();
            enriched.callees_truncated = truncated;
        }
        if opts.include_flow {
            enriched.flow = match opts.flow.as_str() {
                "explore" => {
                    let slices = api
                        .explore_flow(sym.id, None, Some(1))
                        .await
                        .unwrap_or_default();
                    if !slices.is_empty() {
                        Some(format!("explore: {} paths", slices.len()))
                    } else {
                        Some("explore: no paths".to_string())
                    }
                }
                _ => {
                    let flow = api.flow(sym.id).await.ok();
                    flow.and_then(|f| {
                        let text = render_flow(&f, opts.max_flow_steps);
                        (!text.is_empty()).then_some(text)
                    })
                }
            };
        }

        out.push(enriched);
    }

    Ok(out)
}

/// Nearest symbol whose range ends at or before `line` in `file`, ordered by
/// start line. Returns `None` when the file has no enclosing symbols.
async fn nearest_preceding_symbol(api: &GraphApi, file: &str, line: u32) -> Option<Symbol> {
    let syms = api.symbols_in_file(file, 50).await;
    let mut best: Option<Symbol> = None;
    for s in syms {
        if s.end_line <= line {
            best = Some(s);
        } else {
            break;
        }
    }
    best
}

/// Render a FlowResult into a compact one-line summary. Chain descriptions can
/// contain multi-line source snippets; keep the first line of each step.
pub(crate) fn render_flow(flow: &FlowResult, max_steps: usize) -> String {
    let parts: Vec<String> = flow
        .chain_desc
        .iter()
        .take(max_steps)
        .filter_map(|desc| {
            let first = desc.lines().next().unwrap_or("").trim();
            if first.is_empty() {
                None
            } else {
                Some(first.chars().take(80).collect::<String>())
            }
        })
        .collect();
    parts.join(" → ")
}

/// Strip the workspace root from an absolute symbol path.
pub(crate) fn relativize_path(file: &str, root: Option<&Utf8PathBuf>) -> String {
    let p = camino::Utf8Path::new(file);
    if let Some(r) = root {
        if let Ok(rel) = p.strip_prefix(r) {
            return rel.to_string();
        }
        // Symlinked workspace roots (/tmp vs /private/tmp) need canonical paths.
        if let (Ok(pc), Ok(rc)) = (p.canonicalize_utf8(), r.canonicalize_utf8()) {
            if let Ok(rel) = pc.strip_prefix(&rc) {
                return rel.to_string();
            }
        }
    }
    file.to_string()
}

/// Normalize a query path against the workspace root. Graph paths are stored
/// root-relative, so a relative grep path stays relative; an absolute path is
/// stripped of the workspace root prefix.
pub fn normalize_path(path: &str, root: Option<&Utf8PathBuf>) -> String {
    let p = camino::Utf8Path::new(path);
    let rel = if p.is_absolute() {
        root.and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p)
    } else {
        p
    };
    let s = rel.as_str().trim_start_matches("./");
    if let Some(rest) = s.strip_prefix(".codegraph/") {
        return rest.to_string();
    }
    s.to_string()
}

/// Resolve a relative match path against the segment's cwd (`inv.cwd`),
/// then normalize against the workspace root. Used for compound commands like
/// `cd src && grep -n foo .` where output paths are relative to `src/`.
pub fn resolve_file_path(path: &str, inv: &ToolInvocation) -> String {
    let p = camino::Utf8Path::new(path);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(cwd) = inv.cwd.as_ref() {
        cwd.join(path)
    } else {
        p.to_path_buf()
    };
    normalize_path(resolved.as_str(), inv.root())
}

/// Aggregate enrichment into a single block keyed by symbol. File-level
/// entries are keyed by file so each file emits at most one header.
pub fn aggregate(
    enriched: &[EnrichedSymbol],
    max_matches: usize,
) -> BTreeMap<String, Vec<EnrichedSymbol>> {
    let mut by_symbol: BTreeMap<String, Vec<EnrichedSymbol>> = BTreeMap::new();
    for e in enriched.iter().take(max_matches) {
        let key = if e.file_only {
            format!("FILE@{}", e.file)
        } else {
            format!("{}@{}:{}", e.symbol.as_ref().unwrap().name, e.file, e.line)
        };
        by_symbol.entry(key).or_default().push(e.clone());
    }
    by_symbol
}

/// Result of a PostToolUse decision.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Pass through: nothing changed (output empty, module routed nowhere, …).
    Pass,
    /// Append the block after the real output (current behaviour).
    Enrich { block: String },
    /// Replace the model-facing output with `text`. `orig_bytes` is the size of
    /// the output that was replaced, for telemetry.
    Hijack { text: String, orig_bytes: usize },
}

/// Build the compact replacement text for a hijack.
///
/// Every hit must map to a symbol (caller guarantees this); paths and symbol
/// names are written once, then every hit lists its enclosing symbol plus
/// direct callers/callees so the agent can still trace without re-grepping.
/// A short excerpt of the original match lines keeps literal anchors visible.
pub fn hijack_block(
    enrichment: &Enrichment,
    output: &str,
    orig_bytes: usize,
    excerpt_lines: usize,
    max_symbols: usize,
    unmapped: &[(String, u32, String)],
) -> String {
    let mut out = String::new();

    let mut hits_total = 0usize;
    let mut symbol_count = 0usize;
    if let Some(obj) = enrichment.json.as_ref().and_then(|v| v.as_object()) {
        for entries in obj.values() {
            if let serde_json::Value::Array(arr) = entries {
                symbol_count += 1;
                hits_total += arr.len();
            }
        }
    }

    out.push_str(&format!(
        "CodeGraph replaced {orig_bytes} bytes of grep output: {hits_total} hit(s) in {symbol_count} symbol(s).\n"
    ));
    out.push_str("Full text: rg -F <pattern> <files>\n\n");

    let mut printed = 0usize;
    let mut omitted = 0usize;
    if let Some(obj) = enrichment.json.as_ref().and_then(|v| v.as_object()) {
        for (_key, entries) in obj {
            let serde_json::Value::Array(arr) = entries else {
                continue;
            };
            for item in arr {
                if printed >= max_symbols {
                    omitted += 1;
                    continue;
                }
                printed += 1;
                let sym = item.get("symbol").filter(|v| !v.is_null());
                let file = item.get("file").and_then(|v| v.as_str()).unwrap_or("");
                let line = item.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
                let end_line = item
                    .get("end_line")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(line);
                match sym {
                    Some(s) => {
                        let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                        let kind = s.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                        out.push_str(&format!("{file}:{line}-{end_line}  {name} [{kind}]\n"));
                    }
                    None => out.push_str(&format!(
                        "{file}:{line}  (file-level match, no enclosing symbol)\n"
                    )),
                }

                for (label, field) in [("callers", "callers"), ("callees", "callees")] {
                    let Some(list) = item.get(field).and_then(|v| v.as_array()) else {
                        continue;
                    };
                    if list.is_empty() {
                        continue;
                    }
                    out.push_str(&format!("  {label}: "));
                    for c in list.iter().take(3) {
                        let cname = c.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                        let cfile = c.get("file").and_then(|v| v.as_str()).unwrap_or("");
                        let cline = c.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
                        out.push_str(&format!("{cfile}:{cline} {cname}; "));
                    }
                    out.push('\n');
                }
            }
        }
    }

    if omitted > 0 {
        out.push_str(&format!("… {omitted} more symbol(s) not shown\n"));
    }

    if !unmapped.is_empty() {
        // Hits the graph cannot place stay verbatim: a summary must never drop
        // a match the command actually found.
        out.push_str("\nUnmapped matches (kept verbatim):\n");
        for (path, line, content) in unmapped {
            out.push_str(&format!("  {path}:{line}: {content}\n"));
        }
    }

    if excerpt_lines > 0 {
        let mut shown = 0usize;
        let mut lines = output.lines().peekable();
        out.push_str("\nExcerpt of the original output:\n");
        while let Some(line) = lines.next() {
            if shown >= excerpt_lines {
                let rest = lines.count() + 1;
                out.push_str(&format!(
                    "  … {rest} more line(s), run the command again if needed\n"
                ));
                break;
            }
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
            shown += 1;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_path_strips_codegraph_prefix() {
        assert_eq!(normalize_path(".codegraph/db.sqlite", None), "db.sqlite");
        assert_eq!(normalize_path("src/a.rs", None), "src/a.rs");
    }
}
