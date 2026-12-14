//! Z3-backed solver layer for verification conditions.
//!
//! The solver is feature-gated behind `solver-z3`. The default backend is a
//! no-op that returns `Unknown` with `SolverUnavailable`. The Z3 backend
//! translates solver-agnostic expressions and checks each obligation independently.

use crate::spec::Expr;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

mod null;
#[cfg(feature = "solver-z3")]
mod z3_backend;

#[allow(unused_imports)]
pub use null::NullBackend;

/// Three-valued satisfiability result for a verification query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SatResult {
    /// A model exists — the goal is falsifiable (counterexample).
    Sat,
    /// No model exists — the goal holds under the assumptions (proved).
    Unsat,
    /// Timeout, translation failure, or resource limit — unknown.
    Unknown,
}

/// A value assigned by a model, serializable for reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ModelValue {
    Bool(bool),
    Int(i128),
    BitVec(u64, u32), // value, width
    Unknown,
}

/// Counterexample or proof model from a solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Assignments for named variables/atoms. Key is the expression string.
    pub values: HashMap<String, ModelValue>,
}

/// Per-query solver configuration.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SolverConfig {
    /// Per-query timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Resource limit (Z3 rlimit).
    pub rlimit: Option<u64>,
}

/// Result of checking one verification condition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VcResult {
    /// Satisfiability outcome.
    pub status: SatResult,
    /// Extracted model when `status == Sat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
    /// Explicit reason when `status == Unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SolverUnknownReason>,
}

/// Explicit reason for an Unknown solver result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SolverUnknownReason {
    /// Solver backend not available (default build).
    SolverUnavailable,
    /// Per-query timeout elapsed.
    Timeout,
    /// Resource limit exceeded.
    ResourceLimit,
    /// Expression translation failed or unsupported.
    TranslationFailure,
    /// Internal solver error.
    InternalError,
    /// Goal decomposition exceeded the configured child cap.
    DecompositionCap,
}

/// Solver backend trait. Implementations must be created per proof worker.
/// Z3 contexts are not thread-safe; never share a Solver across threads.
pub trait Solver {
    /// Start a new scope for incremental solving.
    fn push(&mut self);

    /// Pop the most recent scope.
    fn pop(&mut self);

    /// Translate and assert an expression with the given sort environment.
    /// Returns `Err` on translation failure.
    fn assert(
        &mut self,
        expr: &Expr,
        sort_env: &crate::spec::SortEnv,
    ) -> Result<(), SolverUnknownReason>;

    /// Check satisfiability of the current assertion set.
    fn check(&mut self) -> SatResult;

    /// Extract the model if the last check returned `Sat`.
    fn get_model(&self) -> Option<Model>;

    /// Set per-query timeout.
    fn set_timeout(&mut self, ms: u64);

    /// Set resource limit.
    fn set_rlimit(&mut self, limit: u64);
}

// Blanket implementation for Box<dyn Solver>
impl Solver for Box<dyn Solver> {
    fn push(&mut self) {
        (**self).push()
    }

    fn pop(&mut self) {
        (**self).pop()
    }

    fn assert(
        &mut self,
        expr: &Expr,
        sort_env: &crate::spec::SortEnv,
    ) -> Result<(), SolverUnknownReason> {
        (**self).assert(expr, sort_env)
    }

    fn check(&mut self) -> SatResult {
        (**self).check()
    }

    fn get_model(&self) -> Option<Model> {
        (**self).get_model()
    }

    fn set_timeout(&mut self, ms: u64) {
        (**self).set_timeout(ms)
    }

    fn set_rlimit(&mut self, limit: u64) {
        (**self).set_rlimit(limit)
    }
}

/// Solver backend selected for one proof run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SolverSelection {
    /// No solver: every obligation stays `Unknown` with `SolverUnavailable`.
    None,
    /// Z3 backend; unavailable when built without `solver-z3`.
    Z3,
    /// Z3 when compiled in, otherwise no solver.
    #[default]
    Auto,
}

/// Create the solver for a selection. A selection whose backend was not
/// compiled in yields `NullBackend`, which reports `SolverUnavailable`; it
/// never silently substitutes a different solver.
pub fn make_solver_for(selection: SolverSelection, config: SolverConfig) -> Box<dyn Solver> {
    match selection {
        SolverSelection::None => Box::new(null::NullBackend),
        SolverSelection::Z3 | SolverSelection::Auto => make_solver(config),
    }
}

/// Create the configured solver backend. When `solver-z3` is enabled,
/// returns the Z3 backend; otherwise returns the null backend.
pub fn make_solver(config: SolverConfig) -> Box<dyn Solver> {
    #[cfg(feature = "solver-z3")]
    {
        let backend = z3_backend::Z3Backend::new();
        let mut backend = Box::new(backend) as Box<dyn Solver>;
        if let Some(ms) = config.timeout_ms {
            backend.set_timeout(ms);
        }
        if let Some(limit) = config.rlimit {
            backend.set_rlimit(limit);
        }
        backend
    }
    #[cfg(not(feature = "solver-z3"))]
    {
        let _ = config;
        Box::new(null::NullBackend)
    }
}

