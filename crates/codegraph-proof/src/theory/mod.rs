//! Theory definitions: named formulas that spec expressions reference via
//! `Expr::Call { name, args }`.
//!
//! Definitions are declarative: the default sets ship as `.theory` files
//! (`theories/math.theory`, `theories/physics.theory`) and are parsed at
//! startup; projects add their own with `[proof] theory_files`. Expansion is
//! a pure macro substitution plus the two symbolic operators
//! `derivative(f, x)` and `integral(f, x)`; no definition is trusted, it is
//! inlined into the obligation.

pub mod lexer;
pub mod parse;

mod calculus;

use crate::spec::{Expr, Param, Sort, Spec, SpecError};
use std::collections::{BTreeMap, HashMap};

pub use calculus::{contains_var, derivative, integral};
pub use parse::{parse_expr, parse_file, parse_theory, TheoryFile};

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

/// An obligation macro: `def Name(params) { invariant …; decreases … }`.
///
/// Unlike [`Definition`], which splices one expression, this produces the pair
/// a loop obligation needs, so a `fn` clause can write
/// `invariant loop(0): BoundedCounter(i, n)` instead of repeating both.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ObligationDef {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub invariant: Expr,
    pub decreases: Expr,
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

const EXPANSION_NODE_BUDGET: usize = 100_000;
const EXPANSION_DEPTH_LIMIT: usize = 128;

fn collect_calls(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Call { name, args } => {
            out.push(name.clone());
            for arg in args {
                collect_calls(arg, out);
            }
        }
        Expr::Not(inner) | Expr::Load(inner) => collect_calls(inner, out),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_calls(item, out);
            }
        }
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
        | Expr::Shr(a, b) => {
            collect_calls(a, out);
            collect_calls(b, out);
        }
        Expr::Ite { cond, then, els } => {
            collect_calls(cond, out);
            collect_calls(then, out);
            collect_calls(els, out);
        }
        Expr::Store { addr, value } => {
            collect_calls(addr, out);
            collect_calls(value, out);
        }
        Expr::Forall { body, .. } | Expr::Exists { body, .. } => collect_calls(body, out),
        Expr::Phi(arms) => {
            for (guard, value) in arms {
                collect_calls(guard, out);
                collect_calls(value, out);
            }
        }
        Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Var(_)
        | Expr::Unsupported { .. }
        | Expr::Unknown { .. } => {}
    }
}

/// Reject direct and indirect definition cycles before any expansion runs.
fn validate_definition_cycles(defs: &HashMap<String, Definition>) -> Result<(), SpecError> {
    fn visit(
        name: &str,
        defs: &HashMap<String, Definition>,
        state: &mut HashMap<String, u8>,
        path: &mut Vec<String>,
    ) -> Result<(), SpecError> {
        match state.get(name).copied().unwrap_or(0) {
            1 => {
                let mut cycle: Vec<String> = path.to_vec();
                cycle.push(name.to_string());
                return Err(SpecError {
                    message: format!("cyclic theory definition: {}", cycle.join(" -> ")),
                });
            }
            2 => return Ok(()),
            _ => {}
        }
        state.insert(name.to_string(), 1);
        path.push(name.to_string());
        let mut calls = Vec::new();
        if let Some(definition) = defs.get(name) {
            collect_calls(&definition.body, &mut calls);
        }
        for call in calls {
            if defs.contains_key(&call) {
                visit(&call, defs, state, path)?;
            }
        }
        path.pop();
        state.insert(name.to_string(), 2);
        Ok(())
    }

    let mut state = HashMap::new();
    let mut path = Vec::new();
    let names: Vec<String> = defs.keys().cloned().collect();
    for name in names {
        visit(&name, defs, &mut state, &mut path)?;
    }
    Ok(())
}

fn expr_size(expr: &Expr) -> usize {
    match expr {
        Expr::Not(inner) | Expr::Load(inner) => 1 + expr_size(inner),
        Expr::And(items) | Expr::Or(items) => 1 + items.iter().map(expr_size).sum::<usize>(),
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
        | Expr::Shr(a, b) => 1 + expr_size(a) + expr_size(b),
        Expr::Ite { cond, then, els } => 1 + expr_size(cond) + expr_size(then) + expr_size(els),
        Expr::Store { addr, value } => 1 + expr_size(addr) + expr_size(value),
        Expr::Forall { body, .. } | Expr::Exists { body, .. } => 1 + expr_size(body),
        Expr::Phi(arms) => {
            1 + arms
                .iter()
                .map(|(guard, value)| expr_size(guard) + expr_size(value))
                .sum::<usize>()
        }
        Expr::Call { args, .. } => 1 + args.iter().map(expr_size).sum::<usize>(),
        Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Var(_)
        | Expr::Unsupported { .. }
        | Expr::Unknown { .. } => 1,
    }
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
    validate_definition_cycles(&map)?;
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

struct Expansion<'a> {
    defs: &'a HashMap<String, Definition>,
    remaining: usize,
    depth: usize,
}

/// Expand every `Expr::Call` in an expression.
///
/// Arguments are expanded before substitution, so calls nest in either
/// position. The definition body is substituted before nested calls expand, so
/// an outer parameter cannot capture a free variable introduced by another
/// definition. Expansion is bounded by node budget and nesting depth; an
/// unknown definition, wrong arity, budget overflow, or failed calculus
/// rewrite becomes an `Expr::Unsupported` node, so the obligation stays
/// `Unknown` instead of silently changing meaning.
pub fn expand_expr(expr: &Expr, defs: &HashMap<String, Definition>) -> Expr {
    let mut ctx = Expansion {
        defs,
        remaining: EXPANSION_NODE_BUDGET,
        depth: 0,
    };
    expand_inner(expr, &mut ctx)
}

