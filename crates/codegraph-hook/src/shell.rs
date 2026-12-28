//! Shell command lexer for routing.
//!
//! Splits a single command string into `argv` while respecting quoting, so
//! routing decisions match the real program (`argv[0]`) rather than substring
//! scanning. Any control operator, redirection, substitution, or unquoted
//! glob metacharacter causes the command to be treated as unroutable.

use camino::Utf8PathBuf;

/// A parsed command: program name plus argv. `raw` is the original command
/// string (preserved for error messages / logging).
#[derive(Debug, Clone, Default)]
pub struct ParsedCommand {
    pub argv: Vec<String>,
    pub raw: String,
}

/// Result of lexing: either a single command, or a reason it cannot be routed.
#[derive(Debug, Clone)]
pub enum LexedCommand {
    /// A single, safely routable command.
    Command(ParsedCommand),
    /// Command contains constructs we refuse to route (pipes, redirects,
    /// substitutions, multiple commands, …).
    Unroutable { raw: String, reason: String },
}

/// Lex `input` into argv. Returns `Err` only for internal errors (never for
/// user input — user input that cannot be routed is `LexedCommand::Unroutable`).
pub fn lex(input: &str) -> anyhow::Result<LexedCommand> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(LexedCommand::Unroutable {
            raw: input.to_string(),
            reason: "empty command".into(),
        });
    }

    // Detect unquoted control / substitution operators anywhere in the string.
    // Quoted occurrences are ignored by scanning char-by-char with quote state.
    let mut in_single = false;
    let mut in_double = false;
    let mut backslash = false;
    let mut command_chars: Vec<char> = Vec::with_capacity(trimmed.len());

    for ch in trimmed.chars() {
        if backslash {
            command_chars.push(ch);
            backslash = false;
            continue;
        }
        match ch {
            '\\' if in_double => {
                backslash = true;
                command_chars.push(ch);
            }
            '\'' if !in_double => {
                in_single = !in_single;
                command_chars.push(ch);
            }
            '"' if !in_single => {
                in_double = !in_double;
                command_chars.push(ch);
            }
            '|' | ';' | '&' | '>' | '<' if !in_single && !in_double => {
                return Ok(LexedCommand::Unroutable {
                    raw: input.to_string(),
                    reason: format!("unquoted operator {ch}"),
                });
            }
            '$' | '`' if !in_single && !in_double => {
                return Ok(LexedCommand::Unroutable {
                    raw: input.to_string(),
                    reason: format!("unquoted substitution {ch}"),
                });
            }
            '\n' => {
                return Ok(LexedCommand::Unroutable {
                    raw: input.to_string(),
                    reason: "newline".into(),
                });
            }
            _ => command_chars.push(ch),
        }
    }

    if in_single || in_double {
        return Ok(LexedCommand::Unroutable {
            raw: input.to_string(),
            reason: "unterminated quote".into(),
        });
    }

    let tokens = shlex_split(&command_chars.iter().collect::<String>());
    if tokens.is_empty() {
        return Ok(LexedCommand::Unroutable {
            raw: input.to_string(),
            reason: "no tokens".into(),
        });
    }

    // Reject tokens containing glob metacharacters unquoted — they came from an
    // unquoted context, so the shell would expand them.
    for tok in &tokens {
        if tok.contains('*') || tok.contains('?') || tok.contains('[') {
            return Ok(LexedCommand::Unroutable {
                raw: input.to_string(),
                reason: format!("glob metacharacter in {tok:?}"),
            });
        }
    }

    let argv: Vec<String> = tokens.into_iter().map(|s| s.to_string()).collect();
    Ok(LexedCommand::Command(ParsedCommand {
        argv,
        raw: input.to_string(),
    }))
}

/// Split a whitespace-separated string respecting quotes (quotes already
/// balanced by the caller). Quotes are stripped from tokens.
fn shlex_split(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut backslash = false;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if backslash {
            // In double quotes, backslash only escapes $ ` " \ newline. Outside,
            // it escapes anything.
            if in_double {
                let next = chars.get(i + 1);
                if matches!(next, Some('$' | '"' | '\\' | '`') | None) {
                    cur.push(ch);
                    i += 1;
                    backslash = false;
                    continue;
                }
            }
            cur.push(ch);
            backslash = false;
            i += 1;
            continue;
        }
        match ch {
            // Inside single quotes the shell treats a backslash literally, so
            // `'\d+'` must keep its backslash; only outside (or in double
            // quotes, where the next char decides) is it an escape.
            '\\' if !in_single => {
                backslash = true;
                i += 1;
                continue;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                i += 1;
                continue;
            }
            '"' if !in_single => {
                in_double = !in_double;
                i += 1;
                continue;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(cur.iter().collect());
                    cur.clear();
                }
                i += 1;
                continue;
            }
            _ => cur.push(ch),
        }
        i += 1;
    }
    if !cur.is_empty() {
        out.push(cur.iter().collect());
    }
    out
}

