//! `sed` tool module.
//!
//! Only read-only line-range printing (`sed -n '40,44p' file`) is enriched:
//! the output has no line numbers, but the address range lets us map each
//! printed line back to a source line. In-place/write scripts always pass
//! through untouched.

use codegraph_api::GraphApi;

use crate::config::ToolModuleRaw;
use crate::enrich::{aggregate, enrich_matches, EnrichOptions, Enrichment};
use crate::modules::{programs_from_raw, Normalized, ToolInvocation, ToolModule};
use crate::render::render_block;
use crate::shell::program_of;

pub struct SedModule {
    programs: Vec<String>,
    enrich_ranges: bool,
    action: String,
}

impl SedModule {
    pub fn new() -> Self {
        Self {
            programs: vec!["sed".to_string()],
            enrich_ranges: true,
            action: "enrich".to_string(),
        }
    }

    pub fn from_raw(raw: &ToolModuleRaw) -> Self {
        let s = &raw.settings;
        Self {
            programs: programs_from_raw(raw, &["sed"]),
            enrich_ranges: s
                .get("enrich_ranges")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            action: s
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("enrich")
                .to_string(),
        }
    }
}

impl Default for SedModule {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolModule for SedModule {
    fn id(&self) -> &str {
        "sed"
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
        if self.action != "enrich" || !self.enrich_ranges {
            return Ok(None);
        }
        // Never touch in-place writes.
        if inv
            .argv
            .iter()
            .any(|a| a == "-i" || a.starts_with("--in-place"))
        {
            return Ok(None);
        }
        let quiet = inv
            .argv
            .iter()
            .any(|a| matches!(a.as_str(), "-n" | "--quiet" | "--silent"));
        if !quiet {
            return Ok(None);
        }
        let Some((script, file)) = script_and_file(&inv.argv) else {
            return Ok(None);
        };
        let Some((start, end)) = parse_range(&script) else {
            return Ok(None);
        };

        let norm = crate::enrich::normalize_path(&file, inv.root());
        let mut matches = Vec::new();
        for (i, line) in output.lines().enumerate() {
            let source_line = start + i as u32;
            if let Some(end) = end {
                if source_line > end {
                    break;
                }
            }
            matches.push((norm.clone(), source_line, line.to_string()));
        }
        if matches.is_empty() {
            return Ok(None);
        }

        let enriched = enrich_matches(api, inv, &matches, &EnrichOptions::default()).await?;
        if enriched.is_empty() {
            return Ok(None);
        }
        let by_symbol = aggregate(&enriched, 200);
        Ok(Some(Enrichment {
            block: Some(render_block(&by_symbol, "block")),
            json: None,
            explain: vec![format!("sed module: enriched {} lines", matches.len())],
        }))
    }
}

/// Extract the script and input file from `sed` argv.
fn script_and_file(argv: &[String]) -> Option<(String, String)> {
    let mut script = None;
    let mut file = None;
    let mut i = 1;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "-e" {
            script = argv.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-e") {
            if !rest.is_empty() {
                script = Some(rest.to_string());
                i += 1;
                continue;
            }
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        if script.is_none() {
            script = Some(arg.clone());
        } else {
            file = Some(arg.clone());
        }
        i += 1;
    }
    Some((script?, file?))
}

/// Parse `A,Bp` / `Ap` addresses. Returns `(start, end)`; rejects anything with
/// regex addresses or non-print commands.
fn parse_range(script: &str) -> Option<(u32, Option<u32>)> {
    let body = script.trim().strip_suffix('p')?;
    if body.is_empty() || body.chars().any(|c| !c.is_ascii_digit() && c != ',') {
        return None;
    }
    if let Some((start, end)) = body.split_once(',') {
        Some((start.parse().ok()?, Some(end.parse().ok()?)))
    } else {
        Some((body.parse().ok()?, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_line_ranges() {
        assert_eq!(parse_range("40p"), Some((40, None)));
        assert_eq!(parse_range("40,44p"), Some((40, Some(44))));
        assert_eq!(parse_range("$p"), None);
        assert_eq!(parse_range("/foo/p"), None);
        assert_eq!(parse_range("s/a/b/"), None);
    }

    #[test]
    fn extracts_script_and_file() {
        let argv = vec![
            "sed".to_string(),
            "-n".to_string(),
            "40,44p".to_string(),
            "file.rs".to_string(),
        ];
        assert_eq!(
            script_and_file(&argv),
            Some(("40,44p".to_string(), "file.rs".to_string()))
        );
        let argv = vec![
            "sed".to_string(),
            "-n".to_string(),
            "-e".to_string(),
            "10p".to_string(),
            "file.rs".to_string(),
        ];
        assert_eq!(
            script_and_file(&argv),
            Some(("10p".to_string(), "file.rs".to_string()))
        );
    }
}
