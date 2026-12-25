//! Contracts on indexed symbols: `fn name { requires …; invariant loop(N): … }`.
//!
//! A contract is data, not a program. It lowers to [`Spec`], which is the shape
//! the proof engine already consumes, so nothing is compiled or re-implemented.
//! The surface syntax lives in `theory/grammar.lalrpop`; this module owns the lowering
//! and the two constructs the engine cannot check yet (`old`, `result`), which
//! are rejected here instead of silently producing a wrong verdict.

use std::collections::BTreeMap;

use codegraph_core::{BranchLabel, MARKER_LOOP};

use crate::spec::{Expr, LocatedExpr, LoopInvariant, Param, Sort, Spec, SpecError};
use crate::theory::ObligationDef;
use crate::AssumptionSource;

/// A loop-indexed clause: `invariant loop(0): i >= 0`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopClause {
    /// The Nth `LOOP` marker in the symbol's chain, in order of appearance.
    pub index: u32,
    pub expr: Expr,
}

/// Summary of a contract's clause-level facts, used by the `proof.vacuous_spec`
/// lint rule to reject weak contracts (empty, `true`-only, tautological) without
/// needing Z3.
#[derive(Debug, Clone, PartialEq)]
pub struct ContractSummary {
    pub clauses: usize,
    pub requires: usize,
    pub ensures: usize,
    pub invariants: usize,
    /// `true` when there are 0 clauses or every clause is a syntactic `true`.
    pub all_true: bool,
    /// `true` when any clause is a syntactic tautology (`x == x`, `a || !a`, …).
    pub tautology: bool,
    /// `true` when a `requires` is syntactically contradictory (`false`, `x && !x`).
    pub contradictory_requires: bool,
    /// `true` when any clause mentions a variable.
    pub mentions_var: bool,
    /// Contract is coverage-only; vacuity/proof checks skip it.
    pub coverage_only: bool,
}

/// Analyse clause-level facts without Z3. Syntactic checks only: complex
/// expressions are treated as "not obviously vacuous".
pub fn summarize(contract: &Contract) -> ContractSummary {
    let clauses = contract.requires.len()
        + contract.ensures.len()
        + contract.invariants.len()
        + contract.decreases.len();

    let all_true = clauses > 0
        && contract
            .requires
            .iter()
            .all(|e| matches!(e, Expr::Bool(true)))
        && contract
            .ensures
            .iter()
            .all(|e| matches!(e, Expr::Bool(true)))
        && contract
            .invariants
            .iter()
            .all(|c| matches!(&c.expr, Expr::Bool(true)))
        && contract
            .decreases
            .iter()
            .all(|c| matches!(&c.expr, Expr::Bool(true)));

    let tautology = contract.requires.iter().any(is_syntactic_tautology)
        || contract.ensures.iter().any(is_syntactic_tautology)
        || contract
            .invariants
            .iter()
            .any(|c| is_syntactic_tautology(&c.expr));

    let contradictory_requires = contract.requires.iter().any(is_syntactic_contradiction);

    let mentions_var = contract.requires.iter().any(expr_has_var)
        || contract.ensures.iter().any(expr_has_var)
        || contract.invariants.iter().any(|c| expr_has_var(&c.expr))
        || contract.decreases.iter().any(|c| expr_has_var(&c.expr));

    ContractSummary {
        clauses,
        requires: contract.requires.len(),
        ensures: contract.ensures.len(),
        invariants: contract.invariants.len(),
        all_true,
        tautology,
        contradictory_requires,
        mentions_var,
        coverage_only: contract.coverage_only,
    }
}

/// True when the expression contains a `Var`/`Call` whose name is not a
/// built-in literal. Used to distinguish coverage-only contracts (no inputs)
/// from contracts that could constrain something.
fn expr_has_var(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_) => true,
        Expr::Call { args, .. } => args.iter().any(expr_has_var),
        Expr::Not(a) | Expr::Load(a) => expr_has_var(a),
        Expr::And(items) | Expr::Or(items) => items.iter().any(expr_has_var),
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
        | Expr::Shr(a, b) => expr_has_var(a) || expr_has_var(b),
        Expr::Ite { cond, then, els } => {
            expr_has_var(cond) || expr_has_var(then) || expr_has_var(els)
        }
        Expr::Store { addr, value } => expr_has_var(addr) || expr_has_var(value),
        Expr::Forall { body, .. } | Expr::Exists { body, .. } => expr_has_var(body),
        _ => false,
    }
}

