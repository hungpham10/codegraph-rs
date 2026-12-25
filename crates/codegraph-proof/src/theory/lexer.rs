//! Lexer for `.theory` source.
//!
//! [`Token`] covers exactly what `grammar.lalrpop` reads. Comments (`#` to end
//! of line) and whitespace are skipped here, so the grammar sees only real
//! tokens and an error position always points at the offending one.
//!
//! Note: `/` and `//` are not comments. `/` is integer division and `//` is a
//! syntax error, so the lexer never has to disambiguate them.

use logos::FilterResult;

/// Lexical tokens for `.theory` files.
#[derive(Debug, Clone, PartialEq, logos::Logos)]
#[logos(skip r"[ \t\r\n]+")]
#[logos(skip r"#[^\n]*")]
pub enum Token {
    #[token("=>", priority = 2)]
    Implication,
    #[token("==", priority = 2)]
    Eq,
    #[token("=")]
    Assign,
    #[token("!=", priority = 2)]
    NotEq,
    #[token("!")]
    Bang,
    #[token("<=", priority = 2)]
    Le,
    #[token(">=", priority = 2)]
    Ge,
    #[token("&&", priority = 2)]
    And,
    #[token("||", priority = 2)]
    Or,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,
    #[token("-")]
    Minus,
    #[token("+")]
    Plus,
    #[token("*")]
    Star,
    #[token("/")]
    Slash,
    #[token("%")]
    Percent,
    #[token("^")]
    Pow,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token(",")]
    Comma,
    #[token(":")]
    Colon,
    #[token("::", priority = 2)]
    PathSep,
    #[token("as", priority = 3)]
    As,
    #[token(";")]
    Semicolon,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("true", priority = 3)]
    True,
    #[token("false", priority = 3)]
    False,
    #[token("def", priority = 3)]
    Def,
    #[token("fn", priority = 3)]
    Fn,
    #[token("loop", priority = 3)]
    Loop,
    #[token("requires", priority = 3)]
    Requires,
    #[token("ensures", priority = 3)]
    Ensures,
    #[token("invariant", priority = 3)]
    Invariant,
    #[token("decreases", priority = 3)]
    Decreases,
    #[token("coverage_only", priority = 3)]
    CoverageOnly,
    #[token("ite", priority = 3)]
    Ite,
    #[regex(r#""([^"\\]|\\.)*""#, |lex| Some(lex.slice()[1..lex.slice().len()-1].to_string()))]
    Str(String),
    #[regex(r"[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)*", |lex| Some(lex.slice().to_string()))]
    Ident(String),
    #[regex(r"[0-9]+", |lex| match lex.slice().parse::<i64>() {
        Ok(value) => FilterResult::Emit(value),
        Err(_) => FilterResult::Error(()),
    })]
    Int(i64),
}

impl Token {
    /// Source spelling, for parser error messages.
    fn text(&self) -> Option<&'static str> {
        Some(match self {
            Token::True => "true",
            Token::False => "false",
            Token::Ite => "ite",
            Token::Def => "def",
            Token::Fn => "fn",
            Token::Loop => "loop",
            Token::Requires => "requires",
            Token::Ensures => "ensures",
            Token::Invariant => "invariant",
            Token::Decreases => "decreases",
            Token::CoverageOnly => "coverage_only",
            Token::Implication => "=>",
            Token::Or => "||",
            Token::And => "&&",
            Token::Eq => "==",
            Token::Assign => "=",
            Token::NotEq => "!=",
            Token::Bang => "!",
            Token::Lt => "<",
            Token::Le => "<=",
            Token::Gt => ">",
            Token::Ge => ">=",
            Token::Plus => "+",
            Token::Minus => "-",
            Token::Star => "*",
            Token::Slash => "/",
            Token::Percent => "%",
            Token::Pow => "^",
            Token::LParen => "(",
            Token::RParen => ")",
            Token::Comma => ",",
            Token::Colon => ":",
            Token::PathSep => "::",
            Token::As => "as",
            Token::Semicolon => ";",
            Token::LBrace => "{",
            Token::RBrace => "}",
            Token::Int(_) | Token::Ident(_) | Token::Str(_) => return None,
        })
    }
}

impl std::fmt::Display for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Token::Int(value) => write!(formatter, "{value}"),
            Token::Ident(name) => formatter.write_str(name),
            other => formatter.write_str(other.text().expect("keyword token")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Token;
    use logos::Logos;

    fn lex(src: &str) -> Vec<Token> {
        let mut tokens = Vec::new();
        for result in Token::lexer(src) {
            match result {
                Ok(token) => tokens.push(token),
                Err(error) => panic!("lex error on {src:?}: {error:?}"),
            }
        }
        tokens
    }

    #[test]
    fn lexes_operators_and_numbers() {
        assert_eq!(
            lex("1 + 2 * 3 - x^2 / 4 % 2"),
            vec![
                Token::Int(1),
                Token::Plus,
                Token::Int(2),
                Token::Star,
                Token::Int(3),
                Token::Minus,
                Token::Ident("x".into()),
                Token::Pow,
                Token::Int(2),
                Token::Slash,
                Token::Int(4),
                Token::Percent,
                Token::Int(2),
            ]
        );
    }

    #[test]
    fn lexes_keywords_as_keywords() {
        assert_eq!(
            lex("def f(x) { requires a < b; }"),
            vec![
                Token::Def,
                Token::Ident("f".into()),
                Token::LParen,
                Token::Ident("x".into()),
                Token::RParen,
                Token::LBrace,
                Token::Requires,
                Token::Ident("a".into()),
                Token::Lt,
                Token::Ident("b".into()),
                Token::Semicolon,
                Token::RBrace,
            ]
        );
    }

    #[test]
    fn lexes_loop_index_and_call_keywords() {
        assert_eq!(
            lex("loop(0): i >= 0"),
            vec![
                Token::Loop,
                Token::LParen,
                Token::Int(0),
                Token::RParen,
                Token::Colon,
                Token::Ident("i".into()),
                Token::Ge,
                Token::Int(0),
            ]
        );
    }

    #[test]
    fn skips_comments_and_whitespace() {
        assert_eq!(
            lex("a # trailing\n  + b"),
            vec![
                Token::Ident("a".into()),
                Token::Plus,
                Token::Ident("b".into()),
            ]
        );
    }

    #[test]
    fn lexes_negative_literal_as_operator_and_operand() {
        assert_eq!(lex("-x"), vec![Token::Minus, Token::Ident("x".into())]);
    }

    #[test]
    fn lexes_dotted_identifiers() {
        assert_eq!(lex("a.b.c"), vec![Token::Ident("a.b.c".into())]);
    }

    #[test]
    fn lexes_ite_as_keyword() {
        assert_eq!(
            lex("ite(x, 1, 2)"),
            vec![
                Token::Ite,
                Token::LParen,
                Token::Ident("x".into()),
                Token::Comma,
                Token::Int(1),
                Token::Comma,
                Token::Int(2),
                Token::RParen,
            ]
        );
    }

    #[test]
    fn rejects_unknown_character() {
        let mut lexer = Token::lexer("x @ 1");
        let mut errors = 0;
        while let Some(result) = lexer.next() {
            if result.is_err() {
                errors += 1;
                assert_eq!(lexer.slice(), "@");
            }
        }
        assert_eq!(errors, 1, "`@` should be the only invalid character");
    }
}
