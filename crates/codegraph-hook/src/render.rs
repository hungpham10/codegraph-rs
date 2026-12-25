//! Enrichment rendering: block / inline / json output formats.

use crate::enrich::EnrichedSymbol;
use std::collections::BTreeMap;

/// Render an enrichment block appended after the real tool output.
pub fn render_block(by_symbol: &BTreeMap<String, Vec<EnrichedSymbol>>, format: &str) -> String {
    if by_symbol.is_empty() || format == "json" || format == "off" {
        return String::new();
    }
    let mut out = String::new();
    out.push_str("\n-- codegraph enrichment --\n");
    for entries in by_symbol.values() {
        let e = &entries[0];
        if e.show_symbol {
            match &e.symbol {
                Some(sym) => {
                    out.push_str(&format!(
                        "{}:{}-{}  {}  [{}]\n",
                        e.file,
                        e.line,
                        e.end_line,
                        sym.name,
                        sym.kind.as_str()
                    ));
                }
                None => {
                    out.push_str(&format!(
                        "{}:{}  [{} lines]\n",
                        e.file,
                        e.line,
                        e.end_line - e.line + 1
                    ));
                }
            }
        } else {
            // `include_symbol = false` keeps the location but omits the name.
            out.push_str(&format!("{}:{}-{}\n", e.file, e.line, e.end_line));
        }
        if e.symbol.is_some() {
            // callers / callees
            if !e.callers.is_empty() {
                out.push_str("  callers (");
                out.push_str(&e.callers.len().to_string());
                out.push_str("): ");
                for (i, c) in e.callers.iter().enumerate() {
                    if i > 0 {
                        out.push_str("; ");
                    }
                    out.push_str(&format!("{}:{} {}", c.file, c.line, c.name));
                }
                out.push('\n');
            }
            if !e.callees.is_empty() {
                out.push_str("  callees (");
                out.push_str(&e.callees.len().to_string());
                out.push_str("): ");
                for (i, c) in e.callees.iter().enumerate() {
                    if i > 0 {
                        out.push_str("; ");
                    }
                    out.push_str(&format!("{}:{} {}", c.file, c.line, c.name));
                }
                out.push('\n');
            }
        }
        if let Some(flow) = &e.flow {
            out.push_str("  flow: ");
            out.push_str(flow);
            out.push('\n');
        }
    }
    out
}

/// Render inline: short suffix appended to each matched line.
pub fn render_inline(enriched: &[EnrichedSymbol]) -> String {
    if enriched.is_empty() {
        return String::new();
    }
    let e = &enriched[0];
    if e.show_symbol {
        match &e.symbol {
            Some(sym) => format!(
                " [fn {}; callers: {}; callees: {}]",
                sym.name,
                e.callers.len(),
                e.callees.len()
            ),
            None => format!(
                " [file-level; callers: {}; callees: {}]",
                e.callers.len(),
                e.callees.len()
            ),
        }
    } else {
        format!(
            " [callers: {}; callees: {}]",
            e.callers.len(),
            e.callees.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich::EnrichedSymbol;
    use codegraph_core::{ScopeLevel, Symbol, SymbolKind};
    use std::collections::BTreeMap;

    fn sym(name: &str, file: &str, line: u32) -> Symbol {
        Symbol {
            id: 1,
            name: name.to_string(),
            kind: SymbolKind::Function,
            scope: ScopeLevel::Global,
            scope_id: 0,
            type_ref: 0,
            type_name: None,
            file: file.to_string(),
            line,
            end_line: line + 10,
            signature: None,
            doc: None,
            annotations: Vec::new(),
            language: "test".to_string(),
            impl_trait: None,
            sig_key: None,
            module_path: None,
        }
    }

    #[test]
    fn render_block_non_empty() {
        let mut by_symbol = BTreeMap::new();
        by_symbol.insert(
            "foo@src/a.rs:1".to_string(),
            vec![EnrichedSymbol {
                symbol: Some(sym("foo", "src/a.rs", 1)),
                file: "src/a.rs".to_string(),
                line: 1,
                end_line: 11,
                show_symbol: true,
                file_only: false,
                callers: vec![],
                callees: vec![],
                flow: None,
                referenced: None,
                explain: vec![],
            }],
        );
        let out = render_block(&by_symbol, "block");
        assert!(out.contains("-- codegraph enrichment --"));
        assert!(out.contains("src/a.rs:1-11  foo  [function]"));
    }

    #[test]
    fn render_block_empty() {
        let out = render_block(&BTreeMap::new(), "block");
        assert!(out.is_empty());
    }

    #[test]
    fn render_block_without_symbol_header() {
        let mut by_symbol = BTreeMap::new();
        by_symbol.insert(
            "foo@src/a.rs:1".to_string(),
            vec![EnrichedSymbol {
                symbol: Some(sym("foo", "src/a.rs", 1)),
                file: "src/a.rs".to_string(),
                line: 1,
                end_line: 11,
                show_symbol: false,
                file_only: false,
                callers: vec![],
                callees: vec![],
                flow: None,
                referenced: None,
                explain: vec![],
            }],
        );
        let out = render_block(&by_symbol, "block");
        assert!(out.contains("src/a.rs:1-11"), "{out}");
        assert!(!out.contains("foo  [function]"), "{out}");
    }

    #[test]
    fn render_inline_non_empty() {
        let e = vec![EnrichedSymbol {
            symbol: Some(sym("foo", "src/a.rs", 1)),
            file: "src/a.rs".to_string(),
            line: 1,
            end_line: 11,
            show_symbol: true,
            file_only: false,
            callers: vec![],
            callees: vec![],
            flow: None,
            referenced: None,
            explain: vec![],
        }];
        let out = render_inline(&e);
        assert!(out.contains("[fn foo; callers: 0; callees: 0]"));
    }
}
