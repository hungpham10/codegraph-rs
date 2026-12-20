//! Parser for `.theory` files.
//!
//! Grammar (lowest to highest precedence):
//!
//! ```text
//! definitions := definition*
//! definition  := "def" IDENT "(" params? ")" "=" expr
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
//! `#` starts a comment that runs to the end of the line.

use crate::spec::{Expr, Param, Sort, SpecError};
use crate::theory::Definition;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Int(i64),
    Ident(String),
    Symbol(&'static str),
    Eof,
}

struct Lexer<'a> {
    input: &'a str,
    offset: usize,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, offset: 0 }
    }

    fn tokenize(mut self) -> Result<Vec<(Token, usize)>, SpecError> {
        let mut out = Vec::new();
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.bump();
                continue;
            }
            if ch == '#' {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.bump();
                }
                continue;
            }
            let start = self.offset;
            if ch.is_ascii_digit() {
                let mut value: i64 = 0;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    value = value
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(i64::from(d)))
                        .ok_or_else(|| self.error(start, "integer literal is too large"))?;
                    self.bump();
                }
                out.push((Token::Int(value), start));
                continue;
            }
            if ch.is_ascii_alphabetic() || ch == '_' {
                let mut ident = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                        ident.push(c);
                        self.bump();
                    } else {
                        break;
                    }
                }
                out.push((Token::Ident(ident), start));
                continue;
            }
            let two = self.input[self.offset..]
                .chars()
                .take(2)
                .collect::<String>();
            let symbol = match two.as_str() {
                "=>" | "||" | "&&" | "==" | "!=" | "<=" | ">=" => {
                    self.bump();
                    self.bump();
                    match two.as_str() {
                        "=>" => "=>",
                        "||" => "||",
                        "&&" => "&&",
                        "==" => "==",
                        "!=" => "!=",
                        "<=" => "<=",
                        ">=" => ">=",
                        _ => unreachable!(),
                    }
                }
                _ => match ch {
                    '+' => {
                        self.bump();
                        "+"
                    }
                    '-' => {
                        self.bump();
                        "-"
                    }
                    '*' => {
                        self.bump();
                        "*"
                    }
                    '/' => {
                        self.bump();
                        "/"
                    }
                    '%' => {
                        self.bump();
                        "%"
                    }
                    '^' => {
                        self.bump();
                        "^"
                    }
                    '(' => {
                        self.bump();
                        "("
                    }
                    ')' => {
                        self.bump();
                        ")"
                    }
                    ',' => {
                        self.bump();
                        ","
                    }
                    '<' => {
                        self.bump();
                        "<"
                    }
                    '>' => {
                        self.bump();
                        ">"
                    }
                    '!' => {
                        self.bump();
                        "!"
                    }
                    '=' => {
                        self.bump();
                        "="
                    }
                    other => {
                        return Err(self.error(start, &format!("unexpected character {other:?}")));
                    }
                },
            };
            out.push((Token::Symbol(symbol), start));
        }
        out.push((Token::Eof, self.input.len()));
        Ok(out)
    }

    fn peek(&self) -> Option<char> {
        self.input[self.offset..].chars().next()
    }

    fn bump(&mut self) {
        if let Some(ch) = self.peek() {
            self.offset += ch.len_utf8();
        }
    }

    fn error(&self, offset: usize, message: &str) -> SpecError {
        let (line, column) = line_column(self.input, offset);
        SpecError {
            message: format!("{message} at line {line}, column {column}"),
        }
    }
}

