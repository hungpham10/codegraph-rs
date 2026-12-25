//! Specification IR: typed expressions, contracts, and call summaries.
//!
//! The graph carries control structure and source-text labels only — no
//! predicate expressions and no assignment nodes. Everything an obligation
//! needs is therefore supplied here, with explicit provenance.

use crate::ir::{IncompletenessReason, ProofIR};
use crate::AssumptionSource;
use codegraph_core::EffectType;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_source() -> AssumptionSource {
    AssumptionSource::UserContract
}

/// Validation error for a malformed specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecError {
    pub message: String,
}

impl SpecError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpecError {}

/// Value sort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "sort", content = "width", rename_all = "snake_case")]
pub enum Sort {
    Bool,
    /// Mathematical integer with a declared bit width (1–128).
    Int(u8),
    /// Bit-vector with a declared width (1–64).
    BitVec(u8),
    /// Unknown/opaque sort; operations involving it stay undecided.
    #[default]
    Unknown,
}

impl Sort {
    pub fn validate(self) -> Result<(), SpecError> {
        match self {
            Sort::Int(width) if !(1..=128).contains(&width) => Err(SpecError::new(format!(
                "integer width {width} is outside 1..=128"
            ))),
            Sort::BitVec(width) if !(1..=64).contains(&width) => Err(SpecError::new(format!(
                "bit-vector width {width} is outside 1..=64"
            ))),
            _ => Ok(()),
        }
    }

    pub fn is_bool(self) -> bool {
        matches!(self, Sort::Bool | Sort::Unknown)
    }
}

/// Sort environment: variable name to sort.
pub type SortEnv = BTreeMap<String, Sort>;

