//! Parser for `.theory` files.
//!
//! The grammar lives in `src/theory/grammar.lalrpop` and is compiled by LALRPOP
//! at build time; this module is the façade every caller uses. It owns three
//! things the generated parser does not: the [`TheoryFile`] aggregate, the
//! tokenizer that turns source into `(offset, token, offset)` items, and the
//! mapping from `ParseError` to [`SpecError`].
//!
//! Grammar (lowest to highest precedence):
//!
//! ```text
//! file        := item*
//! item        := definition | obligation | contract
//! definition  := "def" IDENT "(" params? ")" "=" expr
//! obligation  := "def" IDENT "(" params? ")" "{" "invariant" expr ";" "decreases" expr ";"? "}"
//! contract    := "fn" IDENT "{" clause* "}"
//! clause      := "requires" expr ";"
//!              | "ensures"  expr ";"
//!              | ("invariant"|"decreases") "loop" "(" INT ")" ":" expr ";"
//! params      := IDENT ("," IDENT)*
//! expr        := implication
//! implication := or ("=>" implication)?
//! or          := and ("||" and)*
//! and         := comparison ("&&" comparison)*
//! comparison  := additive (("=="|"!="|"<"|"<="|">"|">=") additive)?
//! additive    := multiplicative (("+"|"-") multiplicative)*
//! multiplicative := unary (("*"|"/"|"%") unary)*
//! unary       := ("-"|"!") unary | power
//! power       := primary ("^" unary)?
//! primary     := INT | "true" | "false" | IDENT ("(" args? ")")? | "(" expr ")"
//! ```
//!
//! The final `;` before `}` may be omitted. `#` starts a comment that runs to
//! the end of the line. `ite` is a keyword with exactly three arguments; `def`,
//! `fn`, `loop`, `requires`, `ensures`, `invariant`, `decreases`, `true` and
//! `false` are reserved, so they cannot name a parameter or definition.

use lalrpop_util::ParseError;
use logos::Logos;

use crate::contract::{Contract, LoopClause};
use crate::spec::{Expr, SpecError};
use crate::theory::lexer::Token;
use crate::theory::{Definition, ObligationDef};

lalrpop_util::lalrpop_mod!(
    #[allow(clippy::all)]
    pub(crate) grammar,
    "/theory/grammar.rs"
);

/// A parsed `.theory` file: definitions, obligation macros, and contracts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TheoryFile {
    pub defs: Vec<Definition>,
    pub obligations: Vec<ObligationDef>,
    pub contracts: Vec<Contract>,
}

/// A parse failure whose message already carries `line L, column C`.
///
/// The tokenizer and the grammar both produce this, so a lex error and a
/// grammar-action error reach callers through the same shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFailure {
    pub message: String,
}

impl ParseFailure {
    pub(crate) fn at(input: &str, offset: usize, message: String) -> Self {
        let (line, column) = line_column(input, offset);
        Self {
            message: format!("{message} at line {line}, column {column}"),
        }
    }
}

impl std::fmt::Display for ParseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Parse a `.theory` source into definitions.
pub fn parse_theory(source: &str) -> Result<Vec<Definition>, SpecError> {
    Ok(parse_file(source)?.defs)
}

/// Parse a `.theory` source into definitions, obligation macros and contracts.
pub fn parse_file(source: &str) -> Result<TheoryFile, SpecError> {
    let tokens = tokenize(source)?;
    grammar::FileParser::new()
        .parse(source, tokens)
        .map_err(|error| to_spec_error(source, error))
}

/// Parse a single expression, with no trailing input allowed.
pub fn parse_expr(source: &str) -> Result<Expr, SpecError> {
    let tokens = tokenize(source)?;
    grammar::ExprParser::new()
        .parse(source, tokens)
        .map_err(|error| to_spec_error(source, error))
}

type SpannedToken = (usize, Token, usize);
type TokenResult = Result<SpannedToken, ParseFailure>;

/// Turn source into the token stream the generated parser consumes.
fn tokenize(source: &str) -> Result<Vec<TokenResult>, SpecError> {
    let mut lexer = Token::lexer(source);
    let mut tokens = Vec::new();
    while let Some(result) = lexer.next() {
        let span = lexer.span();
        match result {
            Ok(token) => tokens.push(Ok((span.start, token, span.end))),
            Err(()) => {
                let found = source.get(span.clone()).unwrap_or_default();
                let (line, column) = line_column(source, span.start);
                tokens.push(Err(ParseFailure {
                    message: format!(
                        "unexpected character {found:?} at line {line}, column {column}"
                    ),
                }));
            }
        }
    }
    Ok(tokens)
}

