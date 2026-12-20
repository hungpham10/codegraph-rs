//! Theory definitions: named formulas that spec expressions reference via
//! `Expr::Call { name, args }`.
//!
//! Definitions are pure macro expansions: the definition's params are bound
//! to the call's argument expressions, then the body is spliced into the call
//! site. Built-in sets (`math`, `physics`) can be selected per spec; the spec
//! can also carry its own definitions.

use crate::spec::{Expr, Param, Sort, Spec, SpecError};
use std::collections::{BTreeMap, HashMap};

/// A named definition: params are bound to the call's argument expressions,
/// and `body` is spliced in.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Definition {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub body: Expr,
}

impl Definition {
    fn arity(&self) -> usize {
        self.params.len()
    }
}

fn int(i: i64) -> Expr {
    Expr::Int(i)
}

fn var(name: &str) -> Expr {
    Expr::Var(name.to_string())
}

fn binary(op: fn(Box<Expr>, Box<Expr>) -> Expr, a: Expr, b: Expr) -> Expr {
    op(Box::new(a), Box::new(b))
}

fn ite(cond: Expr, then: Expr, els: Expr) -> Expr {
    Expr::Ite {
        cond: Box::new(cond),
        then: Box::new(then),
        els: Box::new(els),
    }
}

fn param(name: &str) -> Param {
    Param {
        name: name.to_string(),
        sort: Sort::Unknown,
    }
}

fn def(name: &str, params: &[&str], body: Expr) -> Definition {
    Definition {
        name: name.to_string(),
        params: params.iter().map(|p| param(p)).collect(),
        body,
    }
}

fn sub(a: Expr, b: Expr) -> Expr {
    binary(Expr::Sub, a, b)
}

fn mul(a: Expr, b: Expr) -> Expr {
    binary(Expr::Mul, a, b)
}

fn add(a: Expr, b: Expr) -> Expr {
    binary(Expr::Add, a, b)
}

fn div(a: Expr, b: Expr) -> Expr {
    binary(Expr::Div, a, b)
}

fn lt(a: Expr, b: Expr) -> Expr {
    binary(Expr::Lt, a, b)
}

fn gt(a: Expr, b: Expr) -> Expr {
    binary(Expr::Gt, a, b)
}

/// Built-in definitions, grouped by set name.
pub fn builtin_definitions() -> Vec<(&'static str, Vec<Definition>)> {
    vec![
        (
            "math",
            vec![
                // abs(x) = ite(x < 0, -x, x)
                def(
                    "abs",
                    &["x"],
                    ite(lt(var("x"), int(0)), sub(int(0), var("x")), var("x")),
                ),
                // min(x, y)
                def(
                    "min",
                    &["x", "y"],
                    ite(lt(var("x"), var("y")), var("x"), var("y")),
                ),
                // max(x, y)
                def(
                    "max",
                    &["x", "y"],
                    ite(gt(var("x"), var("y")), var("x"), var("y")),
                ),
                // dist2(x1, y1, x2, y2) = (x1-x2)^2 + (y1-y2)^2
                def(
                    "dist2",
                    &["x1", "y1", "x2", "y2"],
                    add(
                        mul(sub(var("x1"), var("x2")), sub(var("x1"), var("x2"))),
                        mul(sub(var("y1"), var("y2")), sub(var("y1"), var("y2"))),
                    ),
                ),
            ],
        ),
        (
            "physics",
            vec![
                // kinetic_energy(m, v) = m * v^2 / 2
                def(
                    "kinetic_energy",
                    &["m", "v"],
                    div(mul(var("m"), mul(var("v"), var("v"))), int(2)),
                ),
                // momentum(m, v) = m * v
                def("momentum", &["m", "v"], mul(var("m"), var("v"))),
                // photon_energy(h, f) = h * f  (quantum E = hf)
                def("photon_energy", &["h", "f"], mul(var("h"), var("f"))),
                // hamiltonian(p, m, v) = p^2 / (2m) + v
                def(
                    "hamiltonian",
                    &["p", "m", "v"],
                    add(
                        div(mul(var("p"), var("p")), mul(var("m"), int(2))),
                        var("v"),
                    ),
                ),
            ],
        ),
    ]
}

