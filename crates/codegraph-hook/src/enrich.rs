//! Shared enrichment logic: map `file:line` matches to symbols and query the
//! call graph. Used by grep/rg modules; find/sed modules have their own.

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;
use codegraph_core::{FlowResult, Symbol};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

use crate::modules::ToolInvocation;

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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedSymbol {
    pub symbol: Symbol,
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    /// Render the symbol name/kind header (config `include_symbol`).
    #[serde(default = "default_true")]
    pub show_symbol: bool,
    pub callers: Vec<Symbol>,
    pub callees: Vec<Symbol>,
    pub flow: Option<String>,
    pub referenced: Option<Symbol>,
}

fn default_true() -> bool {
    true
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
        if seen_symbols.len() >= opts.max_symbols {
            break;
        }
        // Normalize path against root.
        let norm = normalize_path(path, inv.root());

        let Some(sym) = api.symbol_at(&norm, *line).await else {
            if std::env::var("CODEGRAPH_HOOK_DEBUG").is_ok() {
                eprintln!("codegraph hook debug: no symbol at {norm}:{line}");
            }
            continue;
        };
        if std::env::var("CODEGRAPH_HOOK_DEBUG").is_ok() {
            eprintln!(
                "codegraph hook debug: {norm}:{line} -> {} ({})",
                sym.name,
                sym.kind.as_str()
            );
        }
        if seen_symbols.contains(&sym.id) {
            continue;
        }
        seen_symbols.insert(sym.id);

        let mut enriched = EnrichedSymbol {
            symbol: sym.clone(),
            file: norm,
            line: *line,
            end_line: sym.end_line,
            show_symbol: opts.include_symbol,
            callers: Vec::new(),
            callees: Vec::new(),
            flow: None,
            referenced: None,
        };

        if opts.include_callers {
            let callers = api
                .callers(sym.id, opts.callers_depth as u32)
                .await
                .unwrap_or_default();
            enriched.callers = callers
                .into_iter()
                .take(opts.max_callers)
                .map(|mut c| {
                    c.file = relativize_path(&c.file, inv.root());
                    c
                })
                .collect();
        }
        if opts.include_callees {
            let callees = api.callees(sym.id).await.unwrap_or_default();
            enriched.callees = callees
                .into_iter()
                .take(opts.max_callees)
                .map(|mut c| {
                    c.file = relativize_path(&c.file, inv.root());
                    c
                })
                .collect();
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

/// Render a FlowResult into a compact one-line summary. Chain descriptions can
/// contain multi-line source snippets; keep the first line of each step.
fn render_flow(flow: &FlowResult, max_steps: usize) -> String {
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
fn relativize_path(file: &str, root: Option<&Utf8PathBuf>) -> String {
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

/// Aggregate enrichment into a single block keyed by symbol.
pub fn aggregate(
    enriched: &[EnrichedSymbol],
    max_matches: usize,
) -> BTreeMap<String, Vec<EnrichedSymbol>> {
    let mut by_symbol: BTreeMap<String, Vec<EnrichedSymbol>> = BTreeMap::new();
    for e in enriched.iter().take(max_matches) {
        by_symbol
            .entry(format!("{}@{}:{}", e.symbol.name, e.file, e.line))
            .or_default()
            .push(e.clone());
    }
    by_symbol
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
