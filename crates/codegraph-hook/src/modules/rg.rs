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

/// Translate a plain `rg` invocation into an equivalent `grep -rn` one.
///
/// Only literal patterns are translated: ripgrep uses Rust regex, while grep
/// defaults to BRE, so `|`, `(`, `+`, `?` etc. would silently match nothing
/// instead of failing. Returning `None` leaves the command unchanged so the
/// shell reports `command not found` clearly instead of fooling the agent with
/// an empty "no matches" result.
///
/// `command` bypasses a shell function or alias named `grep`; `-F` makes grep
/// do fixed-string matching, matching `rg`'s semantics for a literal pattern.
/// `--exclude-dir` keeps grep from scanning `target/` and `node_modules/` the
/// way ripgrep skips them via `.gitignore`.
pub(crate) fn rg_to_grep(argv: &[String]) -> Option<String> {
    if argv.first().map(String::as_str) != Some("rg") {
        return None;
    }

    let mut keep: Vec<String> = Vec::new();
    let mut globs: Vec<String> = Vec::new();
    let mut patterns: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    let mut explicit = false;
    let mut end_of_opts = false;
    let mut i = 1;
    while i < argv.len() {
        let arg = &argv[i];
        if end_of_opts || !arg.starts_with('-') || arg == "-" {
            if !explicit && patterns.is_empty() {
                patterns.push(arg.clone());
            } else {
                paths.push(arg.clone());
            }
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--" => {
                end_of_opts = true;
                i += 1;
            }
            "-e" | "--regexp" => {
                let value = argv.get(i + 1)?;
                if has_regex_metachar(value) {
                    return None;
                }
                keep.push("-e".into());
                keep.push(value.clone());
                explicit = true;
                i += 2;
            }
            "-g" | "--glob" | "--iglob" => {
                let value = argv.get(i + 1)?;
                let (negated, glob) = match value.strip_prefix('!') {
                    Some(rest) => (true, rest),
                    None => (false, value.as_str()),
                };
                if glob.contains(['*', '?', '[']) {
                    globs.push(format!(
                        "{}{}",
                        if negated { "--exclude=" } else { "--include=" },
                        glob
                    ));
                } else {
                    return None;
                }
                i += 2;
            }
            "-A" | "-B" | "-C" | "--after-context" | "--before-context" | "--context" => {
                keep.push(arg.clone());
                keep.push(argv.get(i + 1)?.clone());
                i += 2;
            }
            // Flags that mean the same thing in grep and can be passed through.
            "-i"
            | "--ignore-case"
            | "-w"
            | "--word-regexp"
            | "-v"
            | "--invert-match"
            | "-l"
            | "--files-with-matches"
            | "-c"
            | "--count"
            | "-q"
            | "--quiet"
            | "-a"
            | "--text"
            | "-o"
            | "--only-matching"
            | "-s"
            | "--no-messages" => {
                keep.push(arg.clone());
                i += 1;
            }
            // Handled explicitly below.
            "-h" | "--no-filename" | "-H" | "--with-filename" | "-n" | "--line-number" => {
                keep.push(arg.clone());
                i += 1;
            }
            // Present in rg but meaningless (or invalid) for grep; safe to drop.
            "--hidden" | "--no-ignore" | "--no-ignore-vcs" => i += 1,
            _ => return None,
        }
    }

    if !explicit && patterns.is_empty() {
        return None;
    }
    // Any non-literal pattern is out of scope: grep BRE would behave
    // differently from rg Rust regex, and grep -E still differs (\d, \p{…}, …).
    if patterns.iter().any(|p| has_regex_metachar(p)) {
        return None;
    }

    let has = |flags: &[&str]| keep.iter().any(|a| flags.contains(&a.as_str()));

    // `command` bypasses a shell function or alias named `grep` (a ugrep
    // wrapper turns BRE alternation into a pattern that matches nothing).
    let mut cmd: Vec<String> = vec!["command".into(), "grep".into(), "-r".into()];
    if !has(&["-h", "--no-filename"]) {
        // Force the filename so enrichment can map `path:line:content`.
        cmd.push("-H".into());
    }
    cmd.push("-n".into());
    // Fixed-string matching: a literal rg pattern means the same in grep.
    cmd.push("-F".into());

    // Everything else we kept, except the flags already emitted above.
    for flag in &keep {
        if matches!(
            flag.as_str(),
            "-h" | "--no-filename" | "-H" | "--with-filename" | "-n" | "--line-number" | "-F"
        ) {
            continue;
        }
        cmd.push(flag.clone());
    }
    // ripgrep skips `.gitignore`d content by default; grep does not. Keep the
    // heavy output directories out instead of silently scanning them.
    for dir in [".git", "target", "node_modules"] {
        cmd.push("--exclude-dir".into());
        cmd.push(dir.into());
    }
    cmd.extend(globs);
    cmd.push("--".into());
    cmd.extend(patterns);
    if paths.is_empty() {
        paths.push(".".into());
    }
    cmd.extend(paths);
    Some(crate::modules::quote_command(&cmd))
}

