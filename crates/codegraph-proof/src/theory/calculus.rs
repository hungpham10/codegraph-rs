//! Symbolic calculus over the integer expression fragment.
//!
//! Both transforms cover polynomials whose numeric coefficients are integer
//! literals. Anything outside that fragment (division, modulo, unknown sorts,
//! calls) is rejected with a message instead of being approximated.

use crate::spec::Expr;
use std::collections::BTreeMap;

fn int(value: i64) -> Expr {
    Expr::Int(value)
}

fn add(a: Expr, b: Expr) -> Expr {
    match (a, b) {
        (Expr::Int(x), Expr::Int(y)) => Expr::Int(x.saturating_add(y)),
        (Expr::Int(0), other) | (other, Expr::Int(0)) => other,
        (a, b) => Expr::Add(Box::new(a), Box::new(b)),
    }
}

fn sub(a: Expr, b: Expr) -> Expr {
    match (a, b) {
        (Expr::Int(x), Expr::Int(y)) => Expr::Int(x.saturating_sub(y)),
        (Expr::Int(0), other) => Expr::Sub(Box::new(int(0)), Box::new(other)),
        (a, Expr::Int(0)) => a,
        (a, b) => Expr::Sub(Box::new(a), Box::new(b)),
    }
}

fn mul(a: Expr, b: Expr) -> Expr {
    match (a, b) {
        (Expr::Int(x), Expr::Int(y)) => Expr::Int(x.saturating_mul(y)),
        (Expr::Int(0), _) | (_, Expr::Int(0)) => int(0),
        (Expr::Int(1), other) | (other, Expr::Int(1)) => other,
        (a, b) => Expr::Mul(Box::new(a), Box::new(b)),
    }
}

fn pow(base: Expr, exponent: i64) -> Expr {
    match exponent {
        0 => int(1),
        1 => base,
        k => Expr::Pow(Box::new(base), Box::new(int(k))),
    }
}

/// Whether `var` occurs free in `expr`.
pub fn contains_var(expr: &Expr, var: &str) -> bool {
    match expr {
        Expr::Var(name) => name == var,
        Expr::Bool(_) | Expr::Int(_) | Expr::Unsupported { .. } | Expr::Unknown { .. } => false,
        Expr::Not(inner) | Expr::Load(inner) => contains_var(inner, var),
        Expr::And(items) | Expr::Or(items) => items.iter().any(|item| contains_var(item, var)),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::Lt(a, b)
        | Expr::Le(a, b)
        | Expr::Gt(a, b)
        | Expr::Ge(a, b)
        | Expr::Add(a, b)
        | Expr::Sub(a, b)
        | Expr::Mul(a, b)
        | Expr::Div(a, b)
        | Expr::Mod(a, b)
        | Expr::Pow(a, b)
        | Expr::BitAnd(a, b)
        | Expr::BitOr(a, b)
        | Expr::BitXor(a, b)
        | Expr::Shl(a, b)
        | Expr::Shr(a, b) => contains_var(a, var) || contains_var(b, var),
        Expr::Ite { cond, then, els } => {
            contains_var(cond, var) || contains_var(then, var) || contains_var(els, var)
        }
        Expr::Store { addr, value } => contains_var(addr, var) || contains_var(value, var),
        Expr::Forall { body, .. } | Expr::Exists { body, .. } => contains_var(body, var),
        Expr::Phi(arms) => arms
            .iter()
            .any(|(guard, value)| contains_var(guard, var) || contains_var(value, var)),
        Expr::Call { args, .. } => args.iter().any(|arg| contains_var(arg, var)),
    }
}

