//! Default no-op solver backend used when `solver-z3` is disabled.

use crate::solver::{Model, SatResult, Solver, SolverUnknownReason};
use crate::spec::Expr;

/// Null backend returns Unknown for all queries without touching Z3.
pub struct NullBackend;

impl Solver for NullBackend {
    fn push(&mut self) {}

    fn pop(&mut self) {}

    fn assert(&mut self, _: &Expr, _: &crate::spec::SortEnv) -> Result<(), SolverUnknownReason> {
        Err(SolverUnknownReason::SolverUnavailable)
    }

    fn check(&mut self) -> SatResult {
        SatResult::Unknown
    }

    fn get_model(&self) -> Option<Model> {
        None
    }

    fn set_timeout(&mut self, _: u64) {}

    fn set_rlimit(&mut self, _: u64) {}
}