/// Resolve `argv[0]` to a program name: strip the directory and any `.exe`
/// suffix, lowercased for case-insensitive comparison on Windows.
pub fn program_of(argv: &[String]) -> Option<String> {
    argv.first().map(|p| {
        let name = Utf8PathBuf::from(p)
            .file_name()
            .map(|f| f.to_string().to_string())
            .unwrap_or_else(|| p.clone());
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        name.to_ascii_lowercase()
    })
}

/// Is this argv a single search command (grep/egrep/fgrep/rg/find/sed) with no
/// redirections etc.? Callers still lex first to reject pipes/substitutions.
pub fn is_search_program(argv: &[String]) -> bool {
    matches!(
        program_of(argv).as_deref(),
        Some("grep" | "egrep" | "fgrep" | "rg" | "find" | "sed" | "perl")
    )
}

/// One segment of a shell command, between segment separators.
#[derive(Debug, Clone)]
pub struct CommandSegment {
    /// Original raw text of this segment.
    pub raw: String,
    /// Separator that follows this segment ("&&", "||", "|", ";", "\n", or "" for last).
    pub separator: String,
    /// Lexed argv if the segment is routable.
    pub argv: Option<Vec<String>>,
    /// Program name if routable.
    pub program: Option<String>,
    /// True if the program is a search command this hook can enrich.
    pub is_search: bool,
    /// True if the segment cannot be safely routed.
    pub unroutable: bool,
    /// Reason the segment is unroutable.
    pub reason: Option<String>,
    /// True if this segment is a `cd` command.
    pub is_cd: bool,
    /// Literal target path of `cd`, if set.
    pub cd_target: Option<String>,
}

/// Result of analyzing a full shell command string into segments.
#[derive(Debug, Clone)]
pub struct CommandAnalysis {
    /// Segments in order, with separators preserved for reassembly.
    pub segments: Vec<CommandSegment>,
    /// Effective cwd for each segment index, resolved from literal `cd` targets.
    pub segment_cwd: Vec<Option<Utf8PathBuf>>,
}

/// Split `raw` into command segments on unquoted `&&`, `||`, `;`, `|`, newline.
/// Each segment keeps its raw text and the separator that follows it, so the
/// command can be reassembled byte-identical except for rewritten segments.
pub fn split_segments(raw: &str) -> Vec<CommandSegment> {
    let chars: Vec<char> = raw.chars().collect();
    let mut segments: Vec<CommandSegment> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut backslash = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if backslash {
            current.push(ch);
            backslash = false;
            i += 1;
            continue;
        }
        match ch {
            '\\' => {
                backslash = true;
                current.push(ch);
                i += 1;
                continue;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(ch);
                i += 1;
                continue;
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(ch);
                i += 1;
                continue;
            }
            '&' if !in_single && !in_double => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    segments.push(emit_segment(&current, "&&"));
                    current.clear();
                    i += 2;
                    continue;
                }
                current.push(ch);
                i += 1;
                continue;
            }
            '|' if !in_single && !in_double => {
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    segments.push(emit_segment(&current, "||"));
                    current.clear();
                    i += 2;
                    continue;
                }
                segments.push(emit_segment(&current, "|"));
                current.clear();
                i += 1;
                continue;
            }
            ';' if !in_single && !in_double => {
                segments.push(emit_segment(&current, ";"));
                current.clear();
                i += 1;
                continue;
            }
            '\n' => {
                segments.push(emit_segment(&current, "\n"));
                current.clear();
                i += 1;
                continue;
            }
            _ => {
                current.push(ch);
                i += 1;
            }
        }
    }
    segments.push(emit_segment(&current, ""));
    segments
}

fn emit_segment(chars: &[char], separator: &str) -> CommandSegment {
    CommandSegment {
        raw: chars.iter().collect(),
        separator: separator.to_string(),
        argv: None,
        program: None,
        is_search: false,
        unroutable: false,
        reason: None,
        is_cd: false,
        cd_target: None,
    }
}

