//! Contract vacuity checks: reject contracts that prove nothing.
//!
//! Syntactic checks (empty, all-`true`, tautology, contradictory preconditions)
//! run without a solver. When a solver is available, each clause is checked
//! semantically:
//!
//! - the conjunction of `requires` must be satisfiable, otherwise every proof
//!   obligation is vacuous;
//! - `¬clause` must be satisfiable for every `ensures`/`invariant`; if UNSAT,
//!   the clause is a tautology and constrains nothing;
//! - `¬requires` must be satisfiable; if UNSAT, the assumption is a tautology
//!   and states nothing about the inputs.
//!
//! `Unknown` from the solver is recorded, never treated as a pass.

use crate::contract::{summarize, Contract, ContractSummary};
use crate::solver::{SatResult, Solver};
use crate::spec::{Expr, Param, Spec};

/// Why a contract is vacuous.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VacuityIssue {
    /// No clause at all.
    Empty,
    /// Every clause is the literal `true`.
    AllTrue,
    /// A `requires` clause is a tautology (`x == x`, `a || !a`, …).
    TautologicalPrecondition,
    /// The conjunction of `requires` is unsatisfiable, so proofs are vacuous.
    UnsatisfiablePreconditions,
    /// An `ensures` clause is a tautology.
    TautologicalPostcondition,
    /// An `invariant` clause is a tautology.
    TautologicalInvariant,
    /// `require_post` was set and there is no `ensures`/`invariant`.
    NoPostcondition,
}

impl VacuityIssue {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Empty => "empty contract (no clause)",
            Self::AllTrue => "contract is only `true`",
            Self::TautologicalPrecondition => "precondition is a tautology",
            Self::UnsatisfiablePreconditions => "preconditions are unsatisfiable (vacuous proof)",
            Self::TautologicalPostcondition => "postcondition is a tautology",
            Self::TautologicalInvariant => "loop invariant is a tautology",
            Self::NoPostcondition => "contract has no postcondition or invariant",
        }
    }
}

/// Result of checking one contract.
#[derive(Debug, Default)]
pub struct VacuityReport {
    pub issues: Vec<VacuityIssue>,
    pub checked: usize,
    /// Solver checks that returned `Unknown`, with the reason.
    pub unknown: Vec<String>,
}

impl VacuityReport {
    pub fn is_vacuous(&self) -> bool {
        !self.issues.is_empty()
    }
}

/// Check one contract for vacuity. `params` supplies the sorts used by the
/// solver; pass the function's parameters when known, or an empty slice.
pub fn check_contract(
    contract: &Contract,
    params: &[Param],
    solver: &mut dyn Solver,
    require_post: bool,
) -> VacuityReport {
    let summary = summarize(contract);
    let mut report = VacuityReport::default();

    if contract.coverage_only {
        return report;
    }

    report
        .issues
        .extend(syntactic_issues(&summary, require_post));
    if report
        .issues
        .iter()
        .any(|i| matches!(i, VacuityIssue::Empty | VacuityIssue::AllTrue))
    {
        // Nothing to ask the solver: every clause is `true`.
        return report;
    }
    if !summary.mentions_var {
        // Coverage-only contract (zero-arg/self-only function): no input to
        // constrain, so semantic vacuity is expected. The symbol-level rule
        // skips these via `param_count == 0`.
        return report;
    }

    let spec = Spec {
        params: params.to_vec(),
        ..Spec::default()
    };
    let env = spec.sort_env();

    // 1. requires conjunction must be satisfiable.
    solver.push();
    let mut asserted = true;
    for req in &contract.requires {
        if let Err(reason) = solver.assert(req, &env) {
            report.unknown.push(format!("assert requires: {reason:?}"));
            asserted = false;
            break;
        }
    }
    if asserted {
        report.checked += 1;
        match solver.check() {
            SatResult::Unsat => report.issues.push(VacuityIssue::UnsatisfiablePreconditions),
            SatResult::Sat => {}
            SatResult::Unknown => report
                .unknown
                .push("requires satisfiability: solver unknown".to_string()),
        }
    }
    solver.pop();

    // 2. each requires must not be a tautology: ¬requires sat.
    for req in &contract.requires {
        report.checked += 1;
        solver.push();
        match solver.assert(&Expr::Not(Box::new(req.clone())), &env) {
            Ok(()) => match solver.check() {
                SatResult::Unsat => report.issues.push(VacuityIssue::TautologicalPrecondition),
                SatResult::Sat => {}
                SatResult::Unknown => report
                    .unknown
                    .push("requires tautology: solver unknown".to_string()),
            },
            Err(reason) => report
                .unknown
                .push(format!("requires tautology: {reason:?}")),
        }
        solver.pop();
    }

    // 3. each ensures/invariant must not be a tautology: ¬clause sat.
    for expr in &contract.ensures {
        check_tautology(
            expr,
            &env,
            solver,
            VacuityIssue::TautologicalPostcondition,
            &mut report,
        );
    }
    for clause in &contract.invariants {
        check_tautology(
            &clause.expr,
            &env,
            solver,
            VacuityIssue::TautologicalInvariant,
            &mut report,
        );
    }

    report
}

fn syntactic_issues(summary: &ContractSummary, require_post: bool) -> Vec<VacuityIssue> {
    let mut issues = Vec::new();
    if summary.clauses == 0 {
        issues.push(VacuityIssue::Empty);
    }
    // `AllTrue` is only meaningful when the contract can constrain inputs. A
    // coverage-only contract on a zero-arg/self-only function has no variables
    // to constrain, so `ensure true` is the only expressible clause; the
    // symbol-level rule skips those via `param_count == 0`.
    if summary.all_true && summary.mentions_var {
        issues.push(VacuityIssue::AllTrue);
    }
    if summary.contradictory_requires {
        issues.push(VacuityIssue::UnsatisfiablePreconditions);
    }
    if require_post && summary.ensures == 0 && summary.invariants == 0 {
        issues.push(VacuityIssue::NoPostcondition);
    }
    issues
}

fn check_tautology(
    expr: &Expr,
    env: &crate::spec::SortEnv,
    solver: &mut dyn Solver,
    issue: VacuityIssue,
    report: &mut VacuityReport,
) {
    report.checked += 1;
    solver.push();
    let negated = Expr::Not(Box::new(expr.clone()));
    match solver.assert(&negated, env) {
        Ok(()) => match solver.check() {
            SatResult::Unsat => report.issues.push(issue),
            SatResult::Sat => {}
            SatResult::Unknown => report
                .unknown
                .push(format!("{}: solver unknown", issue.as_str())),
        },
        Err(reason) => report
            .unknown
            .push(format!("{}: {reason:?}", issue.as_str())),
    }
    solver.pop();
}
