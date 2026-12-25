//! Z3 backend for the solver layer.
//!
//! The z3 0.25 crate uses a thread-local context; this backend therefore holds
//! no `Context` and must not be shared across threads. Create one backend per
//! proof worker.

use crate::solver::{Model, ModelValue, SatResult, Solver, SolverUnknownReason};
use crate::spec::{Expr, Sort, SortEnv};
use std::collections::HashMap;
use z3::{ast, Params, SatResult as Z3SatResult, Solver as Z3Solver};

/// Z3-backed solver implementation.
pub struct Z3Backend {
    solver: Z3Solver,
    /// Per-query timeout in milliseconds.
    timeout_ms: Option<u64>,
    /// Z3 resource limit.
    rlimit: Option<u64>,
    /// Boolean variables by `name`.
    bool_cache: HashMap<String, ast::Bool>,
    /// Integer variables by `name`.
    int_cache: HashMap<String, ast::Int>,
    /// Bit-vector variables by `name`.
    bv_cache: HashMap<String, ast::BV>,
    /// Bit-vector widths by `name`, needed for model reporting.
    bv_widths: HashMap<String, u32>,
}

impl Z3Backend {
    pub fn new() -> Self {
        let mut backend = Self {
            solver: Z3Solver::new(),
            timeout_ms: Some(30_000),
            rlimit: Some(10_000_000),
            bool_cache: HashMap::new(),
            int_cache: HashMap::new(),
            bv_cache: HashMap::new(),
            bv_widths: HashMap::new(),
        };
        backend.apply_params();
        backend
    }

    /// Apply the timeout and resource limit together.
    ///
    /// Z3 replaces the whole parameter set on `set_params`, so both limits are
    /// always written in one call.
    fn apply_params(&mut self) {
        let mut params = Params::new();
        if let Some(timeout) = self.timeout_ms {
            params.set_u32("timeout", timeout.min(u32::MAX as u64) as u32);
        }
        if let Some(rlimit) = self.rlimit {
            params.set_f64("rlimit", rlimit as f64);
        }
        let _ = self.solver.set_params(&params);
    }