/// Strip leading `NAME=value` assignments from `rest`, returning the remainder.
fn strip_assignment(rest: &str) -> Option<&str> {
    let trimmed = rest.trim_start();
    let eq = trimmed.find('=')?;
    let name = &trimmed[..eq];
    if name.is_empty()
        || !name
            .chars()
            .next()
            .map(|c| c.is_alphabetic() || c == '_')
            .unwrap_or(false)
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let after_eq = &trimmed[eq + 1..];
    let end = assignment_value_end(after_eq)?;
    Some(&after_eq[end..])
}

/// Byte end of an assignment value (quoted or unquoted). `None` on unbalanced
/// quotes.
fn assignment_value_end(value: &str) -> Option<usize> {
    let mut in_single = false;
    let mut in_double = false;
    let mut backslash = false;
    for (i, ch) in value.char_indices() {
        if backslash {
            backslash = false;
            continue;
        }
        match ch {
            '\\' => backslash = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => return Some(i),
            _ => {}
        }
    }
    if in_single || in_double {
        None
    } else {
        Some(value.len())
    }
}

/// Strip a leading `command` / `exec` / `env` wrapper from `rest`.
fn strip_wrapper(rest: &str) -> &str {
    let trimmed = rest.trim_start();
    for wrapper in ["command", "exec", "env"] {
        if trimmed.len() > wrapper.len()
            && trimmed.starts_with(wrapper)
            && trimmed.as_bytes()[wrapper.len()] == b' '
        {
            return trimmed[wrapper.len()..].trim_start();
        }
    }
    rest
}

/// Analyze a segment's raw text: strip assignments/wrappers, lex, detect cd.
pub fn analyze_segment(raw: &str) -> CommandSegment {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return CommandSegment {
            raw: raw.to_string(),
            separator: String::new(),
            argv: None,
            program: None,
            is_search: false,
            unroutable: true,
            reason: Some("empty segment".into()),
            is_cd: false,
            cd_target: None,
        };
    }

    let mut rest = trimmed;
    while let Some(r) = strip_assignment(rest) {
        rest = r;
    }
    rest = strip_wrapper(rest);

    let lexed = match lex(rest) {
        Ok(LexedCommand::Command(c)) => c,
        Ok(LexedCommand::Unroutable { reason, .. }) => {
            return CommandSegment {
                raw: raw.to_string(),
                separator: String::new(),
                argv: None,
                program: None,
                is_search: false,
                unroutable: true,
                reason: Some(reason),
                is_cd: false,
                cd_target: None,
            };
        }
        Err(e) => {
            return CommandSegment {
                raw: raw.to_string(),
                separator: String::new(),
                argv: None,
                program: None,
                is_search: false,
                unroutable: true,
                reason: Some(format!("lex error: {e}")),
                is_cd: false,
                cd_target: None,
            };
        }
    };

    let program = program_of(&lexed.argv);
    let is_search = program.as_deref().is_some_and(|p| {
        matches!(
            p,
            "grep" | "egrep" | "fgrep" | "rg" | "find" | "sed" | "perl"
        )
    });

    let (is_cd, cd_target) = if program.as_deref() == Some("cd") {
        if lexed.argv.len() >= 2 {
            let target = &lexed.argv[1];
            let literal = !target.starts_with('$') && !target.starts_with('~') && target != "-";
            (true, if literal { Some(target.clone()) } else { None })
        } else {
            (true, None)
        }
    } else {
        (false, None)
    };

    CommandSegment {
        raw: raw.to_string(),
        separator: String::new(),
        argv: Some(lexed.argv),
        program,
        is_search,
        unroutable: false,
        reason: None,
        is_cd,
        cd_target,
    }
}

