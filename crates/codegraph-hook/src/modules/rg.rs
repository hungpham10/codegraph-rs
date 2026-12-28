//! `rg` tool module.
//!
//! PreToolUse adds `--line-number --with-filename --no-heading --color=never`
//! when missing. PostToolUse shares the grep enricher.

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;

use crate::config::ToolModuleRaw;
use crate::enrich::{aggregate, enrich_matches, EnrichOptions, Enrichment};
use crate::modules::{programs_from_raw, Normalized, ToolInvocation, ToolModule};
use crate::render::render_block;
use crate::shell::{lex, program_of, LexedCommand, ParsedCommand};

/// `rg` (ripgrep).
pub struct RgModule {
    settings: ToolModuleSettings,
}

#[derive(Debug, Clone)]
struct ToolModuleSettings {
    pub programs: Vec<String>,
    pub normalize: bool,
    pub action: String,
    pub include_symbol: bool,
    pub include_callers: bool,
    pub callers_depth: usize,
    pub include_callees: bool,
    pub include_flow: bool,
    pub flow: String,
    pub format: String,
    pub max_matches: usize,
    pub max_symbols: usize,
    pub max_callers: usize,
    pub max_callees: usize,
    pub max_flow_steps: usize,
    pub code_files_only: bool,
}

impl RgModule {
    pub fn new() -> Self {
        Self {
            settings: ToolModuleSettings {
                programs: vec!["rg".to_string()],
                normalize: true,
                action: "enrich".to_string(),
                include_symbol: true,
                include_callers: true,
                callers_depth: 1,
                include_callees: true,
                include_flow: true,
                flow: "chain".to_string(),
                format: "block".to_string(),
                max_matches: 200,
                max_symbols: 20,
                max_callers: 10,
                max_callees: 10,
                max_flow_steps: 20,
                code_files_only: true,
            },
        }
    }

