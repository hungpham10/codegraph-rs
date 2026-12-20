//! Theory definitions: named formulas that spec expressions reference via
//! `Expr::Call { name, args }`.
//!
//! Definitions are declarative: the default sets ship as `.theory` files
//! (`theories/math.theory`, `theories/physics.theory`) and are parsed at
//! startup; projects add their own with `[proof] theory_files`. Expansion is
//! a pure macro substitution plus the two symbolic operators
//! `derivative(f, x)` and `integral(f, x)`; no definition is trusted, it is
//! inlined into the obligation.

pub mod parse;

mod calculus;

use crate::spec::{Expr, Param, Sort, Spec, SpecError};
use std::collections::{BTreeMap, HashMap};

pub use calculus::{contains_var, derivative, integral};
pub use parse::parse_theory;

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

const MATH_THEORY: &str = include_str!("../../theories/math.theory");
const PHYSICS_THEORY: &str = include_str!("../../theories/physics.theory");

/// Built-in theory sources, grouped by set name.
pub fn builtin_sources() -> Vec<(&'static str, &'static str)> {
    vec![("math", MATH_THEORY), ("physics", PHYSICS_THEORY)]
}

/// Parse the built-in sets.
pub fn builtin_sets() -> Result<Vec<(&'static str, Vec<Definition>)>, SpecError> {
    builtin_sources()
        .into_iter()
        .map(|(name, source)| {
            let defs = parse_theory(source).map_err(|err| SpecError {
                message: format!("built-in theory {name}: {}", err.message),
            })?;
            Ok((name, defs))
        })
        .collect()
}

/// Resolve the requested sets plus the spec's own definitions.
///
/// Spec definitions override sets with the same name. An unknown set name is a
/// spec error.
pub fn definition_map(
    theories: &[String],
    defs: &[Definition],
) -> Result<HashMap<String, Definition>, SpecError> {
    let builtins = builtin_sets()?;
    let mut map = HashMap::new();
    for name in theories {
        let Some((_, set)) = builtins.iter().find(|(set, _)| set == name) else {
            let available = builtins
                .iter()
                .map(|(set, _)| *set)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(SpecError {
                message: format!(
                    "unknown theory {name:?}; available built-in sets: {available}. \
                     Custom definitions come from [proof] theory_defs or [proof] theory_files"
                ),
            });
        };
        for definition in set {
            map.insert(definition.name.clone(), definition.clone());
        }
    }
    for definition in defs {
        map.insert(definition.name.clone(), definition.clone());
    }
    Ok(map)
}

fn unsupported(description: String) -> Expr {
    Expr::Unsupported {
        reason: crate::IncompletenessReason::UnsupportedArithmetic,
        description,
        sort: Sort::Unknown,
    }
}

type Transform = fn(&Expr, &str) -> Result<Expr, String>;

fn meta_operator(name: &str, args: &[Expr]) -> Option<Expr> {
    let (arity, transform): (usize, Transform) = match name {
        "derivative" => (2, calculus::derivative),
        "integral" => (2, calculus::integral),
        _ => return None,
    };
    if args.len() != arity {
        return Some(unsupported(format!(
            "{name} expects {arity} arguments (expression, variable), got {}",
            args.len()
        )));
    }
    let Expr::Var(variable) = &args[1] else {
        return Some(unsupported(format!(
            "{name}: the second argument must be a variable name"
        )));
    };
    Some(match transform(&args[0], variable) {
        Ok(expanded) => expanded,
        Err(message) => unsupported(message),
    })
}