/// Analyze a full command string: split into segments, analyze each, and
/// compute the effective cwd for each segment from literal `cd` targets.
pub fn analyze_command(raw: &str, base_cwd: Option<&Utf8PathBuf>) -> CommandAnalysis {
    let segments_raw = split_segments(raw);
    let mut segments: Vec<CommandSegment> = Vec::with_capacity(segments_raw.len());
    for seg in segments_raw {
        segments.push(analyze_segment(&seg.raw));
        // Restore the separator that split_segments preserved.
        let last = segments.last_mut().unwrap();
        last.separator = seg.separator;
    }

    let mut segment_cwd: Vec<Option<Utf8PathBuf>> = Vec::with_capacity(segments.len());
    let mut current = base_cwd.map(|p| p.to_path_buf());
    let mut cwd_lost = false;
    for seg in &mut segments {
        if seg.is_cd {
            if let Some(target) = &seg.cd_target {
                let p = Utf8PathBuf::from(target);
                let resolved = if p.is_absolute() {
                    p
                } else if let Some(cur) = &current {
                    cur.join(p)
                } else {
                    p
                };
                current = Some(resolved);
            } else {
                // `cd` with no/literal-unusable target: cwd becomes unknown.
                current = None;
                cwd_lost = true;
            }
        } else if cwd_lost && !seg.unroutable {
            // Later commands run in an unknown directory; relative paths in
            // their output cannot be mapped back to the workspace.
            seg.unroutable = true;
            seg.reason = Some("unknown cwd after non-literal cd".into());
            current = None;
        }
        segment_cwd.push(current.clone());
    }

    CommandAnalysis {
        segments,
        segment_cwd,
    }
}

/// Reassemble a command from segments, replacing routable search segments'
/// raw text with the given normalized commands keyed by segment index.
pub fn reassemble_command(
    segments: &[CommandSegment],
    replacements: &std::collections::HashMap<usize, String>,
) -> String {
    let mut out = String::new();
    for (i, seg) in segments.iter().enumerate() {
        match replacements.get(&i) {
            Some(text) => {
                // Keep the segment's original leading and trailing whitespace
                // so separators stay spaced (`cd src && grep …`).
                let trimmed = seg.raw.trim();
                let lead_len = seg.raw.len() - seg.raw.trim_start().len();
                let trail = &seg.raw[lead_len + trimmed.len()..];
                out.push_str(&seg.raw[..lead_len]);
                out.push_str(text);
                out.push_str(trail);
            }
            None => out.push_str(&seg.raw),
        }
        if !seg.separator.is_empty() {
            out.push_str(&seg.separator);
        }
    }
    out
}

/// Names of plain filter programs whose output comes from a preceding search.
const PIPE_FILTERS: &[&str] = &[
    "head", "tail", "wc", "sort", "cut", "uniq", "nl", "less", "more", "column",
];

/// Is `program` a plain filter that does not itself produce match lines?
pub fn is_pipe_filter(program: Option<&str>) -> bool {
    program.is_some_and(|p| PIPE_FILTERS.contains(&p))
}

#[cfg(test)]
mod segment_tests {
    use super::*;

    #[test]
    fn split_and_analyze_compound_grep() {
        let analysis = analyze_command("cd src && grep -n foo .", None);
        assert_eq!(analysis.segments.len(), 2);
        // Segment 0: cd src
        assert!(analysis.segments[0].is_cd);
        assert_eq!(analysis.segments[0].cd_target.as_deref(), Some("src"));
        assert!(!analysis.segments[0].is_search);
        // Segment 1: grep -n foo .
        assert!(analysis.segments[1].is_search);
        assert_eq!(analysis.segments[1].program.as_deref(), Some("grep"));
        assert_eq!(
            analysis.segment_cwd[1].as_deref(),
            Some(Utf8PathBuf::from("src").as_path())
        );
    }

    #[test]
    fn pipe_to_head_walks_back() {
        let analysis = analyze_command("cat a.rs | grep foo | head", None);
        assert_eq!(analysis.segments.len(), 3);
        assert!(!analysis.segments[0].is_search); // cat
        assert!(analysis.segments[1].is_search); // grep
        assert!(!analysis.segments[2].is_search); // head
    }

    #[test]
    fn semicolon_chain_only_last_segment_counts() {
        let analysis = analyze_command("grep a; echo done", None);
        assert_eq!(analysis.segments.len(), 2);
        assert!(analysis.segments[0].is_search);
        assert!(!analysis.segments[1].is_search); // echo
    }

    #[test]
    fn var_assignment_prefix_routes() {
        let analysis = analyze_command("VAR=1 rg foo src/", None);
        assert_eq!(analysis.segments.len(), 1);
        assert!(analysis.segments[0].is_search);
        assert_eq!(analysis.segments[0].program.as_deref(), Some("rg"));
    }

    #[test]
    fn command_wrapper_routes() {
        let analysis = analyze_command("command grep -n foo", None);
        assert_eq!(analysis.segments.len(), 1);
        assert!(analysis.segments[0].is_search);
        assert_eq!(analysis.segments[0].program.as_deref(), Some("grep"));
    }