/// Syntactic tautologies the lint rule can reject without Z3.
fn is_syntactic_tautology(expr: &Expr) -> bool {
    match expr {
        Expr::Bool(true) => true,
        Expr::Eq(a, b) | Expr::Le(a, b) | Expr::Ge(a, b) => *a == *b,
        Expr::Implies(a, b) => *a == *b,
        Expr::Or(items) => items
            .iter()
            .any(|e| matches!(e, Expr::Not(inner) if items.iter().any(|other| *other == **inner))),
        Expr::Not(inner) => matches!(inner.as_ref(), Expr::Bool(false)),
        _ => false,
    }
}

/// Syntactic contradictions the lint rule can reject without Z3.
fn is_syntactic_contradiction(expr: &Expr) -> bool {
    match expr {
        Expr::Bool(false) => true,
        Expr::Not(inner) => matches!(inner.as_ref(), Expr::Bool(true)),
        Expr::And(items) => items
            .iter()
            .any(|e| matches!(e, Expr::Not(inner) if items.iter().any(|other| *other == **inner))),
        _ => false,
    }
}

/// Định danh contract: tên hàm + (tùy chọn) module/owner path + signature key.
///
/// Ví dụ: `codegraph_lint::rhai::SpecDecls::load` hoặc
/// `"crates/codegraph-sboxes/src/codegen.rs"::Codegen::new as "(GraphIndex,&[u64],&SboxConfig)(Result<(),SboxConfigError>)"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContractTarget {
    /// File anchor tuỳ chọn (tuyệt đối hoặc repo-relative).
    pub file: Option<String>,
    /// Thành phần path: `["codegraph_lint", "rhai", "SpecDecls", "load"]`.
    pub path: Vec<String>,
}

impl ContractTarget {
    /// Tên cuối cùng của path — khớp với `Symbol.name`.
    pub fn name(&self) -> &str {
        self.path.last().map(|s| s.as_str()).unwrap_or("")
    }
}

/// A function contract, anchored to a symbol by target-defined identity.
#[derive(Debug, Clone, PartialEq)]
pub struct Contract {
    pub target: ContractTarget,
    pub signature: Option<String>,
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    pub invariants: Vec<LoopClause>,
    pub decreases: Vec<LoopClause>,
    /// Contract is coverage-only: the function has no expressible clause
    /// (zero-arg/self-only, or the engine lacks `result`/state modelling).
    /// Vacuity and proof checks skip it; coverage still counts it.
    pub coverage_only: bool,
}

/// Lower a contract against a function's chain.
///
/// `chain` is `FlowResult.chain`; `branch_labels` supplies the loop guard text
/// so the author does not restate the `while` condition; `params` are the
/// function's parameters, resolved from the index.
pub fn lower_contract(
    contract: &Contract,
    chain: &[u64],
    branch_labels: &[BranchLabel],
    params: &[Param],
    obligations: &[ObligationDef],
) -> Result<Spec, SpecError> {
    let loops = loop_positions(chain);

    let mut spec = Spec {
        params: params.to_vec(),
        ..Spec::default()
    };

    for expr in &contract.requires {
        reject_unimplemented(expr, "requires")?;
        spec.pre.push(expr.clone());
    }
    for expr in &contract.ensures {
        reject_unimplemented(expr, "ensures")?;
        reject_result(expr)?;
        spec.post.push(expr.clone());
    }

    for clause in &contract.invariants {
        let at = resolve_loop(clause.index, &loops)?;
        let (invariant, decreases) = expand_obligation(&clause.expr, obligations)?;
        spec.loops.push(LoopInvariant {
            at,
            invariant,
            decreases,
            modified: Vec::new(),
            updates: Vec::new(),
        });
    }

    for clause in &contract.decreases {
        let at = resolve_loop(clause.index, &loops)?;
        let expr = expand_expression(&clause.expr, obligations)?;
        match spec.loops.iter_mut().find(|l| l.at == at) {
            Some(entry) => entry.decreases = Some(expr),
            // A `decreases` without an `invariant` still needs an entry; the
            // engine treats the missing invariant as unsupported, which is the
            // same verdict the author would get by omitting the clause.
            None => spec.loops.push(LoopInvariant {
                at,
                invariant: Expr::Bool(true),
                decreases: Some(expr),
                modified: Vec::new(),
                updates: Vec::new(),
            }),
        }
    }

    for entry in &spec.loops {
        spec.loop_conditions.push(LocatedExpr {
            at: entry.at,
            expr: guard_at(entry.at, branch_labels)?,
            source: AssumptionSource::GraphFact,
        });
    }

    Ok(spec)
}