/// Symbolic derivative of `expr` with respect to `var`.
pub fn derivative(expr: &Expr, var: &str) -> Result<Expr, String> {
    if !contains_var(expr, var) {
        return Ok(int(0));
    }
    match expr {
        Expr::Int(_) => Ok(int(0)),
        Expr::Var(name) => Ok(int(i64::from(name == var))),
        Expr::Add(a, b) => Ok(add(derivative(a, var)?, derivative(b, var)?)),
        Expr::Sub(a, b) => Ok(sub(derivative(a, var)?, derivative(b, var)?)),
        Expr::Mul(a, b) => Ok(add(
            mul(derivative(a, var)?, (**b).clone()),
            mul((**a).clone(), derivative(b, var)?),
        )),
        Expr::Pow(base, exponent) => {
            let Expr::Int(k) = **exponent else {
                return Err("derivative: exponent must be an integer literal".into());
            };
            if k < 0 {
                return Err("derivative: negative exponents are not polynomial".into());
            }
            if k == 0 {
                return Ok(int(0));
            }
            let inner = derivative(base, var)?;
            Ok(mul(mul(int(k), pow((**base).clone(), k - 1)), inner))
        }
        Expr::Ite { cond, then, els } => {
            if contains_var(cond, var) {
                return Err("derivative: condition depends on the differentiation variable".into());
            }
            Ok(Expr::Ite {
                cond: cond.clone(),
                then: Box::new(derivative(then, var)?),
                els: Box::new(derivative(els, var)?),
            })
        }
        Expr::Div(_, _) => Err("derivative: division is not a polynomial operation".into()),
        Expr::Mod(_, _) => Err("derivative: modulo is not a polynomial operation".into()),
        _ => Err("derivative: unsupported expression".into()),
    }
}

type Terms = BTreeMap<u32, i64>;

fn merge(target: &mut Terms, source: Terms, sign: i64) -> Result<(), String> {
    for (degree, coefficient) in source {
        let entry = target.entry(degree).or_insert(0);
        *entry = entry
            .checked_add(
                coefficient
                    .checked_mul(sign)
                    .ok_or_else(|| "integral: coefficient overflow".to_string())?,
            )
            .ok_or_else(|| "integral: coefficient overflow".to_string())?;
    }
    Ok(())
}

fn multiply(a: &Terms, b: &Terms) -> Result<Terms, String> {
    let mut out: Terms = BTreeMap::new();
    for (da, ca) in a {
        for (db, cb) in b {
            let degree = da
                .checked_add(*db)
                .ok_or_else(|| "integral: polynomial degree overflow".to_string())?;
            let coefficient = ca
                .checked_mul(*cb)
                .ok_or_else(|| "integral: coefficient overflow".to_string())?;
            let entry = out.entry(degree).or_insert(0);
            *entry = entry
                .checked_add(coefficient)
                .ok_or_else(|| "integral: coefficient overflow".to_string())?;
        }
    }
    Ok(out)
}

/// Collect `expr` as a polynomial in `var` with integer-literal coefficients.
fn polynomial(expr: &Expr, var: &str) -> Result<Terms, String> {
    match expr {
        Expr::Int(c) => Ok(Terms::from([(0, *c)])),
        Expr::Var(name) if name == var => Ok(Terms::from([(1, 1)])),
        Expr::Var(_) => Err(format!(
            "integral: coefficients must be integer literals, found {expr:?}"
        )),
        Expr::Add(a, b) => {
            let mut terms = polynomial(a, var)?;
            merge(&mut terms, polynomial(b, var)?, 1)?;
            Ok(terms)
        }
        Expr::Sub(a, b) => {
            let mut terms = polynomial(a, var)?;
            merge(&mut terms, polynomial(b, var)?, -1)?;
            Ok(terms)
        }
        Expr::Mul(a, b) => multiply(&polynomial(a, var)?, &polynomial(b, var)?),
        Expr::Pow(base, exponent) => {
            let Expr::Int(k) = **exponent else {
                return Err("integral: exponent must be an integer literal".into());
            };
            if k < 0 {
                return Err("integral: negative exponents are not polynomial".into());
            }
            if k > 64 {
                return Err("integral: exponent exceeds the supported degree 64".into());
            }
            let base_terms = polynomial(base, var)?;
            let mut out = Terms::from([(0, 1)]);
            for _ in 0..k {
                out = multiply(&out, &base_terms)?;
            }
            Ok(out)
        }
        _ => Err("integral: unsupported expression".into()),
    }
}