/// Convert a parser error into a located [`SpecError`].
fn to_spec_error(source: &str, error: ParseError<usize, Token, ParseFailure>) -> SpecError {
    let message = match error {
        ParseError::User { error } => {
            return SpecError {
                message: error.message,
            }
        }
        ParseError::InvalidToken { location } => located(source, location, "unexpected character"),
        ParseError::UnrecognizedEof { location, expected } => format!(
            "{}{}",
            located(source, location, "unexpected end of input"),
            expected_hint(&expected)
        ),
        ParseError::UnrecognizedToken {
            token: (start, token, _),
            expected,
        } => format!(
            "{}{}",
            located(source, start, &format!("unexpected `{token}`")),
            expected_hint(&expected)
        ),
        ParseError::ExtraToken {
            token: (start, token, _),
        } => located(
            source,
            start,
            &format!("unexpected trailing input `{token}`"),
        ),
    };
    SpecError { message }
}

fn located(source: &str, offset: usize, message: &str) -> String {
    let (line, column) = line_column(source, offset);
    format!("{message} at line {line}, column {column}")
}

fn expected_hint(expected: &[String]) -> String {
    if expected.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = expected.iter().map(|name| name.trim_matches('"')).collect();
    format!("; expected one of: {}", names.join(", "))
}