/// Check a single verification condition using the solver.
pub fn check_verification_condition(
    solver: &mut dyn Solver,
    assumptions: &[Expr],
    goal: &Expr,
    sort_env: &crate::spec::SortEnv,
) -> VcResult {
    solver.push();
    for assumption in assumptions {
        if let Err(reason) = solver.assert(assumption, sort_env) {
            solver.pop();
            return VcResult {
                status: SatResult::Unknown,
                model: None,
                reason: Some(reason),
            };
        }
    }
    // Check assumptions ⇒ goal by asserting assumptions ∧ ¬goal
    let negated_goal = Expr::Not(Box::new(goal.clone()));
    if let Err(reason) = solver.assert(&negated_goal, sort_env) {
        solver.pop();
        return VcResult {
            status: SatResult::Unknown,
            model: None,
            reason: Some(reason),
        };
    }

    let status = solver.check();
    let model = if status == SatResult::Sat {
        solver.get_model()
    } else {
        None
    };
    let reason = if status == SatResult::Unknown {
        Some(SolverUnknownReason::InternalError)
    } else {
        None
    };
    solver.pop();
    VcResult {
        status,
        model,
        reason,
    }
}

/// Maximum number of top-level conjuncts the solver will check separately.
pub const MAX_DECOMPOSED_CHILDREN: usize = 8;

/// One conjunct of a decomposed goal, with the index of the conjunct in the
/// original `Expr::And` arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildResult {
    pub index: usize,
    pub result: VcResult,
}

/// Result of checking one obligation, possibly via conjunction decomposition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObligationResult {
    /// Aggregated outcome for the parent obligation.
    pub result: VcResult,
    /// Child results when the goal was a top-level conjunction.
    #[serde(default)]
    pub children: Vec<ChildResult>,
}