/// Symbolic antiderivative of `expr` with respect to `var`.
///
/// Only terms whose coefficient is divisible by the new exponent are
/// representable as integers; anything else is rejected rather than rounded.
pub fn integral(expr: &Expr, var: &str) -> Result<Expr, String> {
    let terms = polynomial(expr, var)?;
    let mut base: Option<Expr> = None;
    for (degree, coefficient) in terms {
        if coefficient == 0 {
            continue;
        }
        let new_degree = degree
            .checked_add(1)
            .ok_or_else(|| "integral: degree overflow".to_string())?;
        let divisor = i64::from(new_degree);
        if coefficient % divisor != 0 {
            return Err(format!(
                "integral: coefficient {coefficient} of degree {degree} is not divisible by \
                 {divisor}; fractional coefficients are unsupported"
            ));
        }
        let quotient = coefficient / divisor;
        let term = mul(
            int(quotient),
            pow(Expr::Var(var.to_string()), i64::from(new_degree)),
        );
        base = Some(match base {
            Some(current) => add(current, term),
            None => term,
        });
    }
    Ok(base.unwrap_or_else(|| int(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str) -> Expr {
        Expr::Var(name.to_string())
    }

    fn parse(source: &str) -> Expr {
        crate::theory::parse::parse_theory(source)
            .expect("parses")
            .remove(0)
            .body
    }

    #[test]
    fn differentiates_polynomial() {
        let expr = parse("def f(x) = x^2 + 3 * x");
        assert_eq!(
            derivative(&expr, "x").unwrap(),
            parse("def f(x) = 2 * x + 3")
        );
    }

    #[test]
    fn differentiates_product_and_other_variables() {
        // d/dx (x * y) = y
        let expr = parse("def f(x, y) = x * y");
        assert_eq!(derivative(&expr, "x").unwrap(), var("y"));
    }

    #[test]
    fn derivative_of_unrelated_expression_is_zero() {
        assert_eq!(
            derivative(&parse("def f(y) = y + 1"), "x").unwrap(),
            Expr::Int(0)
        );
    }

    #[test]
    fn rejects_division_and_modulo() {
        assert!(derivative(&parse("def f(x) = x / 2"), "x").is_err());
        assert!(derivative(&parse("def f(x) = x % 2"), "x").is_err());
    }

    #[test]
    fn rejects_ite_with_dependent_condition() {
        let expr = parse("def f(x) = ite(x < 0, x, -x)");
        assert!(derivative(&expr, "x").is_err());
        let expr = parse("def f(x, c) = ite(c < 0, x, -x)");
        assert!(derivative(&expr, "x").is_ok());
    }

    #[test]
    fn integrates_exact_polynomial() {
        // ∫ 2*x dx = x^2
        assert_eq!(
            integral(&parse("def f(x) = 2 * x"), "x").unwrap(),
            parse("def f(x) = x^2")
        );
        // ∫ 3*x^2 dx = x^3
        assert_eq!(
            integral(&parse("def f(x) = 3 * x^2"), "x").unwrap(),
            parse("def f(x) = x^3")
        );
        // ∫ 6 dx = 6*x
        assert_eq!(
            integral(&parse("def f() = 6"), "x").unwrap(),
            parse("def f(x) = 6 * x")
        );
    }

    #[test]
    fn integral_rejects_fractional_coefficients() {
        let err = integral(&parse("def f(x) = x"), "x").unwrap_err();
        assert!(err.contains("not divisible"), "{err}");
    }

    #[test]
    fn integral_rejects_symbolic_coefficients() {
        let err = integral(&parse("def f(x, y) = y * x^2"), "x").unwrap_err();
        assert!(err.contains("integer literals"), "{err}");
    }
}