/// Chain positions of every `LOOP` marker, in order of appearance.
fn loop_positions(chain: &[u64]) -> Vec<u32> {
    chain
        .iter()
        .enumerate()
        .filter(|(_, &token)| token == MARKER_LOOP)
        .map(|(pos, _)| pos as u32)
        .collect()
}

fn resolve_loop(index: u32, positions: &[u32]) -> Result<u32, SpecError> {
    positions
        .get(index as usize)
        .copied()
        .ok_or_else(|| SpecError {
            message: format!(
                "loop[{index}] does not exist: the function chain has {} loop(s)",
                positions.len()
            ),
        })
}

/// The loop guard, taken from the extractor's branch label at `at` and parsed
/// as an expression. Unparseable guards are an error: silently substituting
/// `true` would prove an invariant that does not hold on entry.
fn guard_at(at: u32, labels: &[BranchLabel]) -> Result<Expr, SpecError> {
    let label = labels
        .iter()
        .find(|l| l.position == at as usize)
        .map(|l| l.label.trim())
        .filter(|l| !l.is_empty());

    let Some(text) = label else {
        // No label recorded for this marker: the engine reports NoPredicate,
        // which is the honest verdict.
        return Ok(Expr::Unknown { sort: Sort::Bool });
    };

    crate::theory::parse_expr(text).map_err(|err| SpecError {
        message: format!(
            "loop guard {text:?} at chain position {at} is not a theory expression: {}",
            err.message
        ),
    })
}

/// Expand an obligation macro (`invariant` + `decreases`) or, for a plain
/// expression, a pair with no measure.
fn expand_obligation(
    expr: &Expr,
    obligations: &[ObligationDef],
) -> Result<(Expr, Option<Expr>), SpecError> {
    let Expr::Call { name, args } = expr else {
        return Ok((expr.clone(), None));
    };
    let Some(macro_def) = obligations.iter().find(|o| &o.name == name) else {
        // An expression theory call, not an obligation macro.
        return Ok((expr.clone(), None));
    };
    let bindings = bind(macro_def, args)?;
    Ok((
        macro_def.invariant.substitute_vars(&bindings),
        Some(macro_def.decreases.substitute_vars(&bindings)),
    ))
}

/// Expand an expression-theory call at a `decreases` site.
fn expand_expression(expr: &Expr, obligations: &[ObligationDef]) -> Result<Expr, SpecError> {
    let Expr::Call { name, args } = expr else {
        return Ok(expr.clone());
    };
    let Some(macro_def) = obligations.iter().find(|o| &o.name == name) else {
        return Ok(expr.clone());
    };
    let bindings = bind(macro_def, args)?;
    Ok(macro_def.decreases.substitute_vars(&bindings))
}

fn bind(macro_def: &ObligationDef, args: &[Expr]) -> Result<BTreeMap<String, Expr>, SpecError> {
    if macro_def.params.len() != args.len() {
        return Err(SpecError {
            message: format!(
                "theory `{}` expects {} argument(s), got {}",
                macro_def.name,
                macro_def.params.len(),
                args.len()
            ),
        });
    }
    Ok(macro_def
        .params
        .iter()
        .zip(args)
        .map(|(p, a)| (p.name.clone(), a.clone()))
        .collect())
}

/// `old(…)` has no pre-state snapshot in the proof stack. Reject it rather than
/// leaving an unbound variable that the solver would refute.
fn reject_unimplemented(expr: &Expr, clause: &str) -> Result<(), SpecError> {
    for_each_call(expr, &mut |name| {
        if name == "old" {
            return Err(SpecError {
                message: format!(
                    "`old(…)` is not implemented, so it cannot be used in `{clause}` yet \
                     (see docs/spec-language-design.md §5)"
                ),
            });
        }
        Ok(())
    })
}