/// Check an obligation goal, splitting a top-level conjunction into one query
/// per conjunct.
///
/// Splitting is a solver-layer optimization over existing VCs: each child
/// reuses the parent's assumptions and negates one conjunct. A parent is
/// proved only when every child is proved. A goal with more than
/// [`MAX_DECOMPOSED_CHILDREN`] conjuncts stays unknown with a decomposition cap.
pub fn check_obligation(
    solver: &mut dyn Solver,
    assumptions: &[Expr],
    goal: &Expr,
    sort_env: &crate::spec::SortEnv,
) -> ObligationResult {
    let conjuncts: &[Expr] = match goal {
        Expr::And(items) if items.len() > 1 => items,
        _ => {
            return ObligationResult {
                result: check_verification_condition(solver, assumptions, goal, sort_env),
                children: Vec::new(),
            };
        }
    };

    if conjuncts.len() > MAX_DECOMPOSED_CHILDREN {
        return ObligationResult {
            result: VcResult {
                status: SatResult::Unknown,
                model: None,
                reason: Some(SolverUnknownReason::DecompositionCap),
            },
            children: Vec::new(),
        };
    }

    let mut children = Vec::with_capacity(conjuncts.len());
    for (index, conjunct) in conjuncts.iter().enumerate() {
        children.push(ChildResult {
            index,
            result: check_verification_condition(solver, assumptions, conjunct, sort_env),
        });
    }

    let refuted = children
        .iter()
        .find(|child| child.result.status == SatResult::Sat);
    let unknown = children
        .iter()
        .find(|child| child.result.status == SatResult::Unknown);

    let result = if let Some(child) = refuted {
        child.result.clone()
    } else if let Some(child) = unknown {
        child.result.clone()
    } else {
        VcResult {
            status: SatResult::Unsat,
            model: None,
            reason: None,
        }
    };

    ObligationResult { result, children }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Expr, SortEnv};

    /// Deterministic backend that records assertions and replays scripted results.
    #[derive(Default)]
    struct RecordingSolver {
        scopes: Vec<Vec<String>>,
        results: Vec<SatResult>,
        cursor: usize,
        pushes: usize,
        pops: usize,
        fail_translation: bool,
    }

    impl Solver for RecordingSolver {
        fn push(&mut self) {
            self.pushes += 1;
            self.scopes.push(Vec::new());
        }

        fn pop(&mut self) {
            self.pops += 1;
            self.scopes.pop();
        }

        fn assert(&mut self, expr: &Expr, _sort_env: &SortEnv) -> Result<(), SolverUnknownReason> {
            if self.fail_translation {
                return Err(SolverUnknownReason::TranslationFailure);
            }
            if let Some(scope) = self.scopes.last_mut() {
                scope.push(format!("{expr:?}"));
            }
            Ok(())
        }

        fn check(&mut self) -> SatResult {
            let result = self
                .results
                .get(self.cursor)
                .copied()
                .unwrap_or(SatResult::Unsat);
            self.cursor += 1;
            result
        }

        fn get_model(&self) -> Option<Model> {
            Some(Model {
                values: HashMap::new(),
            })
        }

        fn set_timeout(&mut self, _: u64) {}

        fn set_rlimit(&mut self, _: u64) {}
    }

    #[test]
    fn null_backend_never_decides() {
        let mut solver = crate::solver::NullBackend;
        assert_eq!(
            solver.assert(&Expr::Bool(true), &SortEnv::new()),
            Err(SolverUnknownReason::SolverUnavailable)
        );
        assert_eq!(solver.check(), SatResult::Unknown);
        assert!(solver.get_model().is_none());
    }

    #[test]
    fn single_query_pushes_and_pops_one_scope() {
        let mut solver = RecordingSolver {
            results: vec![SatResult::Unsat],
            ..RecordingSolver::default()
        };
        let result = check_verification_condition(
            &mut solver,
            &[Expr::Bool(true)],
            &Expr::Bool(true),
            &SortEnv::new(),
        );
        assert_eq!(result.status, SatResult::Unsat);
        assert_eq!(solver.pushes, 1);
        assert_eq!(solver.pops, 1);
    }

    #[test]
    fn decomposition_checks_each_conjunct_and_refutes_on_sat_child() {
        let mut solver = RecordingSolver {
            results: vec![SatResult::Unsat, SatResult::Sat],
            ..RecordingSolver::default()
        };
        let goal = Expr::And(vec![Expr::Bool(true), Expr::Bool(false)]);
        let result = check_obligation(&mut solver, &[Expr::Bool(true)], &goal, &SortEnv::new());

        assert_eq!(result.result.status, SatResult::Sat);
        assert_eq!(result.children.len(), 2);
        assert_eq!(result.children[0].index, 0);
        assert_eq!(result.children[0].result.status, SatResult::Unsat);
        assert_eq!(result.children[1].index, 1);
        assert_eq!(result.children[1].result.status, SatResult::Sat);
        // One scope per child query.
        assert_eq!(solver.pushes, 2);
        assert_eq!(solver.pops, 2);
    }

    #[test]
    fn decomposition_requires_every_child_proved() {
        let mut solver = RecordingSolver {
            results: vec![SatResult::Unsat, SatResult::Unknown],
            ..RecordingSolver::default()
        };
        let goal = Expr::And(vec![Expr::Bool(true), Expr::Bool(true)]);
        let result = check_obligation(&mut solver, &[Expr::Bool(true)], &goal, &SortEnv::new());
        assert_eq!(result.result.status, SatResult::Unknown);
    }

    #[test]
    fn decomposition_cap_keeps_parent_unknown_without_querying() {
        let mut solver = RecordingSolver::default();
        let goal = Expr::And(
            (0..=MAX_DECOMPOSED_CHILDREN)
                .map(|_| Expr::Bool(true))
                .collect(),
        );
        let result = check_obligation(&mut solver, &[], &goal, &SortEnv::new());
        assert_eq!(result.result.status, SatResult::Unknown);
        assert_eq!(
            result.result.reason,
            Some(SolverUnknownReason::DecompositionCap)
        );
        assert!(result.children.is_empty());
        assert_eq!(solver.pushes, 0);
    }

    #[test]
    fn translation_failure_is_unknown_not_proved() {
        let mut solver = RecordingSolver {
            fail_translation: true,
            ..RecordingSolver::default()
        };
        let result = check_verification_condition(
            &mut solver,
            &[Expr::Bool(true)],
            &Expr::Bool(true),
            &SortEnv::new(),
        );
        assert_eq!(result.status, SatResult::Unknown);
        assert_eq!(result.reason, Some(SolverUnknownReason::TranslationFailure));
        assert_eq!(solver.pops, 1);
    }

    #[test]
    fn non_conjunction_goal_runs_one_query() {
        let mut solver = RecordingSolver::default();
        let result = check_obligation(&mut solver, &[], &Expr::Bool(true), &SortEnv::new());
        assert_eq!(result.children.len(), 0);
        assert_eq!(solver.pushes, 1);
    }

    #[test]
    fn explicit_none_selection_never_constructs_a_solver() {
        let mut solver = make_solver_for(SolverSelection::None, SolverConfig::default());
        assert_eq!(
            solver.assert(&Expr::Bool(true), &SortEnv::new()),
            Err(SolverUnknownReason::SolverUnavailable)
        );
        assert_eq!(solver.check(), SatResult::Unknown);
    }

    #[test]
    fn auto_selection_matches_backend_availability() {
        let mut solver = make_solver_for(SolverSelection::Auto, SolverConfig::default());
        let assert_result = solver.assert(&Expr::Bool(true), &SortEnv::new());
        if cfg!(feature = "solver-z3") {
            assert_eq!(assert_result, Ok(()));
        } else {
            assert_eq!(assert_result, Err(SolverUnknownReason::SolverUnavailable));
        }
    }
}