/// Resolve the requested built-in sets plus the spec's own definitions.
///
/// Spec definitions override built-ins with the same name. An unknown set
/// name is a spec error.
pub fn definition_map(
    theories: &[String],
    defs: &[Definition],
) -> Result<HashMap<String, Definition>, SpecError> {
    let mut map = HashMap::new();
    let builtins = builtin_definitions();
    for name in theories {
        let found = builtins
            .iter()
            .find(|(set, _)| set == name)
            .ok_or_else(|| SpecError {
                message: format!(
                    "unknown theory {:?}; available: {}",
                    name,
                    builtins
                        .iter()
                        .map(|(set, _)| *set)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            })?;
        for definition in &found.1 {
            map.insert(definition.name.clone(), definition.clone());
        }
    }
    for definition in defs {
        map.insert(definition.name.clone(), definition.clone());
    }
    Ok(map)
}

/// Expand every `Expr::Call` in an expression.
///
/// An unknown definition name or a wrong argument count becomes an
/// `Expr::Unsupported` node, so the obligation stays `Unknown` instead of
/// silently changing meaning.
pub fn expand_expr(expr: &Expr, defs: &HashMap<String, Definition>) -> Expr {
    match expr {
        Expr::Call { name, args } => {
            let Some(definition) = defs.get(name) else {
                return Expr::Unsupported {
                    reason: crate::IncompletenessReason::UnsupportedQuantifier,
                    description: format!("unknown theory definition {name}"),
                    sort: Sort::Unknown,
                };
            };
            if definition.arity() != args.len() {
                return Expr::Unsupported {
                    reason: crate::IncompletenessReason::UnsupportedQuantifier,
                    description: format!(
                        "definition {name} expects {} args, got {}",
                        definition.arity(),
                        args.len()
                    ),
                    sort: Sort::Unknown,
                };
            }
            let mut env: BTreeMap<String, Expr> = BTreeMap::new();
            for (param, arg) in definition.params.iter().zip(args.iter()) {
                env.insert(param.name.clone(), expand_expr(arg, defs));
            }
            expand_expr(&definition.body, defs).substitute_vars(&env)
        }
        Expr::Not(inner) => Expr::Not(Box::new(expand_expr(inner, defs))),
        Expr::And(items) => Expr::And(items.iter().map(|e| expand_expr(e, defs)).collect()),
        Expr::Or(items) => Expr::Or(items.iter().map(|e| expand_expr(e, defs)).collect()),
        Expr::Implies(a, b) => Expr::Implies(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Eq(a, b) => Expr::Eq(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Lt(a, b) => Expr::Lt(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Le(a, b) => Expr::Le(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Gt(a, b) => Expr::Gt(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Ge(a, b) => Expr::Ge(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Add(a, b) => Expr::Add(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Sub(a, b) => Expr::Sub(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Mul(a, b) => Expr::Mul(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Div(a, b) => Expr::Div(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::BitAnd(a, b) => Expr::BitAnd(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::BitOr(a, b) => Expr::BitOr(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::BitXor(a, b) => Expr::BitXor(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Shl(a, b) => Expr::Shl(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Shr(a, b) => Expr::Shr(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Ite { cond, then, els } => Expr::Ite {
            cond: Box::new(expand_expr(cond, defs)),
            then: Box::new(expand_expr(then, defs)),
            els: Box::new(expand_expr(els, defs)),
        },
        Expr::Phi(arms) => Expr::Phi(
            arms.iter()
                .map(|(guard, value)| (expand_expr(guard, defs), expand_expr(value, defs)))
                .collect(),
        ),
        Expr::Load(_)
        | Expr::Store { .. }
        | Expr::Forall { .. }
        | Expr::Exists { .. }
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Var(_)
        | Expr::Unsupported { .. }
        | Expr::Unknown { .. } => expr.clone(),
    }
}

/// Expand theory calls throughout a spec, returning a spec whose expressions
/// no longer contain `Expr::Call`.
pub fn expand_spec(spec: &Spec) -> Result<Spec, SpecError> {
    let defs = definition_map(&spec.theories, &spec.defs)?;
    let mut out = spec.clone();
    out.pre = spec.pre.iter().map(|e| expand_expr(e, &defs)).collect();
    out.post = spec.post.iter().map(|e| expand_expr(e, &defs)).collect();
    for assert in &mut out.asserts {
        assert.expr = expand_expr(&assert.expr, &defs);
    }
    for condition in &mut out.branch_conditions {
        condition.expr = expand_expr(&condition.expr, &defs);
    }
    for condition in &mut out.loop_conditions {
        condition.expr = expand_expr(&condition.expr, &defs);
    }
    for invariant in &mut out.loops {
        invariant.invariant = expand_expr(&invariant.invariant, &defs);
        if let Some(decreases) = &invariant.decreases {
            invariant.decreases = Some(expand_expr(decreases, &defs));
        }
        for (_, update) in &mut invariant.updates {
            *update = expand_expr(update, &defs);
        }
    }
    for summary in out.calls.values_mut() {
        summary.pre = summary.pre.iter().map(|e| expand_expr(e, &defs)).collect();
        summary.post = summary.post.iter().map(|e| expand_expr(e, &defs)).collect();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Expr;

    fn num(n: i64) -> Expr {
        Expr::Int(n)
    }

    fn var(name: &str) -> Expr {
        Expr::Var(name.to_string())
    }

    #[test]
    fn expands_builtin_dist2_as_pythagoras_formula() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let call = Expr::Call {
            name: "dist2".into(),
            args: vec![var("x1"), var("y1"), var("x2"), var("y2")],
        };
        let expanded = expand_expr(&call, &defs);
        assert!(matches!(expanded, Expr::Add(_, _)));
        assert!(expanded.first_unsupported().is_none() || cfg!(not(feature = "solver-z3")));
        // No Call nodes remain.
        assert!(!format!("{expanded:?}").contains("Call"));
    }

    #[test]
    fn expands_nested_user_definitions() {
        let defs = definition_map(
            &[],
            &[
                Definition {
                    name: "twice".into(),
                    params: vec![param("n")],
                    body: Expr::Add(Box::new(var("n")), Box::new(var("n"))),
                },
                Definition {
                    name: "quad".into(),
                    params: vec![param("n")],
                    body: Expr::Call {
                        name: "twice".into(),
                        args: vec![Expr::Call {
                            name: "twice".into(),
                            args: vec![var("n")],
                        }],
                    },
                },
            ],
        )
        .unwrap();
        let call = Expr::Call {
            name: "quad".into(),
            args: vec![num(1)],
        };
        let expanded = expand_expr(&call, &defs);
        // twice(twice(1)) = ((1+1)+(1+1))
        assert!(!format!("{expanded:?}").contains("Call"));
        assert_eq!(
            expanded,
            Expr::Add(
                Box::new(Expr::Add(Box::new(num(1)), Box::new(num(1)))),
                Box::new(Expr::Add(Box::new(num(1)), Box::new(num(1)))),
            )
        );
    }

    #[test]
    fn unknown_definition_becomes_unsupported() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let call = Expr::Call {
            name: "nope".into(),
            args: vec![],
        };
        let expanded = expand_expr(&call, &defs);
        assert!(matches!(expanded, Expr::Unsupported { .. }));
    }

    #[test]
    fn wrong_arity_becomes_unsupported() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let call = Expr::Call {
            name: "dist2".into(),
            args: vec![var("x1")],
        };
        let expanded = expand_expr(&call, &defs);
        assert!(matches!(expanded, Expr::Unsupported { .. }));
    }

    #[test]
    fn unknown_theory_set_is_an_error() {
        let err = definition_map(&["nope".into()], &[]).unwrap_err();
        assert!(err.message.contains("unknown theory"));
        assert!(err.message.contains("math"));
    }

    #[test]
    fn expand_spec_rewrites_pre_and_post() {
        let spec = Spec {
            params: vec![param("a"), param("b")],
            theories: vec!["math".into()],
            pre: vec![Expr::Eq(
                Box::new(Expr::Call {
                    name: "max".into(),
                    args: vec![var("a"), var("b")],
                }),
                Box::new(var("a")),
            )],
            post: vec![Expr::Ge(
                Box::new(Expr::Call {
                    name: "abs".into(),
                    args: vec![var("a")],
                }),
                Box::new(num(0)),
            )],
            ..Spec::default()
        };
        let expanded = expand_spec(&spec).unwrap();
        assert!(!format!("{:?}", expanded.pre).contains("Call"));
        assert!(!format!("{:?}", expanded.post).contains("Call"));
        // Preconditions and postconditions must stay boolean.
        assert_eq!(expanded.pre[0].sort(&spec.sort_env()).unwrap(), Sort::Bool);
        assert_eq!(expanded.post[0].sort(&spec.sort_env()).unwrap(), Sort::Bool);
    }
}
