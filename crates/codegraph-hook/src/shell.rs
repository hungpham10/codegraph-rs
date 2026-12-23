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
            '\\' => {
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
