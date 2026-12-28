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
                    // The header labels the symbol's definition range (`def:`) and
                    // the line the search actually matched (`hit:`). Reporting only
                    // the matched line trains the model to answer with the call-site
                    // line instead of where the symbol is defined.
                    out.push_str(&format!(
                        "{} def:{}-{} hit:{}  {}  [{}]",
                        e.file,
                        sym.line,
                        e.end_line,
                        e.line,
                        sym.name,
                        sym.kind.as_str()
                    ));
                    if e.line == sym.line {
                        out.push_str("  same");
                    }
                    out.push('\n');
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
                let total = e.callers.len() + if e.callers_truncated { 1 } else { 0 };
                out.push_str("  callers (");
                out.push_str(&e.callers.len().to_string());
                if e.callers_truncated {
                    out.push('/');
                    out.push_str(&total.to_string());
                }
                out.push_str("): ");
                for (i, c) in e.callers.iter().enumerate() {
                    if i > 0 {
                        out.push_str("; ");
                    }
                    out.push_str(&format!("{}:{} {}", c.file, c.line, c.name));
                }
                if e.callers_truncated {
                    let more = e.callers.len().saturating_sub(1);
                    out.push_str(&format!("; +{} more", more));
                }
                out.push('\n');
            }
            if !e.callees.is_empty() {
                let total = e.callees.len() + if e.callees_truncated { 1 } else { 0 };
                out.push_str("  callees (");
                out.push_str(&e.callees.len().to_string());
                if e.callees_truncated {
                    out.push('/');
                    out.push_str(&total.to_string());
                }
                out.push_str("): ");
                for (i, c) in e.callees.iter().enumerate() {
                    if i > 0 {
                        out.push_str("; ");
                    }
                    out.push_str(&format!("{}:{} {}", c.file, c.line, c.name));
                    if let Some(sig) = &c.signature {
                        out.push_str(&format!("({})", sig));
                    }
                }
                if e.callees_truncated {
                    let more = e.callees.len().saturating_sub(1);
                    out.push_str(&format!("; +{} more", more));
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
                callers_truncated: false,
                callees_truncated: false,
                flow: None,
                referenced: None,
                explain: vec![],
            }],
        );
        let out = render_block(&by_symbol, "block");
        assert!(out.contains("-- codegraph enrichment --"));
        assert!(out.contains("src/a.rs def:1-11 hit:1  foo  [function]  same"));
    }

    #[test]
    fn render_block_empty() {
        let out = render_block(&BTreeMap::new(), "block");
        assert!(out.is_empty());
    }

    #[test]
    fn header_starts_at_the_definition_not_the_matched_line() {
        // A grep hit deep inside a function: the block must name where the
        // symbol starts, or the agent reads the reported line as the start and
        // goes looking for the definition itself.
        let mut by_symbol = BTreeMap::new();
        by_symbol.insert(
            "check@report.rs:83".to_string(),
            vec![EnrichedSymbol {
                symbol: Some(sym("check_closeness", "report.rs", 73)),
                file: "report.rs".to_string(),
                line: 83,
                end_line: 105,
                show_symbol: true,
                file_only: false,
                callers: vec![],
                callees: vec![],
                callers_truncated: false,
                callees_truncated: false,
                flow: None,
                referenced: None,
                explain: vec![],
            }],
        );
        let out = render_block(&by_symbol, "block");
        assert!(
            out.contains("report.rs def:73-105 hit:83  check_closeness  [function]"),
            "{out}"
        );
        assert!(!out.contains("same"), "{out}");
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
                callers_truncated: false,
                callees_truncated: false,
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
            callers_truncated: false,
            callees_truncated: false,
            flow: None,
            referenced: None,
            explain: vec![],
        }];
        let out = render_inline(&e);
        assert!(out.contains("[fn foo; callers: 0; callees: 0]"));
    }
}