/// A typed expression. Unsupported features stay representable instead of
/// failing deserialization; they become `Unknown` with an explicit reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "args", rename_all = "snake_case")]
pub enum Expr {
    Bool(bool),
    Int(i64),
    Var(String),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Implies(Box<Expr>, Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Le(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Ge(Box<Expr>, Box<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Div(Box<Expr>, Box<Expr>),
    /// Integer modulo (Z3 `mod`: result has the divisor's sign, so it is
    /// non-negative for a positive divisor).
    Mod(Box<Expr>, Box<Expr>),
    /// Integer power. The exponent must be an integer expression; the Z3
    /// backend maps this to integer exponentiation.
    Pow(Box<Expr>, Box<Expr>),
    BitAnd(Box<Expr>, Box<Expr>),
    BitOr(Box<Expr>, Box<Expr>),
    BitXor(Box<Expr>, Box<Expr>),
    Shl(Box<Expr>, Box<Expr>),
    Shr(Box<Expr>, Box<Expr>),
    Ite {
        cond: Box<Expr>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
    Load(Box<Expr>),
    Store {
        addr: Box<Expr>,
        value: Box<Expr>,
    },
    Forall {
        var: String,
        sort: Sort,
        body: Box<Expr>,
    },
    Exists {
        var: String,
        sort: Sort,
        body: Box<Expr>,
    },
    /// Guarded merge produced by the Phase 5 symbolic executor.
    Phi(Vec<(Expr, Expr)>),
    /// Reference to a named theory definition (see `theory.rs`).
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// Explicitly unsupported construct with its provenance.
    Unsupported {
        reason: IncompletenessReason,
        description: String,
        sort: Sort,
    },
    /// Opaque value; the solver will decide it later.
    Unknown {
        sort: Sort,
    },
}

/// An expression that is outside the currently supported fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsupportedExpr {
    pub reason: IncompletenessReason,
    pub description: String,
}

fn unify(a: Sort, b: Sort, context: &str) -> Result<Sort, SpecError> {
    match (a, b) {
        (Sort::Unknown, other) | (other, Sort::Unknown) => Ok(other),
        // Phase 4 uses mathematical integers; declared widths only document intent.
        (Sort::Int(_), Sort::Int(_)) => Ok(Sort::Int(64)),
        (x, y) if x == y => Ok(x),
        (x, y) => Err(SpecError::new(format!(
            "sort mismatch in {context}: {x:?} vs {y:?}"
        ))),
    }
}

fn expect(a: Sort, want: Sort, context: &str) -> Result<Sort, SpecError> {
    match (a, want) {
        (Sort::Unknown, _) => Ok(want),
        (Sort::Int(_), Sort::Int(_)) => Ok(a),
        (x, y) if x == y => Ok(x),
        (x, y) => Err(SpecError::new(format!(
            "expected {y:?} in {context}, found {x:?}"
        ))),
    }
}

impl Expr {
    /// Compute the sort of the expression under `env`.
    pub fn sort(&self, env: &SortEnv) -> Result<Sort, SpecError> {
        match self {
            Expr::Bool(_) => Ok(Sort::Bool),
            Expr::Int(_) => Ok(Sort::Int(64)),
            Expr::Var(name) => Ok(env.get(name).copied().unwrap_or(Sort::Unknown)),
            Expr::Not(inner) => {
                expect(inner.sort(env)?, Sort::Bool, "not")?;
                Ok(Sort::Bool)
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    expect(item.sort(env)?, Sort::Bool, "and/or")?;
                }
                Ok(Sort::Bool)
            }
            Expr::Implies(a, b) => {
                expect(a.sort(env)?, Sort::Bool, "implies")?;
                expect(b.sort(env)?, Sort::Bool, "implies")?;
                Ok(Sort::Bool)
            }
            Expr::Eq(a, b) => {
                unify(a.sort(env)?, b.sort(env)?, "eq")?;
                Ok(Sort::Bool)
            }
            Expr::Lt(a, b) | Expr::Le(a, b) | Expr::Gt(a, b) | Expr::Ge(a, b) => {
                unify(a.sort(env)?, b.sort(env)?, "comparison")?;
                Ok(Sort::Bool)
            }
            Expr::Add(a, b)
            | Expr::Sub(a, b)
            | Expr::Mul(a, b)
            | Expr::Div(a, b)
            | Expr::Mod(a, b)
            | Expr::Pow(a, b) => {
                let a = expect(a.sort(env)?, Sort::Int(64), "arithmetic")?;
                let b = expect(b.sort(env)?, Sort::Int(64), "arithmetic")?;
                Ok(unify(a, b, "arithmetic")?)
            }
            Expr::BitAnd(a, b)
            | Expr::BitOr(a, b)
            | Expr::BitXor(a, b)
            | Expr::Shl(a, b)
            | Expr::Shr(a, b) => {
                let a = a.sort(env)?;
                let b = b.sort(env)?;
                let width = match (a, b) {
                    (Sort::BitVec(w), Sort::BitVec(v)) if w == v => w,
                    (Sort::BitVec(w), Sort::Unknown) | (Sort::Unknown, Sort::BitVec(w)) => w,
                    (Sort::Unknown, Sort::Unknown) => 1,
                    (x, y) => {
                        return Err(SpecError::new(format!(
                            "bitwise operand sorts {x:?}/{y:?} are incompatible"
                        )));
                    }
                };
                Ok(Sort::BitVec(width))
            }
            Expr::Ite { cond, then, els } => {
                expect(cond.sort(env)?, Sort::Bool, "ite")?;
                unify(then.sort(env)?, els.sort(env)?, "ite")
            }
            Expr::Load(addr) => {
                expect(addr.sort(env)?, Sort::Int(64), "load address")?;
                Ok(Sort::Unknown)
            }
            Expr::Store { addr, value } => {
                expect(addr.sort(env)?, Sort::Int(64), "store address")?;
                let _ = value.sort(env)?;
                Ok(Sort::Bool)
            }
            Expr::Forall { var, sort, body } | Expr::Exists { var, sort, body } => {
                sort.validate()?;
                let mut scoped = env.clone();
                scoped.insert(var.clone(), *sort);
                expect(body.sort(&scoped)?, Sort::Bool, "quantifier body")?;
                Ok(Sort::Bool)
            }
            Expr::Phi(arms) => {
                let mut acc = Sort::Unknown;
                for (guard, value) in arms {
                    expect(guard.sort(env)?, Sort::Bool, "phi guard")?;
                    acc = unify(acc, value.sort(env)?, "phi")?;
                }
                Ok(acc)
            }
            // A Call is only meaningful before theory expansion; after
            // expansion no Call remains in a spec expression.
            Expr::Call { .. } => Ok(Sort::Unknown),
            Expr::Unsupported { sort, .. } | Expr::Unknown { sort } => Ok(*sort),
        }
    }

    /// First explicitly `Unsupported` node, ignoring feature-gated arithmetic.
    ///
    /// Used to surface theory-expansion failures as diagnostics even when the
    /// containing VC never reaches the solver.
    pub fn first_explicit_unsupported(&self) -> Option<UnsupportedExpr> {
        match self {
            Expr::Unsupported {
                reason,
                description,
                ..
            } => Some(UnsupportedExpr {
                reason: *reason,
                description: description.clone(),
            }),
            Expr::Call { args, .. } => args.iter().find_map(|arg| arg.first_explicit_unsupported()),
            Expr::Not(inner) | Expr::Load(inner) => inner.first_explicit_unsupported(),
            Expr::And(items) | Expr::Or(items) => items
                .iter()
                .find_map(|item| item.first_explicit_unsupported()),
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
            | Expr::Shr(a, b) => a
                .first_explicit_unsupported()
                .or_else(|| b.first_explicit_unsupported()),
            Expr::Ite { cond, then, els } => cond
                .first_explicit_unsupported()
                .or_else(|| then.first_explicit_unsupported())
                .or_else(|| els.first_explicit_unsupported()),
            Expr::Store { addr, value } => addr
                .first_explicit_unsupported()
                .or_else(|| value.first_explicit_unsupported()),
            Expr::Forall { body, .. } | Expr::Exists { body, .. } => {
                body.first_explicit_unsupported()
            }
            Expr::Phi(arms) => arms.iter().find_map(|(guard, value)| {
                guard
                    .first_explicit_unsupported()
                    .or_else(|| value.first_explicit_unsupported())
            }),
            Expr::Bool(_) | Expr::Int(_) | Expr::Var(_) | Expr::Unknown { .. } => None,
        }
    }

    /// First unsupported construct in pre-order, if any.
    ///
    /// Arithmetic and bit-vectors are supported once the Z3 backend is compiled
    /// in (`solver-z3`); without it they stay unsupported. Memory and
    /// quantifiers are unsupported in every configuration.
    pub fn first_unsupported(&self) -> Option<UnsupportedExpr> {
        match self {
            Expr::Add(a, b)
            | Expr::Sub(a, b)
            | Expr::Mul(a, b)
            | Expr::Div(a, b)
            | Expr::Mod(a, b)
            | Expr::Pow(a, b) => {
                if cfg!(feature = "solver-z3") {
                    a.first_unsupported().or_else(|| b.first_unsupported())
                } else {
                    Some(UnsupportedExpr {
                        reason: IncompletenessReason::UnsupportedArithmetic,
                        description: "arithmetic expression".into(),
                    })
                }
            }
            Expr::BitAnd(a, b)
            | Expr::BitOr(a, b)
            | Expr::BitXor(a, b)
            | Expr::Shl(a, b)
            | Expr::Shr(a, b) => {
                if cfg!(feature = "solver-z3") {
                    a.first_unsupported().or_else(|| b.first_unsupported())
                } else {
                    Some(UnsupportedExpr {
                        reason: IncompletenessReason::UnsupportedBitVector,
                        description: "bit-vector expression".into(),
                    })
                }
            }
            Expr::Load(_) | Expr::Store { .. } => Some(UnsupportedExpr {
                reason: IncompletenessReason::UnsupportedMemory,
                description: "memory expression".into(),
            }),
            Expr::Forall { .. } | Expr::Exists { .. } => Some(UnsupportedExpr {
                reason: IncompletenessReason::UnsupportedQuantifier,
                description: "quantified expression".into(),
            }),
            Expr::Phi(_) => None,
            // `.len()` is modelled as an uninterpreted Int; other theory calls
            // must have been expanded before reaching the solver.
            Expr::Call { name, args } if args.is_empty() && name.ends_with(".len") => None,
            Expr::Call { .. } => Some(UnsupportedExpr {
                reason: IncompletenessReason::UnsupportedQuantifier,
                description: "call expression was not expanded".into(),
            }),
            Expr::Unsupported {
                reason,
                description,
                ..
            } => Some(UnsupportedExpr {
                reason: *reason,
                description: description.clone(),
            }),
            Expr::Unknown { .. } => None,
            Expr::Not(inner) => inner.first_unsupported(),
            Expr::And(items) | Expr::Or(items) => items.iter().find_map(|e| e.first_unsupported()),
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::Lt(a, b)
            | Expr::Le(a, b)
            | Expr::Gt(a, b)
            | Expr::Ge(a, b) => a.first_unsupported().or_else(|| b.first_unsupported()),
            Expr::Ite { cond, then, els } => cond
                .first_unsupported()
                .or_else(|| then.first_unsupported())
                .or_else(|| els.first_unsupported()),
            Expr::Bool(_) | Expr::Int(_) | Expr::Var(_) => None,
        }
    }

    /// Replace variables using `env`; unbound variables stay as they are.
    pub fn substitute_vars(&self, env: &BTreeMap<String, Expr>) -> Expr {
        match self {
            Expr::Var(name) => env.get(name).cloned().unwrap_or_else(|| self.clone()),
            Expr::Not(inner) => Expr::Not(Box::new(inner.substitute_vars(env))),
            Expr::And(items) => Expr::And(items.iter().map(|e| e.substitute_vars(env)).collect()),
            Expr::Or(items) => Expr::Or(items.iter().map(|e| e.substitute_vars(env)).collect()),
            Expr::Implies(a, b) => Expr::Implies(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Eq(a, b) => Expr::Eq(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Lt(a, b) => Expr::Lt(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Le(a, b) => Expr::Le(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Gt(a, b) => Expr::Gt(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Ge(a, b) => Expr::Ge(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Add(a, b) => Expr::Add(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Sub(a, b) => Expr::Sub(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Mul(a, b) => Expr::Mul(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Div(a, b) => Expr::Div(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Mod(a, b) => Expr::Mod(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Pow(a, b) => Expr::Pow(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::BitAnd(a, b) => Expr::BitAnd(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::BitOr(a, b) => Expr::BitOr(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::BitXor(a, b) => Expr::BitXor(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Shl(a, b) => Expr::Shl(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Shr(a, b) => Expr::Shr(
                Box::new(a.substitute_vars(env)),
                Box::new(b.substitute_vars(env)),
            ),
            Expr::Ite { cond, then, els } => Expr::Ite {
                cond: Box::new(cond.substitute_vars(env)),
                then: Box::new(then.substitute_vars(env)),
                els: Box::new(els.substitute_vars(env)),
            },
            Expr::Load(addr) => Expr::Load(Box::new(addr.substitute_vars(env))),
            Expr::Store { addr, value } => Expr::Store {
                addr: Box::new(addr.substitute_vars(env)),
                value: Box::new(value.substitute_vars(env)),
            },
            Expr::Forall { var, sort, body } => Expr::Forall {
                var: var.clone(),
                sort: *sort,
                body: Box::new(body.substitute_vars(env)),
            },
            Expr::Exists { var, sort, body } => Expr::Exists {
                var: var.clone(),
                sort: *sort,
                body: Box::new(body.substitute_vars(env)),
            },
            Expr::Phi(arms) => Expr::Phi(
                arms.iter()
                    .map(|(g, v)| (g.substitute_vars(env), v.substitute_vars(env)))
                    .collect(),
            ),
            Expr::Call { name, args } => Expr::Call {
                name: name.clone(),
                args: args.iter().map(|a| a.substitute_vars(env)).collect(),
            },
            Expr::Bool(_) | Expr::Int(_) | Expr::Unsupported { .. } | Expr::Unknown { .. } => {
                self.clone()
            }
        }
    }
}

/// Function parameter with its sort.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub sort: Sort,
}

/// Expression attached to a chain position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocatedExpr {
    pub at: u32,
    pub expr: Expr,
    #[serde(default = "default_source")]
    pub source: AssumptionSource,
}

/// Loop invariant and update declarations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopInvariant {
    /// Chain position of the `LOOP` marker.
    pub at: u32,
    pub invariant: Expr,
    #[serde(default)]
    pub decreases: Option<Expr>,
    /// Variables the loop body may change.
    #[serde(default)]
    pub modified: Vec<String>,
    /// Spec-declared body assignments applied at `LOOP_BACK`.
    #[serde(default)]
    pub updates: Vec<(String, Expr)>,
}

/// Contract for a callee.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallSummary {
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub pre: Vec<Expr>,
    #[serde(default)]
    pub post: Vec<Expr>,
    #[serde(default)]
    pub effects: Vec<EffectType>,
    #[serde(default)]
    pub modifies: Vec<String>,
    #[serde(default)]
    pub may_throw: bool,
    #[serde(default)]
    pub throws: Vec<String>,
    #[serde(default = "default_source")]
    pub source: AssumptionSource,
}

impl Default for CallSummary {
    fn default() -> Self {
        Self {
            params: Vec::new(),
            pre: Vec::new(),
            post: Vec::new(),
            effects: Vec::new(),
            modifies: Vec::new(),
            may_throw: false,
            throws: Vec::new(),
            source: AssumptionSource::UserContract,
        }
    }
}

/// Whole-function specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub ret: Sort,
    #[serde(default)]
    pub pre: Vec<Expr>,
    #[serde(default)]
    pub post: Vec<Expr>,
    #[serde(default)]
    pub asserts: Vec<LocatedExpr>,
    /// Branch predicates keyed by the `IF_TRUE` / `SWITCH_CASE` chain position.
    #[serde(default)]
    pub branch_conditions: Vec<LocatedExpr>,
    /// Loop guards keyed by the `LOOP` chain position.
    #[serde(default)]
    pub loop_conditions: Vec<LocatedExpr>,
    #[serde(default)]
    pub loops: Vec<LoopInvariant>,
    /// User-declared theory definitions, referenced from spec expressions
    /// via `Expr::Call`.
    #[serde(default)]
    pub defs: Vec<crate::theory::Definition>,
    /// Built-in theory sets to include (`math`, `physics`). Empty keeps
    /// only `defs`.
    #[serde(default)]
    pub theories: Vec<String>,
    #[serde(default)]
    pub calls: BTreeMap<String, CallSummary>,
    #[serde(default = "default_source")]
    pub source: AssumptionSource,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            params: Vec::new(),
            ret: Sort::Unknown,
            pre: Vec::new(),
            post: Vec::new(),
            asserts: Vec::new(),
            branch_conditions: Vec::new(),
            loop_conditions: Vec::new(),
            loops: Vec::new(),
            defs: Vec::new(),
            theories: Vec::new(),
            calls: BTreeMap::new(),
            source: AssumptionSource::UserContract,
        }
    }
}

impl Spec {
    /// Control-flow requirements the spec must declare, with satisfaction.
    pub fn spec_coverage(&self, ir: &ProofIR) -> Vec<crate::SpecRequirement> {
        crate::coverage::coverage(ir, self)
    }

    /// Required positions with no matching spec declaration.
    pub fn check_coverage(&self, ir: &ProofIR) -> Vec<crate::SpecGap> {
        crate::coverage::check_coverage(ir, self)
    }
}

impl Spec {
    /// Sort environment for the function body.
    pub fn sort_env(&self) -> SortEnv {
        let mut env = SortEnv::new();
        for param in &self.params {
            env.insert(param.name.clone(), param.sort);
        }
        env.insert("$ret".into(), self.ret);
        env
    }

    /// Validate sorts, widths, and that located expressions point at real nodes.
    pub fn validate(&self, ir: &ProofIR) -> Result<(), SpecError> {
        self.ret.validate()?;
        for param in &self.params {
            param.sort.validate()?;
            if param.name.trim().is_empty() {
                return Err(SpecError::new("parameter name is empty"));
            }
        }

        let env = self.sort_env();
        for (label, list) in [("precondition", &self.pre), ("postcondition", &self.post)] {
            for expr in list {
                let sort = expr.sort(&env)?;
                if !sort.is_bool() {
                    return Err(SpecError::new(format!("{label} is not boolean: {sort:?}")));
                }
            }
        }

        self.validate_located(&self.asserts, ir, "assert", false)?;
        self.validate_located(&self.branch_conditions, ir, "branch condition", true)?;
        self.validate_located(&self.loop_conditions, ir, "loop condition", false)?;

        for invariant in &self.loops {
            if ir.node_at(invariant.at as usize).is_none() {
                return Err(SpecError::new(format!(
                    "loop invariant at {} does not point at a chain node",
                    invariant.at
                )));
            }
            let sort = invariant.invariant.sort(&env)?;
            if !sort.is_bool() {
                return Err(SpecError::new("loop invariant is not boolean"));
            }
        }

        for (name, summary) in &self.calls {
            let mut call_env = env.clone();
            for param in &summary.params {
                param.sort.validate()?;
                call_env.insert(param.name.clone(), param.sort);
            }
            for expr in summary.pre.iter().chain(summary.post.iter()) {
                let sort = expr.sort(&call_env)?;
                if !sort.is_bool() {
                    return Err(SpecError::new(format!(
                        "call summary {name} has a non-boolean clause"
                    )));
                }
            }
        }

        Ok(())
    }

    fn validate_located(
        &self,
        exprs: &[LocatedExpr],
        ir: &ProofIR,
        label: &str,
        must_be_branch: bool,
    ) -> Result<(), SpecError> {
        let env = self.sort_env();
        let mut seen = std::collections::HashSet::new();
        for located in exprs {
            if !seen.insert(located.at) {
                return Err(SpecError::new(format!(
                    "duplicate {label} at chain position {}",
                    located.at
                )));
            }
            let Some(node) = ir.node_at(located.at as usize) else {
                return Err(SpecError::new(format!(
                    "{label} at {} does not point at a chain node",
                    located.at
                )));
            };
            if must_be_branch {
                let is_branch = matches!(
                    ir.nodes[node].kind.marker(),
                    Some(codegraph_core::Marker::IfTrue) | Some(codegraph_core::Marker::SwitchCase)
                );
                if !is_branch {
                    return Err(SpecError::new(format!(
                        "{label} at {} is not a branch node",
                        located.at
                    )));
                }
            }
            let sort = located.expr.sort(&env)?;
            if !sort.is_bool() {
                return Err(SpecError::new(format!(
                    "{label} at {} is not boolean",
                    located.at
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> SortEnv {
        BTreeMap::from([
            ("x".to_string(), Sort::Int(32)),
            ("flag".to_string(), Sort::Bool),
        ])
    }

    #[test]
    fn sorts_boolean_and_comparison_expressions() {
        let expr = Expr::And(vec![
            Expr::Var("flag".into()),
            Expr::Lt(Box::new(Expr::Var("x".into())), Box::new(Expr::Int(10))),
        ]);
        // Declared integer widths unify to mathematical integers in Phase 4.
        assert_eq!(expr.sort(&env()).unwrap(), Sort::Bool);
        assert_eq!(expr.sort(&env()).unwrap(), Sort::Bool);

        let expr = Expr::Lt(
            Box::new(Expr::Var("x".into())),
            Box::new(Expr::Var("x".into())),
        );
        assert_eq!(expr.sort(&env()).unwrap(), Sort::Bool);
    }

    #[test]
    fn unknown_variables_are_opaque() {
        let expr = Expr::Eq(Box::new(Expr::Var("nope".into())), Box::new(Expr::Int(1)));
        assert_eq!(expr.sort(&env()).unwrap(), Sort::Bool);
    }

    #[test]
    fn detects_unsupported_features() {
        let expr = Expr::Add(Box::new(Expr::Var("x".into())), Box::new(Expr::Int(1)));
        let arithmetic = expr.first_unsupported();
        if cfg!(feature = "solver-z3") {
            // Arithmetic is translated to Z3 when the backend is compiled in.
            assert!(arithmetic.is_none());
        } else {
            assert_eq!(
                arithmetic.unwrap().reason,
                IncompletenessReason::UnsupportedArithmetic
            );
        }

        let mem = Expr::Load(Box::new(Expr::Int(0)));
        assert_eq!(
            mem.first_unsupported().unwrap().reason,
            IncompletenessReason::UnsupportedMemory
        );

        let quant = Expr::Forall {
            var: "i".into(),
            sort: Sort::Int(32),
            body: Box::new(Expr::Bool(true)),
        };
        assert_eq!(
            quant.first_unsupported().unwrap().reason,
            IncompletenessReason::UnsupportedQuantifier
        );
    }

    #[test]
    fn substitutes_bound_variables() {
        let expr = Expr::Eq(
            Box::new(Expr::Var("result".into())),
            Box::new(Expr::Var("x".into())),
        );
        let map = BTreeMap::from([
            ("result".to_string(), Expr::Var("$call@3".into())),
            ("x".to_string(), Expr::Int(7)),
        ]);
        let out = expr.substitute_vars(&map);
        assert_eq!(
            out,
            Expr::Eq(
                Box::new(Expr::Var("$call@3".into())),
                Box::new(Expr::Int(7))
            )
        );
    }

    #[test]
    fn rejects_invalid_sort_widths() {
        assert!(Sort::Int(0).validate().is_err());
        assert!(Sort::Int(129).validate().is_err());
        assert!(Sort::BitVec(65).validate().is_err());
        assert!(Sort::Int(64).validate().is_ok());
    }
}