/// True when a `rg` executable is on PATH.
///
/// The rewrite exists only for environments without ripgrep; when rg is present
/// the hook must leave the command alone, because grep cannot reproduce
/// `.gitignore` handling, smart case, or rg's regex flavour.
pub(crate) fn rg_available() -> bool {
    if let Ok(v) = std::env::var("CODEGRAPH_NO_RG") {
        return !matches!(v.as_str(), "1" | "true" | "yes");
    }
    rg_available_in(&std::env::var("PATH").unwrap_or_default())
}

fn rg_available_in(path: &str) -> bool {
    std::env::split_paths(path).any(|dir| {
        let candidate = dir.join("rg");
        std::fs::metadata(&candidate)
            .map(|md| md.is_file() && executable(&md))
            .unwrap_or(false)
    })
}

#[cfg(unix)]
fn executable(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_md: &std::fs::Metadata) -> bool {
    true
}

/// True when an rg invocation's pattern(s) use regex metachar.
pub(crate) fn rg_uses_regex(argv: &[String]) -> bool {
    let mut explicit = false;
    let mut i = 1;
    while i < argv.len() {
        let arg = &argv[i];
        match arg.as_str() {
            "-e" | "--regexp" => {
                if let Some(v) = argv.get(i + 1) {
                    if has_regex_metachar(v) {
                        return true;
                    }
                }
                explicit = true;
                i += 2;
            }
            "-g" | "--glob" | "--iglob" | "-A" | "-B" | "-C" | "--after-context"
            | "--before-context" | "--context" => i += 2,
            "--" => {
                let rest = argv.get(i + 1);
                return rest.map(|p| has_regex_metachar(p)).unwrap_or(false) && !explicit;
            }
            a if a.starts_with('-') && a != "-" => i += 1,
            other => {
                if !explicit {
                    return has_regex_metachar(other);
                }
                i += 1;
            }
        }
    }
    false
}

/// True when `s` contains a character that changes meaning between rg's Rust
/// regex and grep's default BRE. Literal text passes through unchanged.
///
/// A backslash itself is treated as metachar: `\d`, `\w`, `\s`, … are rg regex
/// classes grep has no equivalent for, so any backslash is out of scope.
fn has_regex_metachar(s: &str) -> bool {
    let mut backslash = false;
    for ch in s.chars() {
        if backslash {
            return true;
        }
        if ch == '\\' {
            backslash = true;
            continue;
        }
        if matches!(
            ch,
            '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            return true;
        }
    }
    false
}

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

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn rg_available_scans_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!rg_available_in(dir.path().to_str().unwrap()));
        let exe = dir.path().join("rg");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&exe).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&exe, perms).unwrap();
        }
        assert!(rg_available_in(dir.path().to_str().unwrap()));
    }

    #[test]
    fn rg_to_grep_keeps_common_flags() {
        assert_eq!(
            rg_to_grep(&argv(&["rg", "-n", "foo", "src"])).as_deref(),
            Some(
                "command grep -r -H -n -F --exclude-dir .git --exclude-dir target \
                 --exclude-dir node_modules -- foo src"
            )
        );
        assert_eq!(
            rg_to_grep(&argv(&["rg", "-i", "-w", "foo"])).as_deref(),
            Some(
                "command grep -r -H -n -F -i -w --exclude-dir .git --exclude-dir target \
                 --exclude-dir node_modules -- foo ."
            )
        );
    }

    #[test]
    fn rg_to_grep_translates_glob_and_context() {
        let cmd = rg_to_grep(&argv(&["rg", "-g", "*.rs", "-C", "2", "foo", "src"])).unwrap();
        assert!(cmd.contains("-F"), "{cmd}");
        assert!(cmd.contains("--exclude-dir"), "{cmd}");
        assert!(cmd.contains("-C 2"), "{cmd}");
    }

    #[test]
    fn rg_to_grep_rejects_rg_only_flags() {
        assert!(rg_to_grep(&argv(&["rg", "--type", "rust", "foo"])).is_none());
        assert!(rg_to_grep(&argv(&["rg", "--json", "foo"])).is_none());
        assert!(rg_to_grep(&argv(&["rg", "--files"])).is_none());
        assert!(rg_to_grep(&argv(&["rg"])).is_none());
    }

    #[test]
    fn rg_to_grep_rejects_regex_metachar() {
        for pat in [
            "a|b", "(x)", "a+", "a?", r"\d", r"\w", r"\s", "(?i)", "[a-z]", "a$", "^a",
        ] {
            assert!(
                rg_to_grep(&argv(&["rg", "-n", pat])).is_none(),
                "{pat} should not be rewritten"
            );
        }
    }

    #[test]
    fn rg_to_grep_supports_explicit_patterns() {
        assert_eq!(
            rg_to_grep(&argv(&["rg", "-e", "a", "-e", "b", "src"])).as_deref(),
            Some(
                "command grep -r -H -n -F -e a -e b --exclude-dir .git --exclude-dir target \
                 --exclude-dir node_modules -- src"
            )
        );
    }
}