/// Expand every `Expr::Call` in an expression.
///
/// Arguments are expanded before substitution, so calls nest in either
/// position. An unknown definition name or a wrong argument count becomes an
/// `Expr::Unsupported` node, so the obligation stays `Unknown` instead of
/// silently changing meaning.
pub fn expand_expr(expr: &Expr, defs: &HashMap<String, Definition>) -> Expr {
    match expr {
        Expr::Call { name, args } => {
            let expanded_args: Vec<Expr> = args.iter().map(|arg| expand_expr(arg, defs)).collect();
            if let Some(meta) = meta_operator(name, &expanded_args) {
                return meta;
            }
            let Some(definition) = defs.get(name) else {
                return unsupported(format!("unknown theory definition {name}"));
            };
            if definition.arity() != expanded_args.len() {
                return unsupported(format!(
                    "definition {name} expects {} args, got {}",
                    definition.arity(),
                    expanded_args.len()
                ));
            }
            let mut env: BTreeMap<String, Expr> = BTreeMap::new();
            for (param, arg) in definition.params.iter().zip(expanded_args.iter()) {
                env.insert(param.name.clone(), arg.clone());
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
        Expr::Mod(a, b) => Expr::Mod(
            Box::new(expand_expr(a, defs)),
            Box::new(expand_expr(b, defs)),
        ),
        Expr::Pow(a, b) => Expr::Pow(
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

    fn call(name: &str, args: Vec<Expr>) -> Expr {
        Expr::Call {
            name: name.into(),
            args,
        }
    }

    #[test]
    fn builtin_theory_files_parse() {
        let sets = builtin_sets().expect("embedded theories parse");
        assert_eq!(sets.len(), 2);
        assert!(sets[0].1.iter().any(|d| d.name == "dist2"));
        assert!(sets[1].1.iter().any(|d| d.name == "photon_energy"));
    }

    #[test]
    fn expands_builtin_dist2_as_pythagoras_formula() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let expanded = expand_expr(
            &call("dist2", vec![var("x1"), var("y1"), var("x2"), var("y2")]),
            &defs,
        );
        assert!(!format!("{expanded:?}").contains("Call"));
        assert!(matches!(expanded, Expr::Add(_, _)));
    }

    #[test]
    fn expands_nested_user_definitions() {
        let defs = definition_map(
            &[],
            &[
                Definition {
                    name: "twice".into(),
                    params: vec![Param {
                        name: "n".into(),
                        sort: Sort::Unknown,
                    }],
                    body: Expr::Add(Box::new(var("n")), Box::new(var("n"))),
                },
                Definition {
                    name: "quad".into(),
                    params: vec![Param {
                        name: "n".into(),
                        sort: Sort::Unknown,
                    }],
                    body: call("twice", vec![call("twice", vec![var("n")])]),
                },
            ],
        )
        .unwrap();
        let expanded = expand_expr(&call("quad", vec![num(1)]), &defs);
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
    fn expands_calls_in_arguments() {
        let defs = definition_map(
            &[],
            &[Definition {
                name: "double".into(),
                params: vec![Param {
                    name: "n".into(),
                    sort: Sort::Unknown,
                }],
                body: Expr::Add(Box::new(var("n")), Box::new(var("n"))),
            }],
        )
        .unwrap();
        let expanded = expand_expr(&call("double", vec![call("double", vec![var("x")])]), &defs);
        assert!(!format!("{expanded:?}").contains("Call"));
    }

    #[test]
    fn unknown_definition_becomes_unsupported() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let expanded = expand_expr(&call("nope", vec![]), &defs);
        assert!(matches!(expanded, Expr::Unsupported { .. }));
    }

    #[test]
    fn wrong_arity_becomes_unsupported() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let expanded = expand_expr(&call("dist2", vec![var("x1")]), &defs);
        assert!(matches!(expanded, Expr::Unsupported { .. }));
    }

    #[test]
    fn unknown_theory_set_is_an_error() {
        let err = definition_map(&["nope".into()], &[]).unwrap_err();
        assert!(err.message.contains("unknown theory"));
        assert!(err.message.contains("math"));
    }

    #[test]
    fn derivative_call_expands_to_polynomial() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let expr = call(
            "derivative",
            vec![
                Expr::Add(
                    Box::new(Expr::Pow(Box::new(var("x")), Box::new(num(2)))),
                    Box::new(Expr::Mul(Box::new(num(3)), Box::new(var("x")))),
                ),
                var("x"),
            ],
        );
        let expanded = expand_expr(&expr, &defs);
        assert_eq!(
            expanded,
            Expr::Add(
                Box::new(Expr::Mul(Box::new(num(2)), Box::new(var("x")))),
                Box::new(num(3))
            )
        );
    }

    #[test]
    fn derivative_of_defined_product_uses_product_rule() {
        // f(x) = x^2, g(x) = 3*x; derivative(f(x) * g(x), x) expands the
        // definitions first and then applies the product rule, with no
        // derivative declarations for f or g.
        let defs = definition_map(
            &["math".into()],
            &[
                Definition {
                    name: "f".into(),
                    params: vec![Param {
                        name: "x".into(),
                        sort: Sort::Unknown,
                    }],
                    body: Expr::Pow(Box::new(var("x")), Box::new(num(2))),
                },
                Definition {
                    name: "g".into(),
                    params: vec![Param {
                        name: "x".into(),
                        sort: Sort::Unknown,
                    }],
                    body: Expr::Mul(Box::new(num(3)), Box::new(var("x"))),
                },
            ],
        )
        .unwrap();
        let expr = call(
            "derivative",
            vec![
                Expr::Mul(
                    Box::new(call("f", vec![var("x")])),
                    Box::new(call("g", vec![var("x")])),
                ),
                var("x"),
            ],
        );
        let expanded = expand_expr(&expr, &defs);
        assert!(!format!("{expanded:?}").contains("Call"), "{expanded:?}");
        // Product rule result: (2*x)*(3*x) + (x^2)*3.
        assert!(matches!(expanded, Expr::Add(_, _)), "{expanded:?}");
        assert_eq!(
            expanded
                .sort(&BTreeMap::from([("x".to_string(), Sort::Int(64))]))
                .unwrap(),
            Sort::Int(64)
        );
    }

    #[test]
    fn parsed_theory_derivative_through_definition() {
        // Mirrors the documented example:
        // def slope_of_square(x) = derivative(x^2, x)
        let defs = parse_theory("def slope_of_square(x) = derivative(x^2, x)").unwrap();
        let map = definition_map(&[], &defs).unwrap();
        let expanded = expand_expr(&call("slope_of_square", vec![var("x")]), &map);
        assert_eq!(expanded, Expr::Mul(Box::new(num(2)), Box::new(var("x"))));
    }

    #[test]
    fn unsupported_integral_becomes_unsupported_node() {
        let defs = definition_map(&["math".into()], &[]).unwrap();
        let expanded = expand_expr(&call("integral", vec![var("x"), var("x")]), &defs);
        match expanded {
            Expr::Unsupported { description, .. } => {
                assert!(description.contains("not divisible"), "{description}");
            }
            other => panic!("expected unsupported, got {other:?}"),
        }
    }

    #[test]
    fn expand_spec_rewrites_pre_and_post() {
        let spec = Spec {
            params: vec![Param {
                name: "a".into(),
                sort: Sort::Unknown,
            }],
            theories: vec!["math".into()],
            pre: vec![Expr::Eq(
                Box::new(call("max", vec![var("a"), num(0)])),
                Box::new(var("a")),
            )],
            post: vec![Expr::Ge(
                Box::new(call("abs", vec![var("a")])),
                Box::new(num(0)),
            )],
            ..Spec::default()
        };
        let expanded = expand_spec(&spec).unwrap();
        assert!(!format!("{:?}", expanded.pre).contains("Call"));
        assert!(!format!("{:?}", expanded.post).contains("Call"));
        assert_eq!(expanded.pre[0].sort(&spec.sort_env()).unwrap(), Sort::Bool);
        assert_eq!(expanded.post[0].sort(&spec.sort_env()).unwrap(), Sort::Bool);
    }
}