    #[test]
    fn redirect_on_grep_segment_unroutable_but_neighbor_routes() {
        let analysis = analyze_command("grep foo > out.txt && echo done", None);
        assert_eq!(analysis.segments.len(), 2);
        assert!(analysis.segments[0].unroutable);
        assert!(analysis.segments[0].reason.is_some());
        assert!(!analysis.segments[1].is_search); // echo
    }

    #[test]
    fn dynamic_cd_disables_tracking() {
        let analysis = analyze_command("cd \"$DIR\" && grep foo", None);
        assert_eq!(analysis.segments.len(), 2);
        assert!(analysis.segments[0].is_cd);
        assert!(analysis.segments[0].cd_target.is_none());
        // Later segments have unknown cwd.
        assert!(analysis.segment_cwd[1].is_none());
    }

    #[test]
    fn reassemble_preserves_unchanged_segments() {
        let analysis = analyze_command("cd src && grep -n foo .", None);
        let mut replacements = std::collections::HashMap::new();
        replacements.insert(1, "grep -nH --color=never foo .".to_string());
        let reassembled = reassemble_command(&analysis.segments, &replacements);
        assert!(reassembled.contains("cd src && grep -nH --color=never foo ."));
    }

    #[test]
    fn lex_still_rejects_pipe() {
        assert!(matches!(
            lex("grep foo src | head").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains('|')
        ));
    }

    #[test]
    fn lex_still_rejects_redirect() {
        assert!(matches!(
            lex("grep foo src > out.txt").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains('>')
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lex_simple_command() {
        match lex("grep -rn foo src/").unwrap() {
            LexedCommand::Command(c) => {
                assert_eq!(c.argv, vec!["grep", "-rn", "foo", "src/"]);
                assert_eq!(program_of(&c.argv), Some("grep".to_string()));
            }
            other => panic!("expected Command, got {other:?}"),
        }
    }

    #[test]
    fn lex_keeps_backslash_inside_single_quotes() {
        // POSIX: backslash is literal inside single quotes. Dropping it turns
        // `\d+` into `d+`, a different regex that matches silently wrong.
        match lex("grep -n '\\d+' file.rs").unwrap() {
            LexedCommand::Command(c) => {
                assert_eq!(c.argv, vec!["grep", "-n", "\\d+", "file.rs"]);
            }
            other => panic!("expected Command, got {other:?}"),
        }
        // Outside quotes the shell does consume the backslash.
        match lex("grep -n \\d+ file.rs").unwrap() {
            LexedCommand::Command(c) => {
                assert_eq!(c.argv, vec!["grep", "-n", "d+", "file.rs"]);
            }
            other => panic!("expected Command, got {other:?}"),
        }
    }

    #[test]
    fn lex_combined_flags() {
        match lex("rg -nF foo( src/").unwrap() {
            LexedCommand::Command(c) => {
                assert_eq!(c.argv, vec!["rg", "-nF", "foo(", "src/"]);
            }
            other => panic!("expected Command, got {other:?}"),
        }
    }

    #[test]
    fn lex_quoted_args_preserve_spaces() {
        match lex("grep -n \"foo bar\" src/").unwrap() {
            LexedCommand::Command(c) => assert_eq!(c.argv, vec!["grep", "-n", "foo bar", "src/"]),
            other => panic!("expected Command, got {other:?}"),
        }
    }

    #[test]
    fn rejects_pipe() {
        assert!(matches!(
            lex("grep foo src | head").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains('|')
        ));
    }

    #[test]
    fn rejects_redirect() {
        assert!(matches!(
            lex("grep foo src > out.txt").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains('>')
        ));
    }

    #[test]
    fn rejects_substitution() {
        assert!(matches!(
            lex("echo $(date)").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains('$')
        ));
    }

    #[test]
    fn rejects_glob() {
        assert!(matches!(
            lex("grep foo src/*.rs").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains("glob")
        ));
    }

    #[test]
    fn rejects_newline() {
        assert!(matches!(
            lex("grep foo\nsrc/").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains("newline")
        ));
    }

    #[test]
    fn rejects_unterminated_quote() {
        assert!(matches!(
            lex("grep \"foo src/").unwrap(),
            LexedCommand::Unroutable { reason, .. } if reason.contains("unterminated")
        ));
    }

    #[test]
    fn program_of_strips_dir_and_exe() {
        assert_eq!(
            program_of(&["/usr/bin/grep.exe".to_string()]),
            Some("grep".to_string())
        );
        assert_eq!(program_of(&["grep".to_string()]), Some("grep".to_string()));
        assert_eq!(program_of(&[]), None);
    }
}