    pub fn from_raw(raw: &ToolModuleRaw) -> Self {
        let s = &raw.settings;
        Self {
            settings: ToolModuleSettings {
                programs: programs_from_raw(raw, &["rg"]),
                normalize: s.get("normalize").and_then(|v| v.as_bool()).unwrap_or(true),
                action: s
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("enrich")
                    .to_string(),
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
                    .unwrap_or(true),
                flow: s
                    .get("flow")
                    .and_then(|v| v.as_str())
                    .unwrap_or("chain")
                    .to_string(),
                format: s
                    .get("format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("block")
                    .to_string(),
                max_matches: s.get("max_matches").and_then(|v| v.as_i64()).unwrap_or(200) as usize,
                max_symbols: s.get("max_symbols").and_then(|v| v.as_i64()).unwrap_or(20) as usize,
                max_callers: s.get("max_callers").and_then(|v| v.as_i64()).unwrap_or(10) as usize,
                max_callees: s.get("max_callees").and_then(|v| v.as_i64()).unwrap_or(10) as usize,
                max_flow_steps: s
                    .get("max_flow_steps")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(20) as usize,
                code_files_only: s
                    .get("code_files_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            },
        }
    }
}

impl Default for RgModule {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolModule for RgModule {
    fn id(&self) -> &str {
        "rg"
    }

    fn action(&self) -> &str {
        &self.settings.action
    }

    fn matches(&self, inv: &ToolInvocation) -> bool {
        if inv.surface != crate::envelope::Surface::Shell {
            return false;
        }
        program_of(&inv.argv)
            .map(|p| self.settings.programs.contains(&p))
            .unwrap_or(false)
    }

    fn normalize(&self, inv: &ToolInvocation) -> anyhow::Result<Option<Normalized>> {
        if !self.settings.normalize {
            return Ok(None);
        }
        let lexed = lex(&inv.raw.clone().unwrap_or_default())?;
        let ParsedCommand { argv, .. } = match lexed {
            LexedCommand::Command(c) => c,
            LexedCommand::Unroutable { .. } => return Ok(None),
        };
        if argv.is_empty() {
            return Ok(None);
        }
        // Skip modes that cannot carry line-per-match output.
        for a in &argv {
            match a.as_str() {
                "-l" | "--files" | "-c" | "--count" | "-q" | "--quiet" | "-o"
                | "--only-matching" => {
                    return Ok(None);
                }
                a if a.starts_with("-A") || a.starts_with("-B") || a.starts_with("-C") => {
                    return Ok(None);
                }
                _ => {}
            }
        }
        let mut new_argv = argv.clone();
        // Drop conflicting heading/color options so the parse-friendly flags win,
        // then insert all normalization flags in the option section.
        new_argv.retain(|a| {
            !(a.starts_with("--color")
                || a.starts_with("--colour")
                || a == "--heading"
                || a == "--no-heading")
        });
        if !new_argv.iter().any(|a| a == "--line-number" || a == "-n") {
            new_argv.insert(1, "--line-number".to_string());
        }
        if !new_argv.iter().any(|a| a == "--with-filename" || a == "-H") {
            new_argv.insert(1, "--with-filename".to_string());
        }
        new_argv.insert(1, "--no-heading".to_string());
        new_argv.insert(1, "--color=never".to_string());
        let mut explain = Vec::new();
        explain.push(format!(
            "rg module: normalized {} -> {}",
            inv.raw.as_deref().unwrap_or(""),
            crate::modules::quote_command(&new_argv)
        ));
        Ok(Some(Normalized {
            command: Some(crate::modules::quote_command(&new_argv)),
            tool_input: None,
            explain,
        }))
    }

    async fn enrich(
        &self,
        api: &GraphApi,
        inv: &ToolInvocation,
        output: &str,
    ) -> anyhow::Result<Option<Enrichment>> {
        if !matches!(self.settings.action.as_str(), "enrich" | "hijack") {
            return Ok(None);
        }
        let matches = parse_rg_output(output, inv.workspace_root.clone());
        if matches.is_empty() {
            return Ok(None);
        }
        let enriched = enrich_matches(
            api,
            inv,
            &matches,
            &EnrichOptions {
                callers_depth: self.settings.callers_depth,
                include_symbol: self.settings.include_symbol,
                include_callers: self.settings.include_callers,
                include_callees: self.settings.include_callees,
                include_flow: self.settings.include_flow,
                flow: self.settings.flow.clone(),
                max_symbols: self.settings.max_symbols,
                max_callers: self.settings.max_callers,
                max_callees: self.settings.max_callees,
                max_flow_steps: self.settings.max_flow_steps,
                code_files_only: self.settings.code_files_only,
            },
        )
        .await?;
        if enriched.is_empty() {
            return Ok(None);
        }
        let by_symbol = aggregate(&enriched, self.settings.max_matches);
        let block = render_block(&by_symbol, &self.settings.format);
        let json = if self.settings.format == "json" {
            Some(serde_json::to_value(&by_symbol)?)
        } else {
            None
        };
        Ok(Some(Enrichment {
            block: Some(block),
            json,
            explain: vec![format!(
                "rg module: enriched {} matches across {} symbols",
                matches.len(),
                by_symbol.len()
            )],
        }))
    }
}

/// Parse `path:line:content` lines from rg output.
fn parse_rg_output(output: &str, root: Option<Utf8PathBuf>) -> Vec<(String, u32, String)> {
    let mut seen: std::collections::HashSet<(String, u32)> = std::collections::HashSet::new();
    let mut out: Vec<(String, u32, String)> = Vec::new();
    for line in output.lines() {
        let Some((path, line_str, content)) = split_once_colon(line) else {
            continue;
        };
        let Ok(ln) = line_str.parse::<u32>() else {
            continue;
        };
        let norm = crate::enrich::normalize_path(path, root.as_ref());
        if seen.insert((norm.clone(), ln)) {
            out.push((norm, ln, content.to_string()));
        }
    }
    out
}

fn split_once_colon(s: &str) -> Option<(&str, &str, &str)> {
    let start = if s.len() >= 2 && s.as_bytes()[1] == b':' {
        2
    } else {
        0
    };
    let colon_pos = s[start..].find(':')?;
    let colon_pos = start + colon_pos;
    let path = &s[..colon_pos];
    let rest = &s[colon_pos + 1..];
    let line_colon = rest.find(':')?;
    Some((path, &rest[..line_colon], &rest[line_colon + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rg_output_basic() {
        let out = "src/a.rs:42:fn foo() {\nsrc/b.rs:7:    let x = foo();\n";
        let m = parse_rg_output(out, None);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0], ("src/a.rs".to_string(), 42, "fn foo() {".to_string()));
    }

    #[test]
    fn parse_rg_output_dedupes() {
        let out = "src/a.rs:42:fn foo() {\nsrc/a.rs:42:fn foo() {\n";
        let m = parse_rg_output(out, None);
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn skip_modes() {
        assert!(skip_output(&[
            "rg".to_string(),
            "-l".to_string(),
            "foo".to_string()
        ]));
        assert!(!skip_output(&[
            "rg".to_string(),
            "-n".to_string(),
            "foo".to_string()
        ]));
    }

    fn skip_output(argv: &[String]) -> bool {
        for a in argv {
            match a.as_str() {
                "-l" | "--files" | "-c" | "--count" | "-q" | "--quiet" | "-o"
                | "--only-matching" => return true,
                a if a.starts_with("-A") || a.starts_with("-B") || a.starts_with("-C") => {
                    return true
                }
                "--no-heading" => return true,
                _ => {}
            }
        }
        false
    }
}