    /// Translate a solver-agnostic expression to a Z3 AST.
    fn expr_to_z3(
        &mut self,
        expr: &Expr,
        env: &SortEnv,
    ) -> Result<ast::Dynamic, SolverUnknownReason> {
        match expr {
            Expr::Bool(b) => Ok(ast::Bool::from_bool(*b).into()),
            Expr::Int(i) => Ok(ast::Int::from_i64(*i).into()),
            Expr::Var(name) => {
                let sort = env.get(name).copied().unwrap_or(Sort::Unknown);
                self.mk_var(name, sort)
            }
            Expr::Not(inner) => {
                let inner = self.expr_to_z3(inner, env)?;
                let inner = inner
                    .as_bool()
                    .ok_or(SolverUnknownReason::TranslationFailure)?;
                Ok(inner.not().into())
            }
            Expr::And(items) => {
                let mut bools = Vec::with_capacity(items.len());
                for item in items {
                    let z3 = self.expr_to_z3(item, env)?;
                    bools.push(
                        z3.as_bool()
                            .ok_or(SolverUnknownReason::TranslationFailure)?,
                    );
                }
                if bools.is_empty() {
                    Ok(ast::Bool::from_bool(true).into())
                } else {
                    Ok(ast::Bool::and(&bools).into())
                }
            }
            Expr::Or(items) => {
                let mut bools = Vec::with_capacity(items.len());
                for item in items {
                    let z3 = self.expr_to_z3(item, env)?;
                    bools.push(
                        z3.as_bool()
                            .ok_or(SolverUnknownReason::TranslationFailure)?,
                    );
                }
                if bools.is_empty() {
                    Ok(ast::Bool::from_bool(false).into())
                } else {
                    Ok(ast::Bool::or(&bools).into())
                }
            }
            Expr::Implies(a, b) => {
                let a = self.expr_to_z3(a, env)?;
                let b = self.expr_to_z3(b, env)?;
                let a = a.as_bool().ok_or(SolverUnknownReason::TranslationFailure)?;
                let b = b.as_bool().ok_or(SolverUnknownReason::TranslationFailure)?;
                Ok(a.implies(&b).into())
            }
            Expr::Eq(a, b) => {
                let a = self.expr_to_z3(a, env)?;
                let b = self.expr_to_z3(b, env)?;
                if let (Some(a), Some(b)) = (a.as_bool(), b.as_bool()) {
                    Ok(a.eq(&b).into())
                } else if let (Some(a), Some(b)) = (a.as_int(), b.as_int()) {
                    Ok(a.eq(&b).into())
                } else if let (Some(a), Some(b)) = (a.as_bv(), b.as_bv()) {
                    Ok(a.eq(&b).into())
                } else {
                    Err(SolverUnknownReason::TranslationFailure)
                }
            }
            Expr::Lt(a, b) | Expr::Le(a, b) | Expr::Gt(a, b) | Expr::Ge(a, b) => {
                let a = self.expr_to_z3(a, env)?;
                let b = self.expr_to_z3(b, env)?;
                if let (Some(a), Some(b)) = (a.as_int(), b.as_int()) {
                    let result = match expr {
                        Expr::Lt(..) => a.lt(&b),
                        Expr::Le(..) => a.le(&b),
                        Expr::Gt(..) => a.gt(&b),
                        Expr::Ge(..) => a.ge(&b),
                        _ => unreachable!(),
                    };
                    Ok(result.into())
                } else if let (Some(a), Some(b)) = (a.as_bv(), b.as_bv()) {
                    // Unsigned comparison; the IR has no signedness bit.
                    let result = match expr {
                        Expr::Lt(..) => a.bvult(&b),
                        Expr::Le(..) => a.bvule(&b),
                        Expr::Gt(..) => a.bvugt(&b),
                        Expr::Ge(..) => a.bvuge(&b),
                        _ => unreachable!(),
                    };
                    Ok(result.into())
                } else {
                    Err(SolverUnknownReason::TranslationFailure)
                }
            }
            Expr::Add(a, b)
            | Expr::Sub(a, b)
            | Expr::Mul(a, b)
            | Expr::Div(a, b)
            | Expr::Mod(a, b)
            | Expr::Pow(a, b) => {
                let a = self.expr_to_z3(a, env)?;
                let b = self.expr_to_z3(b, env)?;
                if let (Some(a), Some(b)) = (a.as_int(), b.as_int()) {
                    let result = match expr {
                        Expr::Add(..) => ast::Int::add(&[a, b]),
                        Expr::Sub(..) => ast::Int::sub(&[a, b]),
                        Expr::Mul(..) => ast::Int::mul(&[a, b]),
                        Expr::Div(..) => a.div(&b),
                        Expr::Mod(..) => a.modulo(&b),
                        Expr::Pow(..) => a.power(&b),
                        _ => unreachable!(),
                    };
                    Ok(result.into())
                } else if let (Some(a), Some(b)) = (a.as_bv(), b.as_bv()) {
                    let result = match expr {
                        Expr::Add(..) => a.bvadd(&b),
                        Expr::Sub(..) => a.bvsub(&b),
                        Expr::Mul(..) => a.bvmul(&b),
                        Expr::Div(..) => a.bvudiv(&b),
                        // Bit-vector modulo/power have no direct Z3 translation
                        // in this fragment.
                        _ => return Err(SolverUnknownReason::TranslationFailure),
                    };
                    Ok(result.into())
                } else {
                    Err(SolverUnknownReason::TranslationFailure)
                }
            }
            Expr::BitAnd(a, b)
            | Expr::BitOr(a, b)
            | Expr::BitXor(a, b)
            | Expr::Shl(a, b)
            | Expr::Shr(a, b) => {
                let a = self.expr_to_z3(a, env)?;
                let b = self.expr_to_z3(b, env)?;
                if let (Some(a), Some(b)) = (a.as_bv(), b.as_bv()) {
                    let result = match expr {
                        Expr::BitAnd(..) => a.bvand(&b),
                        Expr::BitOr(..) => a.bvor(&b),
                        Expr::BitXor(..) => a.bvxor(&b),
                        Expr::Shl(..) => a.bvshl(&b),
                        Expr::Shr(..) => a.bvlshr(&b),
                        _ => unreachable!(),
                    };
                    Ok(result.into())
                } else {
                    Err(SolverUnknownReason::TranslationFailure)
                }
            }
            Expr::Ite { cond, then, els } => {
                let cond = self.expr_to_z3(cond, env)?;
                let cond = cond
                    .as_bool()
                    .ok_or(SolverUnknownReason::TranslationFailure)?;
                let then = self.expr_to_z3(then, env)?;
                let els = self.expr_to_z3(els, env)?;
                if let (Some(t), Some(e)) = (then.as_bool(), els.as_bool()) {
                    Ok(cond.ite(&t, &e).into())
                } else if let (Some(t), Some(e)) = (then.as_int(), els.as_int()) {
                    Ok(cond.ite(&t, &e).into())
                } else if let (Some(t), Some(e)) = (then.as_bv(), els.as_bv()) {
                    Ok(cond.ite(&t, &e).into())
                } else {
                    Err(SolverUnknownReason::TranslationFailure)
                }
            }
            Expr::Phi(arms) => {
                // `Phi` is a guarded merge: encode as a right fold of `ite`s.
                if arms.is_empty() {
                    return Err(SolverUnknownReason::TranslationFailure);
                }
                let mut acc: Option<ast::Dynamic> = None;
                for (guard, value) in arms.iter().rev() {
                    let guard = self.expr_to_z3(guard, env)?;
                    let guard = guard
                        .as_bool()
                        .ok_or(SolverUnknownReason::TranslationFailure)?;
                    let value = self.expr_to_z3(value, env)?;
                    acc = Some(match acc {
                        None => value,
                        Some(els) => {
                            if let (Some(v), Some(e)) = (value.as_bool(), els.as_bool()) {
                                guard.ite(&v, &e).into()
                            } else if let (Some(v), Some(e)) = (value.as_int(), els.as_int()) {
                                guard.ite(&v, &e).into()
                            } else if let (Some(v), Some(e)) = (value.as_bv(), els.as_bv()) {
                                guard.ite(&v, &e).into()
                            } else {
                                return Err(SolverUnknownReason::TranslationFailure);
                            }
                        }
                    });
                }
                acc.ok_or(SolverUnknownReason::TranslationFailure)
            }
            Expr::Load(_) | Expr::Store { .. } => Err(SolverUnknownReason::TranslationFailure),
            // .len() là độ dài của một slice/string/array — biểu diễn như một
            // biến int không ràng buộc (vô số đến khi ràng buộc). Các hợp
            // `len > 0` / `len != 0` là precondition hợp lệ.
            Expr::Call { name, args } if args.is_empty() && name.ends_with(".len") => {
                self.mk_var(name, Sort::Int(64))
            }
            Expr::Call { .. } => Err(SolverUnknownReason::TranslationFailure),
            Expr::Forall { .. } | Expr::Exists { .. } => {
                Err(SolverUnknownReason::TranslationFailure)
            }
            Expr::Unsupported { .. } | Expr::Unknown { .. } => {
                Err(SolverUnknownReason::TranslationFailure)
            }
        }
    }