fn line_column(input: &str, offset: usize) -> (usize, usize) {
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

struct Parser {
    tokens: Vec<(Token, usize)>,
    pos: usize,
    source: String,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos].0
    }

    fn peek_offset(&self) -> usize {
        self.tokens[self.pos].1
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.pos].0.clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn error(&self, message: &str) -> SpecError {
        let (line, column) = line_column(&self.source, self.peek_offset());
        SpecError {
            message: format!("{message} at line {line}, column {column}"),
        }
    }

    fn eat_symbol(&mut self, symbol: &str) -> bool {
        if matches!(self.peek(), Token::Symbol(s) if *s == symbol) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_symbol(&mut self, symbol: &str) -> Result<(), SpecError> {
        if self.eat_symbol(symbol) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {symbol:?}")))
        }
    }

    fn expect_ident(&mut self) -> Result<String, SpecError> {
        match self.advance() {
            Token::Ident(name) => Ok(name),
            other => Err(self.error(&format!("expected identifier, found {other:?}"))),
        }
    }

    fn definitions(&mut self) -> Result<Vec<Definition>, SpecError> {
        let mut defs = Vec::new();
        while !matches!(self.peek(), Token::Eof) {
            let keyword = self.expect_ident()?;
            if keyword != "def" {
                return Err(self.error(&format!("expected `def`, found {keyword:?}")));
            }
            let name = self.expect_ident()?;
            self.expect_symbol("(")?;
            let mut params = Vec::new();
            if !self.eat_symbol(")") {
                loop {
                    let param = self.expect_ident()?;
                    params.push(Param {
                        name: param,
                        sort: Sort::Unknown,
                    });
                    if self.eat_symbol(",") {
                        continue;
                    }
                    self.expect_symbol(")")?;
                    break;
                }
            }
            self.expect_symbol("=")?;
            let body = self.expr()?;
            defs.push(Definition { name, params, body });
        }
        Ok(defs)
    }

    fn expr(&mut self) -> Result<Expr, SpecError> {
        self.implication()
    }

    fn implication(&mut self) -> Result<Expr, SpecError> {
        let left = self.or()?;
        if self.eat_symbol("=>") {
            let right = self.implication()?;
            return Ok(Expr::Implies(Box::new(left), Box::new(right)));
        }
        Ok(left)
    }

    fn or(&mut self) -> Result<Expr, SpecError> {
        let mut items = vec![self.and()?];
        while self.eat_symbol("||") {
            items.push(self.and()?);
        }
        if items.len() == 1 {
            Ok(items.pop().expect("one item"))
        } else {
            Ok(Expr::Or(items))
        }
    }

    fn and(&mut self) -> Result<Expr, SpecError> {
        let mut items = vec![self.comparison()?];
        while self.eat_symbol("&&") {
            items.push(self.comparison()?);
        }
        if items.len() == 1 {
            Ok(items.pop().expect("one item"))
        } else {
            Ok(Expr::And(items))
        }
    }

    fn comparison(&mut self) -> Result<Expr, SpecError> {
        let left = self.additive()?;
        let op = match self.peek() {
            Token::Symbol(s @ ("==" | "!=" | "<" | "<=" | ">" | ">=")) => *s,
            _ => return Ok(left),
        };
        self.advance();
        let right = self.additive()?;
        Ok(match op {
            "==" => Expr::Eq(Box::new(left), Box::new(right)),
            "!=" => Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            "<" => Expr::Lt(Box::new(left), Box::new(right)),
            "<=" => Expr::Le(Box::new(left), Box::new(right)),
            ">" => Expr::Gt(Box::new(left), Box::new(right)),
            ">=" => Expr::Ge(Box::new(left), Box::new(right)),
            _ => unreachable!(),
        })
    }

    fn additive(&mut self) -> Result<Expr, SpecError> {
        let mut left = self.multiplicative()?;
        loop {
            if self.eat_symbol("+") {
                let right = self.multiplicative()?;
                left = Expr::Add(Box::new(left), Box::new(right));
            } else if self.eat_symbol("-") {
                let right = self.multiplicative()?;
                left = Expr::Sub(Box::new(left), Box::new(right));
            } else {
                return Ok(left);
            }
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, SpecError> {
        let mut left = self.unary()?;
        loop {
            if self.eat_symbol("*") {
                let right = self.unary()?;
                left = Expr::Mul(Box::new(left), Box::new(right));
            } else if self.eat_symbol("/") {
                let right = self.unary()?;
                left = Expr::Div(Box::new(left), Box::new(right));
            } else if self.eat_symbol("%") {
                let right = self.unary()?;
                left = Expr::Mod(Box::new(left), Box::new(right));
            } else {
                return Ok(left);
            }
        }
    }

    fn unary(&mut self) -> Result<Expr, SpecError> {
        if self.eat_symbol("-") {
            let inner = self.unary()?;
            return Ok(match inner {
                Expr::Int(value) => Expr::Int(-value),
                other => Expr::Sub(Box::new(Expr::Int(0)), Box::new(other)),
            });
        }
        if self.eat_symbol("!") {
            let inner = self.unary()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.power()
    }

    fn power(&mut self) -> Result<Expr, SpecError> {
        let base = self.primary()?;
        if self.eat_symbol("^") {
            // Right-associative; bind tighter than unary minus on the left.
            let exponent = self.unary()?;
            return Ok(Expr::Pow(Box::new(base), Box::new(exponent)));
        }
        Ok(base)
    }

    fn primary(&mut self) -> Result<Expr, SpecError> {
        let offset = self.peek_offset();
        match self.advance() {
            Token::Int(value) => Ok(Expr::Int(value)),
            Token::Ident(name) => {
                if name == "true" {
                    return Ok(Expr::Bool(true));
                }
                if name == "false" {
                    return Ok(Expr::Bool(false));
                }
                if !self.eat_symbol("(") {
                    return Ok(Expr::Var(name));
                }
                let mut args = Vec::new();
                if !self.eat_symbol(")") {
                    loop {
                        args.push(self.expr()?);
                        if self.eat_symbol(",") {
                            continue;
                        }
                        self.expect_symbol(")")?;
                        break;
                    }
                }
                if name == "ite" {
                    if args.len() != 3 {
                        return Err(SpecError {
                            message: format!(
                                "ite expects 3 arguments at line {}, column {}",
                                line_column(&self.source, offset).0,
                                line_column(&self.source, offset).1
                            ),
                        });
                    }
                    let mut args = args.into_iter();
                    let cond = args.next().expect("checked");
                    let then = args.next().expect("checked");
                    let els = args.next().expect("checked");
                    return Ok(Expr::Ite {
                        cond: Box::new(cond),
                        then: Box::new(then),
                        els: Box::new(els),
                    });
                }
                Ok(Expr::Call { name, args })
            }
            Token::Symbol("(") => {
                let inner = self.expr()?;
                self.expect_symbol(")")?;
                Ok(inner)
            }
            other => Err(self.error(&format!("expected expression, found {other:?}"))),
        }
    }
}

/// Parse a `.theory` source into definitions.
pub fn parse_theory(source: &str) -> Result<Vec<Definition>, SpecError> {
    let tokens = Lexer::new(source).tokenize()?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        source: source.to_string(),
    };
    parser.definitions()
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
    }

    #[test]
    fn rejects_missing_paren() {
        let err = parse_theory("def f(x = x + 1").unwrap_err();
        assert!(err.message.contains("expected"), "{}", err.message);
    }

    #[test]
    fn rejects_ite_arity() {
        let err = parse_theory("def f(x) = ite(x, 1)").unwrap_err();
        assert!(err.message.contains("ite expects 3"), "{}", err.message);
    }

    #[test]
    fn parses_implication_right_associatively() {
        let body = parse_one("def f(a, b, c) = a => b => c");
        match body {
            Expr::Implies(_, right) => assert!(matches!(*right, Expr::Implies(_, _))),
            other => panic!("unexpected shape: {other:?}"),
        }
    }
}
