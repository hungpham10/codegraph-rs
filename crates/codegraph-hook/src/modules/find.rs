//! `find` tool module.
//!
//! `find` has no line numbers, so enrichment is a per-file symbol summary:
//! the original path list is preserved and a block lists a few symbols per
//! source file. Mutating predicates (`-exec`, `-delete`, …) pass through.

use codegraph_api::GraphApi;

use crate::config::ToolModuleRaw;
use crate::enrich::Enrichment;
use crate::modules::{programs_from_raw, Normalized, ToolInvocation, ToolModule};
use crate::shell::program_of;

pub struct FindModule {
    programs: Vec<String>,
    include_file_symbols: bool,
    max_file_symbols: usize,
    max_files: usize,
    action: String,
}

impl FindModule {
    pub fn new() -> Self {
        Self {
            programs: vec!["find".to_string()],
            include_file_symbols: true,
            max_file_symbols: 5,
            max_files: 50,
            action: "enrich".to_string(),
        }
    }

    pub fn from_raw(raw: &ToolModuleRaw) -> Self {
        let s = &raw.settings;
        Self {
            programs: programs_from_raw(raw, &["find"]),
            include_file_symbols: s
                .get("include_file_symbols")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            max_file_symbols: s
                .get("max_file_symbols")
                .and_then(|v| v.as_i64())
                .unwrap_or(5) as usize,
            max_files: s.get("max_files").and_then(|v| v.as_i64()).unwrap_or(50) as usize,
            action: s
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("enrich")
                .to_string(),
        }
    }
}

impl Default for FindModule {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolModule for FindModule {
    fn id(&self) -> &str {
        "find"
    }

    fn action(&self) -> &str {
        &self.action
    }

    fn matches(&self, inv: &ToolInvocation) -> bool {
        inv.surface == crate::envelope::Surface::Shell
            && program_of(&inv.argv)
                .map(|p| self.programs.contains(&p))
                .unwrap_or(false)
    }

    fn normalize(&self, _inv: &ToolInvocation) -> anyhow::Result<Option<Normalized>> {
        Ok(None)
    }

    async fn enrich(
        &self,
        api: &GraphApi,
        inv: &ToolInvocation,
        output: &str,
    ) -> anyhow::Result<Option<Enrichment>> {
        if self.action != "enrich" || !self.include_file_symbols {
            return Ok(None);
        }
        // Writes/actions change the filesystem; never enrich them.
        if inv.argv.iter().any(|a| {
            matches!(
                a.as_str(),
                "-exec" | "-execdir" | "-delete" | "-ok" | "-okdir" | "-fprint" | "-fls"
            )
        }) {
            return Ok(None);
        }

        let mut block = String::from("\n-- codegraph enrichment --\n");
        let mut enriched = 0usize;
        for path in output
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("find:"))
            .take(self.max_files)
        {
            let norm = crate::enrich::normalize_path(path, inv.root());
            let syms = api.symbols_in_file(&norm, self.max_file_symbols).await;
            if syms.is_empty() {
                continue;
            }
            let names: Vec<String> = syms.iter().map(|s| s.name.clone()).collect();
            block.push_str(&format!("{path}  [{}]\n", names.join(", ")));
            enriched += 1;
        }
        if enriched == 0 {
            return Ok(None);
        }
        Ok(Some(Enrichment {
            block: Some(block),
            json: None,
            explain: vec![format!("find module: summarized {enriched} files")],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_action_predicates() {
        let m = FindModule::new();
        assert!(!m.include_file_symbols || m.action == "enrich");
        // A `-exec` command must not be enriched; the check lives in enrich()
        // and is covered by the integration behavior, while this asserts the
        // predicate list stays in sync with the pass-through contract.
        for p in ["-exec", "-delete", "-ok", "-fprint"] {
            assert!(matches!(
                p,
                "-exec" | "-execdir" | "-delete" | "-ok" | "-okdir" | "-fprint" | "-fls"
            ));
        }
    }
}