    fn mk_var(&mut self, name: &str, sort: Sort) -> Result<ast::Dynamic, SolverUnknownReason> {
        match sort {
            Sort::Bool => {
                if let Some(cached) = self.bool_cache.get(name) {
                    return Ok(cached.clone().into());
                }
                let var = ast::Bool::new_const(name);
                self.bool_cache.insert(name.to_string(), var.clone());
                Ok(var.into())
            }
            Sort::Int(_) | Sort::Unknown => {
                if let Some(cached) = self.int_cache.get(name) {
                    return Ok(cached.clone().into());
                }
                let var = ast::Int::new_const(name);
                // `x.len()` is never negative. Asserting the axiom on first use
                // makes `len >= 0` a tautology while `len > 0` stays meaningful.
                if name.ends_with(".len") {
                    let non_negative = var.ge(0);
                    self.solver.assert(&non_negative);
                }
                self.int_cache.insert(name.to_string(), var.clone());
                Ok(var.into())
            }
            Sort::BitVec(width) => {
                if let Some(cached) = self.bv_cache.get(name) {
                    return Ok(cached.clone().into());
                }
                let var = ast::BV::new_const(name, width as u32);
                self.bv_cache.insert(name.to_string(), var.clone());
                self.bv_widths.insert(name.to_string(), width as u32);
                Ok(var.into())
            }
        }
    }

    fn extract_model(&self) -> Model {
        let mut values = HashMap::new();
        let Some(model) = self.solver.get_model() else {
            return Model { values };
        };
        for (name, ast) in &self.bool_cache {
            if let Some(val) = model.eval(ast, true) {
                if let Some(b) = val.as_bool() {
                    values.insert(name.clone(), ModelValue::Bool(b));
                }
            }
        }
        for (name, ast) in &self.int_cache {
            if let Some(val) = model.eval(ast, true) {
                if let Some(i) = val.as_i128() {
                    values.insert(name.clone(), ModelValue::Int(i));
                } else if let Some(i) = val.as_i64() {
                    values.insert(name.clone(), ModelValue::Int(i as i128));
                }
            }
        }
        for (name, ast) in &self.bv_cache {
            if let Some(val) = model.eval(ast, true) {
                if let Some(bits) = val.as_u64() {
                    let width = self.bv_widths.get(name).copied().unwrap_or(64);
                    values.insert(name.clone(), ModelValue::BitVec(bits, width));
                }
            }
        }
        Model { values }
    }
}

impl Solver for Z3Backend {
    fn push(&mut self) {
        self.solver.push();
    }

    fn pop(&mut self) {
        let _ = self.solver.pop(1);
    }

    fn assert(&mut self, expr: &Expr, sort_env: &SortEnv) -> Result<(), SolverUnknownReason> {
        let z3_expr = self.expr_to_z3(expr, sort_env)?;
        let bool_expr = z3_expr
            .as_bool()
            .ok_or(SolverUnknownReason::TranslationFailure)?;
        self.solver.assert(&bool_expr);
        Ok(())
    }

    fn check(&mut self) -> SatResult {
        match self.solver.check() {
            Z3SatResult::Sat => SatResult::Sat,
            Z3SatResult::Unsat => SatResult::Unsat,
            Z3SatResult::Unknown => SatResult::Unknown,
        }
    }

    fn get_model(&self) -> Option<Model> {
        Some(self.extract_model())
    }

    fn set_timeout(&mut self, ms: u64) {
        self.timeout_ms = Some(ms);
        self.apply_params();
    }

    fn set_rlimit(&mut self, limit: u64) {
        self.rlimit = Some(limit);
        self.apply_params();
    }
}

impl Default for Z3Backend {
    fn default() -> Self {
        Self::new()
    }
}