fn expand_inner(expr: &Expr, ctx: &mut Expansion<'_>) -> Expr {
    if ctx.remaining == 0 {
        return unsupported(format!(
            "theory expansion exceeded {EXPANSION_NODE_BUDGET} nodes"
        ));
    }
    ctx.remaining -= 1;
    if ctx.depth > EXPANSION_DEPTH_LIMIT {
        return unsupported(format!(
            "theory expansion exceeded nesting depth {EXPANSION_DEPTH_LIMIT}"
        ));
    }
    match expr {
        Expr::Call { name, args } => {
            let expanded_args: Vec<Expr> = args.iter().map(|arg| expand_inner(arg, ctx)).collect();
            if let Some(meta) = meta_operator(name, &expanded_args) {
                return meta;
            }
            // An argument that failed to expand stays a failure even when the
            // definition body never references that parameter.
            if let Some(feature) = expanded_args
                .iter()
                .find_map(|arg| arg.first_explicit_unsupported())
            {
                return Expr::Unsupported {
                    reason: feature.reason,
                    description: feature.description,
                    sort: Sort::Unknown,
                };
            }
            let Some(definition) = ctx.defs.get(name).cloned() else {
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
            let substituted = definition.body.substitute_vars(&env);
            if expr_size(&substituted) > ctx.remaining {
                return unsupported(format!(
                    "theory expansion exceeded {EXPANSION_NODE_BUDGET} nodes"
                ));
            }
            ctx.depth += 1;
            let expanded = expand_inner(&substituted, ctx);
            ctx.depth -= 1;
            expanded
        }
        Expr::Not(inner) => Expr::Not(Box::new(expand_inner(inner, ctx))),
        Expr::And(items) => Expr::And(items.iter().map(|e| expand_inner(e, ctx)).collect()),
        Expr::Or(items) => Expr::Or(items.iter().map(|e| expand_inner(e, ctx)).collect()),
        Expr::Implies(a, b) => Expr::Implies(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Eq(a, b) => Expr::Eq(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Lt(a, b) => Expr::Lt(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Le(a, b) => Expr::Le(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Gt(a, b) => Expr::Gt(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Ge(a, b) => Expr::Ge(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Add(a, b) => Expr::Add(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Sub(a, b) => Expr::Sub(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Mul(a, b) => Expr::Mul(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Div(a, b) => Expr::Div(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Mod(a, b) => Expr::Mod(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Pow(a, b) => Expr::Pow(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::BitAnd(a, b) => Expr::BitAnd(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::BitOr(a, b) => Expr::BitOr(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::BitXor(a, b) => Expr::BitXor(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Shl(a, b) => Expr::Shl(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Shr(a, b) => Expr::Shr(
            Box::new(expand_inner(a, ctx)),
            Box::new(expand_inner(b, ctx)),
        ),
        Expr::Ite { cond, then, els } => Expr::Ite {
            cond: Box::new(expand_inner(cond, ctx)),
            then: Box::new(expand_inner(then, ctx)),
            els: Box::new(expand_inner(els, ctx)),
        },
        Expr::Phi(arms) => Expr::Phi(
            arms.iter()
                .map(|(guard, value)| (expand_inner(guard, ctx), expand_inner(value, ctx)))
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
    fn rejects_cyclic_definitions_before_expansion() {
        let err = definition_map(
            &[],
            &[Definition {
                name: "f".into(),
                params: vec![],
                body: call("f", vec![]),
            }],
        )
        .unwrap_err();
        assert!(
            err.message.contains("cyclic theory definition"),
            "{}",
            err.message
        );

        // Indirect cycle: a -> b -> a.
        let err = definition_map(
            &[],
            &[
                Definition {
                    name: "a".into(),
                    params: vec![],
                    body: call("b", vec![]),
                },
                Definition {
                    name: "b".into(),
                    params: vec![],
                    body: call("a", vec![]),
                },
            ],
        )
        .unwrap_err();
        assert!(
            err.message.contains("cyclic theory definition"),
            "{}",
            err.message
        );
    }

    #[test]
    fn expansion_stops_on_cyclic_map_built_outside_definition_map() {
        // Runtime guard for maps not produced by `definition_map`.
        let mut map = HashMap::new();
        map.insert(
            "f".to_string(),
            Definition {
                name: "f".into(),
                params: vec![],
                body: call("f", vec![]),
            },
        );
        let expanded = expand_expr(&call("f", vec![]), &map);
        match expanded {
            Expr::Unsupported { description, .. } => {
                assert!(description.contains("nesting depth"), "{description}");
            }
            other => panic!("expected unsupported, got {other:?}"),
        }
    }

    #[test]
    fn expansion_does_not_capture_free_variables() {
        // inner(y) = (y == x); outer(x) = inner(0)
        // outer(1) must stay (0 == x): `x` is the spec variable, not outer's param.
        let defs = definition_map(
            &[],
            &[
                Definition {
                    name: "inner".into(),
                    params: vec![Param {
                        name: "y".into(),
                        sort: Sort::Unknown,
                    }],
                    body: Expr::Eq(Box::new(var("y")), Box::new(var("x"))),
                },
                Definition {
                    name: "outer".into(),
                    params: vec![Param {
                        name: "x".into(),
                        sort: Sort::Unknown,
                    }],
                    body: call("inner", vec![num(0)]),
                },
            ],
        )
        .unwrap();
        let expanded = expand_expr(&call("outer", vec![num(1)]), &defs);
        assert_eq!(expanded, Expr::Eq(Box::new(num(0)), Box::new(var("x"))));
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