/// 1-based line and column of a byte offset.
pub(crate) fn line_column(input: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for ch in input[..offset.min(input.len())].chars() {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// One top-level item, collected by `File`.
pub(crate) enum FileItem {
    Definition(Definition),
    Obligation(ObligationDef),
    Contract(Contract),
}

/// One clause inside `fn name { … }`.
pub(crate) enum ClauseItem {
    Requires(Expr),
    Ensures(Expr),
    Invariant(LoopClause),
    Decreases(LoopClause),
    CoverageOnly,
}

/// Build a loop clause, rejecting an index that does not fit `u32`.
///
/// The hand-written parser reported this as `loop index is too large`; the
/// position is recovered from `@L` so the message keeps a line and column.
pub(crate) fn loop_clause(
    input: &str,
    index: i64,
    expr: Expr,
    offset: usize,
) -> Result<LoopClause, ParseError<usize, Token, ParseFailure>> {
    u32::try_from(index)
        .map(|index| LoopClause { index, expr })
        .map_err(|_| ParseError::User {
            error: ParseFailure::at(input, offset, "loop index is too large".to_string()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_one(source: &str) -> Expr {
        let defs = parse_theory(source).expect("parses");
        assert_eq!(defs.len(), 1);
        defs[0].body.clone()
    }

    #[test]
    fn parses_arithmetic_precedence() {
        // 1 + 2 * 3 -> 1 + (2*3)
        let body = parse_one("def f() = 1 + 2 * 3");
        assert_eq!(
            body,
            Expr::Add(
                Box::new(Expr::Int(1)),
                Box::new(Expr::Mul(Box::new(Expr::Int(2)), Box::new(Expr::Int(3))))
            )
        );
    }

    #[test]
    fn parses_modulo_and_power() {
        let body = parse_one("def f(x) = x^2 % 3 + 1");
        // (x^2 % 3) + 1
        assert!(matches!(body, Expr::Add(_, _)));
        assert!(format!("{body:?}").contains("Mod"));
        assert!(format!("{body:?}").contains("Pow"));
    }

    #[test]
    fn parses_unary_minus_below_power() {
        // -x^2 == -(x^2)
        let body = parse_one("def f(x) = -x^2");
        match body {
            Expr::Sub(zero, inner) => {
                assert_eq!(*zero, Expr::Int(0));
                assert!(matches!(*inner, Expr::Pow(_, _)));
            }
            other => panic!("unexpected shape: {other:?}"),
        }
    }

    #[test]
    fn parses_calls_comparisons_and_ite() {
        let body = parse_one("def f(x, y) = ite(x < y && y != 0, x % y, -x)");
        assert!(matches!(body, Expr::Ite { .. }));
        let text = format!("{body:?}");
        assert!(text.contains("Mod"));
        assert!(text.contains("And"));
    }

    #[test]
    fn parses_multiple_definitions_and_comments() {
        let defs = parse_theory(
            r#"
            # first
            def a(x) = x + 1
            def b(x, y) = a(x) * y
            "#,
        )
        .expect("parses");
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "a");
        assert_eq!(defs[1].params.len(), 2);
    }

    #[test]
    fn rejects_unknown_character() {
        let err = parse_theory("def f(x) = x @ 1").unwrap_err();
        assert!(
            err.message.contains("unexpected character"),
            "{}",
            err.message
        );
        assert!(err.message.contains("line 1"));
        assert!(err.message.contains("column 14"), "{}", err.message);
    }

    #[test]
    fn rejects_missing_paren() {
        let err = parse_theory("def f(x = x + 1").unwrap_err();
        assert!(err.message.contains("expected"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
    }

    #[test]
    fn rejects_ite_wrong_arity() {
        // `ite` is a three-argument production, so arity is a syntax error.
        let err = parse_theory("def f(x) = ite(x, 1)").unwrap_err();
        assert!(err.message.contains("unexpected"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
    }

    #[test]
    fn parses_implication_right_associatively() {
        let body = parse_one("def f(a, b, c) = a => b => c");
        match body {
            Expr::Implies(_, right) => assert!(matches!(*right, Expr::Implies(_, _))),
            other => panic!("unexpected shape: {other:?}"),
        }
    }

    #[test]
    fn parses_obligation_def() {
        let file = parse_file(
            r#"
            def BoundedCounter(var, bound) {
                invariant var <= bound;
                decreases bound - var;
            }
            "#,
        )
        .expect("parses");
        assert_eq!(file.defs.len(), 0);
        assert_eq!(file.obligations.len(), 1);
        let obligation = &file.obligations[0];
        assert_eq!(obligation.name, "BoundedCounter");
        assert_eq!(obligation.params.len(), 2);
        assert!(matches!(obligation.invariant, Expr::Le(_, _)));
        assert!(matches!(obligation.decreases, Expr::Sub(_, _)));
    }

    #[test]
    fn parses_contract_clauses() {
        let file = parse_file(
            r#"
            fn process_order {
                requires qty > 0 && balance >= qty * price;
                ensures total >= 0;
                invariant loop(0): i >= 0 && i <= n;
                decreases loop(0): n - i;
            }
            "#,
        )
        .expect("parses");
        assert_eq!(file.contracts.len(), 1);
        let contract = &file.contracts[0];
        assert_eq!(contract.target.name(), "process_order");
        assert_eq!(contract.requires.len(), 1);
        assert_eq!(contract.ensures.len(), 1, "`;` is optional before `}}`");
        assert_eq!(contract.invariants.len(), 1);
        assert_eq!(contract.invariants[0].index, 0);
        assert_eq!(contract.decreases.len(), 1);
        assert_eq!(contract.decreases[0].index, 0);
    }

    #[test]
    fn parses_coverage_only_contract() {
        let file = parse_file("fn f { coverage_only; }").expect("parses");
        assert!(file.contracts[0].coverage_only);
        assert!(file.contracts[0].requires.is_empty());
        assert!(file.contracts[0].ensures.is_empty());
    }

    #[test]
    fn parses_empty_contract() {
        let file = parse_file("fn f { }").expect("parses");
        assert_eq!(file.contracts[0].target.name(), "f");
        assert!(file.contracts[0].requires.is_empty());
    }

    #[test]
    fn parses_defs_obligations_and_contracts_together() {
        let file = parse_file(
            r#"
            def abs2(x) = ite(x < 0, -x, x)
            def Inc(i, n) { invariant i <= n; decreases n - i; }
            fn step { invariant loop(0): i <= n; }
            "#,
        )
        .expect("parses");
        assert_eq!(file.defs.len(), 1);
        assert_eq!(file.obligations.len(), 1);
        assert_eq!(file.contracts.len(), 1);
    }

    #[test]
    fn rejects_contract_without_clause_keyword() {
        let err = parse_file("fn f { i >= 0 }").unwrap_err();
        assert!(err.message.contains("requires"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
    }

    #[test]
    fn rejects_non_integer_loop_index() {
        let err = parse_file("fn f { invariant loop(i): i >= 0 }").unwrap_err();
        assert!(err.message.contains("unexpected"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
    }

    #[test]
    fn rejects_missing_clause_separator() {
        let err = parse_file("fn f { requires a requires b }").unwrap_err();
        assert!(err.message.contains("unexpected"), "{}", err.message);
        assert!(err.message.contains("requires"), "{}", err.message);
    }

    #[test]
    fn rejects_loop_index_that_does_not_fit() {
        let err = parse_file("fn f { invariant loop(4294967296): i >= 0 }").unwrap_err();
        assert!(err.message.contains("loop index"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
        assert!(err.message.contains("column"), "{}", err.message);
    }

    #[test]
    fn parse_expr_rejects_trailing_input() {
        assert!(parse_expr("i < n").is_ok());
        let err = parse_expr("i < n; j > 0").unwrap_err();
        assert!(err.message.contains("unexpected `;`"), "{}", err.message);
        assert!(err.message.contains("line 1"), "{}", err.message);
    }

    #[test]
    fn rejects_dotted_identifier_with_empty_segment() {
        // The old lexer accepted `a..b` as one identifier; the grammar's token
        // is `(\.ident)*`, which leaves `..` free for a future range syntax.
        let err = parse_theory("def f(a) = a..b").unwrap_err();
        assert!(
            err.message.contains("unexpected character"),
            "{}",
            err.message
        );
    }

    #[test]
    fn rejects_reserved_word_as_parameter() {
        // Keywords are tokens, so they can no longer name a parameter.
        let err = parse_theory("def f(def) = 1").unwrap_err();
        assert!(err.message.contains("unexpected"), "{}", err.message);
    }
}