/// The post-state environment has no return-value binding, so `result` would be
/// a free variable and the goal would be refuted with a bogus counterexample.
fn reject_result(expr: &Expr) -> Result<(), SpecError> {
    for_each_var(expr, &mut |name| {
        if name == "result" {
            return Err(SpecError {
                message: "`result` is not bound in `ensures` yet: the index does not record \
                          return values (see docs/spec-language-design.md §5)"
                    .to_string(),
            });
        }
        Ok(())
    })
}

fn for_each_call(
    expr: &Expr,
    f: &mut impl FnMut(&str) -> Result<(), SpecError>,
) -> Result<(), SpecError> {
    match expr {
        Expr::Call { name, args } => {
            f(name)?;
            for arg in args {
                for_each_call(arg, f)?;
            }
            Ok(())
        }
        _ => for_each_child(expr, &mut |child| for_each_call(child, f)),
    }
}

fn for_each_var(
    expr: &Expr,
    f: &mut impl FnMut(&str) -> Result<(), SpecError>,
) -> Result<(), SpecError> {
    match expr {
        Expr::Var(name) => f(name),
        _ => for_each_child(expr, &mut |child| for_each_var(child, f)),
    }
}

fn for_each_child(
    expr: &Expr,
    f: &mut impl FnMut(&Expr) -> Result<(), SpecError>,
) -> Result<(), SpecError> {
    match expr {
        Expr::Not(a) | Expr::Load(a) => f(a),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                f(item)?;
            }
            Ok(())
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
            f(a)?;
            f(b)
        }
        Expr::Ite { cond, then, els } => {
            f(cond)?;
            f(then)?;
            f(els)
        }
        Expr::Store { addr, value } => {
            f(addr)?;
            f(value)
        }
        Expr::Forall { body, .. } | Expr::Exists { body, .. } => f(body),
        Expr::Call { args, .. } => {
            for arg in args {
                f(arg)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::{MARKER_IF_TRUE, MARKER_LOOP_BACK};

    fn contract(source: &str) -> Contract {
        let file = crate::theory::parse::parse_file(source).expect("parses");
        file.contracts.into_iter().next().expect("one contract")
    }

    fn obligations(source: &str) -> Vec<ObligationDef> {
        crate::theory::parse::parse_file(source)
            .expect("parses")
            .obligations
    }

    fn params(names: &[&str]) -> Vec<Param> {
        names
            .iter()
            .map(|n| Param {
                name: (*n).to_string(),
                sort: Sort::Unknown,
            })
            .collect()
    }

    /// A chain with two loops, separated by other markers.
    fn chain() -> Vec<u64> {
        vec![
            MARKER_LOOP,
            MARKER_IF_TRUE,
            MARKER_LOOP_BACK,
            MARKER_LOOP,
            MARKER_LOOP_BACK,
        ]
    }

    fn labels() -> Vec<BranchLabel> {
        vec![
            BranchLabel {
                position: 0,
                label: "i < n".to_string(),
            },
            BranchLabel {
                position: 3,
                label: "j > 0".to_string(),
            },
        ]
    }

    #[test]
    fn maps_loop_index_to_nth_loop_position() {
        let c = contract("fn f { invariant loop(1): j >= 0; }");
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap();
        assert_eq!(spec.loops.len(), 1);
        assert_eq!(spec.loops[0].at, 3, "loop(1) is the second LOOP marker");
    }

    #[test]
    fn takes_the_loop_guard_from_branch_labels() {
        let c = contract("fn f { invariant loop(0): i >= 0; }");
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap();
        // parse_expr("i < n") -> Lt(Var(i), Var(n))
        assert!(matches!(spec.loop_conditions[0].expr, Expr::Lt(_, _)));
        assert!(matches!(
            spec.loop_conditions[0].source,
            AssumptionSource::GraphFact
        ));
    }

    #[test]
    fn missing_branch_label_stays_unknown_not_true() {
        let c = contract("fn f { invariant loop(0): i >= 0; }");
        let spec = lower_contract(&c, &chain(), &[], &params(&["n"]), &[]).unwrap();
        assert!(
            matches!(spec.loop_conditions[0].expr, Expr::Unknown { .. }),
            "a missing guard must not be assumed true"
        );
    }

    #[test]
    fn rejects_loop_index_beyond_chain() {
        let c = contract("fn f { invariant loop(2): i >= 0; }");
        let err = lower_contract(&c, &chain(), &labels(), &params(&[]), &[]).unwrap_err();
        assert!(
            err.message.contains("loop[2] does not exist"),
            "{}",
            err.message
        );
    }

    #[test]
    fn expands_obligation_macro_into_invariant_and_decreases() {
        let c = contract("fn f { invariant loop(0): BoundedCounter(i, n); }");
        let defs = obligations(
            "def BoundedCounter(var, bound) { invariant var <= bound; decreases bound - var; }",
        );
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["i", "n"]), &defs).unwrap();
        // invariant: i <= n
        match &spec.loops[0].invariant {
            Expr::Le(left, right) => {
                assert_eq!(**left, Expr::Var("i".into()));
                assert_eq!(**right, Expr::Var("n".into()));
            }
            other => panic!("unexpected invariant: {other:?}"),
        }
        // decreases: n - i
        assert!(matches!(spec.loops[0].decreases, Some(Expr::Sub(_, _))));
    }

    #[test]
    fn macro_arity_mismatch_is_an_error() {
        let c = contract("fn f { invariant loop(0): BoundedCounter(i); }");
        let defs = obligations(
            "def BoundedCounter(var, bound) { invariant var <= bound; decreases bound - var; }",
        );
        let err = lower_contract(&c, &chain(), &labels(), &params(&[]), &defs).unwrap_err();
        assert!(
            err.message.contains("expects 2 argument(s)"),
            "{}",
            err.message
        );
    }

    #[test]
    fn plain_expression_invariant_has_no_decreases() {
        let c = contract("fn f { invariant loop(0): i <= n; }");
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["i", "n"]), &[]).unwrap();
        assert!(spec.loops[0].decreases.is_none());
    }

    #[test]
    fn decreases_clause_attaches_to_the_same_loop() {
        let c = contract("fn f { decreases loop(1): j; }");
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["j"]), &[]).unwrap();
        let entry = spec.loops.iter().find(|l| l.at == 3).expect("loop entry");
        assert_eq!(entry.decreases, Some(Expr::Var("j".into())));
    }

    #[test]
    fn requires_and_ensures_lower_to_pre_and_post() {
        let c = contract("fn f { requires n > 0; ensures n >= 1; }");
        let spec = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap();
        assert_eq!(spec.pre.len(), 1);
        assert_eq!(spec.post.len(), 1);
        assert_eq!(spec.params.len(), 1);
    }

    #[test]
    fn rejects_old_everywhere_it_could_appear() {
        let c = contract("fn f { requires old(n) > 0; }");
        let err = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap_err();
        assert!(
            err.message.contains("`old(…)` is not implemented"),
            "{}",
            err.message
        );
    }

    #[test]
    fn rejects_result_in_ensures() {
        let c = contract("fn f { ensures result == n; }");
        let err = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap_err();
        assert!(
            err.message.contains("`result` is not bound"),
            "{}",
            err.message
        );
    }

    #[test]
    fn old_is_rejected_inside_nested_call_arguments() {
        let c = contract("fn f { requires ite(n > 0, old(n), 0) > 0; }");
        let err = lower_contract(&c, &chain(), &labels(), &params(&["n"]), &[]).unwrap_err();
        assert!(err.message.contains("`old(…)`"), "{}", err.message);
    }

    #[test]
    fn contract_summary_flags_empty() {
        let c = contract("fn f { }");
        assert!(summarize(&c).clauses == 0);
    }

    #[test]
    fn contract_summary_flags_all_true() {
        let c = contract("fn f { requires true; ensures true; }");
        let s = summarize(&c);
        assert!(s.all_true);
    }

    #[test]
    fn contract_summary_flags_tautology() {
        let c = contract("fn f { requires x == x; }");
        assert!(summarize(&c).tautology);
    }

    #[test]
    fn contract_summary_flags_contradiction() {
        let c = contract("fn f { requires false; }");
        assert!(summarize(&c).contradictory_requires);
    }
}
