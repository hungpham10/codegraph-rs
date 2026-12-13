# Phase 4 — Specification IR and Bounded Symbolic Semantics

## 1. Goal and Deliverable

Introduce a typed, validated expression IR for preconditions, postconditions, assertions, and call summaries. Implement a straight-line symbolic executor that generates verification conditions (VCs) from the Phase 1 CFG. The first subset is Boolean predicates, parameters, branch labels, call relationships, and explicit unknown expressions. Arithmetic, memory, quantifiers, and inference are explicitly deferred.

**Deliverable**: `src/spec.rs` (typed `Expr`, `Spec`, `Sort`), `src/symbolic.rs` (straight-line symbolic executor), `src/vc.rs` (obligation kinds), with tests that verify VC structure is correctly generated and all results return `Unknown` with an `Unsupported` reason when arithmetic, memory, quantifiers, branches, or loops are encountered. No solver integration; no arithmetic proof/refutation in this phase.

## 2. Prerequisites

- Phase 3A gate passed (environment models, explicit assumptions).
- Phase 1 kernel returns `Proved`/`Refuted`/`Unknown` for graph claims.
- Z3 crate available behind `solver-z3` feature (not used until Phase 6).

## 3. Current State in the Repository

| Type | Location | Status |
|------|----------|--------|
| `ProofStepKind` | `crates/codegraph-proof/src/lib.rs:300` | Unifies step kinds |
| `ProofInput.claim` | `crates/codegraph-proof/src/lib.rs` | 5 variants, no arithmetic |
| `FlowResult.chain` | `crates/codegraph-core/src/semgraph.rs` | Markers + symbol IDs |
| `FlowCall.condition` | `crates/codegraph-core/src/semgraph.rs` | `Option<String>` — label, not predicate |
| `z3` crate | `crates/codegraph-proof/Cargo.toml` | Optional, behind `solver-z3` |

## 4. Work Breakdown

### 4.1 `spec.rs` — Typed Expression IR

```rust
// crates/codegraph-proof/src/spec.rs
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    Bool,
    Int { width: u32, signed: bool },   // e.g., i32, u64
    BitVec { width: u32 },              // BVn
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    // Constants
    ConstBool(bool),
    ConstInt(i128, Sort),
    ConstBitVec(u64, u32), // value, width

    // Variables
    Var { name: String, sort: Sort },   // parameter, local
    Old { name: String, sort: Sort },   // pre-state value
    Result { sort: Sort },              // return value

    // Uninterpreted functions / external calls
    Call { name: String, args: Vec<Expr>, ret_sort: Sort },

    // Boolean logic
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Implies(Box<Expr>, Box<Expr>),
    Iff(Box<Expr>, Box<Expr>),

    // Comparisons
    Eq(Box<Expr>, Box<Expr>),
    Neq(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Le(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Ge(Box<Expr>, Box<Expr>),

    // Arithmetic (Int only in Phase 4; BV in Phase 6)
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Div(Box<Expr>, Box<Expr>),
    Mod(Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),

    // Bitwise (BV only — stubbed in Phase 4)
    BitAnd(Box<Expr>, Box<Expr>),
    BitOr(Box<Expr>, Box<Expr>),
    BitXor(Box<Expr>, Box<Expr>),
    BitNot(Box<Expr>),
    Shl(Box<Expr>, Box<Expr>),
    Shr(Box<Expr>, Box<Expr>),

    // Quantifiers — disabled in Phase 4
    // Forall(Vec<String>, Box<Expr>),
    // Exists(Vec<String>, Box<Expr>),

    // Memory — disabled in Phase 4
    // Load(Box<Expr>, Box<Expr>),
    // Store(Box<Expr>, Box<Expr>, Box<Expr>),
}

impl Expr {
    pub fn sort(&self) -> Sort { ... }
    pub fn is_bool(&self) -> bool { self.sort() == Sort::Bool }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spec {
    pub params: Vec<(String, Sort)>,
    pub pre: Vec<Expr>,           // preconditions (Bool)
    pub post: Vec<Expr>,          // postconditions (Bool over Result)
    pub asserts: Vec<Expr>,       // inline assertions
    pub calls: HashMap<String, CallSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallSummary {
    pub pre: Vec<Expr>,
    pub post: Vec<Expr>,
    pub effects: Vec<EffectKind>,
}
```

### 4.2 `symbolic.rs` — Straight-Line Symbolic Executor

```rust
// crates/codegraph-proof/src/symbolic.rs
pub struct SymbolicState {
    env: HashMap<String, Expr>,     // variable → symbolic value
    path_condition: Vec<Expr>,      // conjunction of branch predicates
    next_temp: u32,
}

impl SymbolicState {
    pub fn new(params: &[(String, Sort)]) -> Self { ... }
    pub fn assign(&mut self, var: &str, expr: Expr) { ... }
    pub fn assume(&mut self, cond: Expr) { ... }
    pub fn fresh_temp(&mut self, sort: Sort) -> Expr { ... }
    pub fn path_condition(&self) -> Expr {
        Expr::And(self.path_condition.clone())
    }
}

// Straight-line walk over CFG (no branches/loops in Phase 4)
pub fn exec_straight_line(
    ir: &ProofIR,
    spec: &Spec,
    start: NodeId,
    end: NodeId,
) -> Vec<VerificationCondition> { ... }
```

### 4.3 `vc.rs` — Verification Condition Kinds

```rust
// crates/codegraph-proof/src/vc.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VerificationCondition {
    PreCondition { path_cond: Expr, precondition: Expr },
    PostCondition { path_cond: Expr, postcondition: Expr },
    Assertion { path_cond: Expr, assertion: Expr },
    CallSummary { path_cond: Expr, callee: String, pre: Expr, post: Expr },
    Unsupported { feature: String, node: NodeId },  // arithmetic, memory, etc.
}
```

Each VC is a pair `(path_cond, goal)` meaning: `path_cond → goal` must be valid.

### 4.4 `ProofChecker::check` Extended

```rust
pub async fn check_proof(input: ProofInput) -> Result<ProofOutput> {
    let flow = graph.flow(input.context.entry_id).await?;
    let ir = normalize_flow_result(&flow)?;
    validate_chain(&flow.chain)?;

    // Phase 1: graph claims
    let graph_result = kernel::check_claim(&ir, &input.claim, &input.budget)?;

    // Phase 4: if claim has spec, run symbolic executor + VC gen
    let spec = input.claim.spec()?;
    let vcs = symbolic::generate_vcs(&ir, &spec)?;

    // No solver in Phase 4 — all VCs yield Unknown with Unsupported reason
    // (Solver integration is Phase 6)
    let solver_result = SolverResult::Unsupported(vcs);

    assemble_output(graph_result, solver_result, &ir)
}
```

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/spec.rs` | New — `Sort`, `Expr`, `Spec`, `CallSummary` |
| `crates/codegraph-proof/src/symbolic.rs` | New — `SymbolicState`, `exec_straight_line` |
| `crates/codegraph-proof/src/vc.rs` | New — `VerificationCondition` enum |
| `crates/codegraph-proof/src/lib.rs` | `Claim` gains optional `spec`; `ProofInput` gains `spec`; `SolverResult` enum |
| `crates/codegraph-proof/src/solver.rs` | New stub — `SolverResult::Unsupported(vcs)` (no `solver::check_vcs` until Phase 6) |

## 6. Algorithm Detail

**Straight-line symbolic execution** (no branches, no loops):

1. Start with `params` → symbolic `Var` in env.
2. Walk CFG nodes from `entry` to `end` along a single path (no forks). The `start`/`end` nodes are chosen by the caller to trace one path; branch/loop nodes are not forked.
3. At each `Call` node:
   - If callee has `CallSummary`: assume pre, assert post, update env with `Result`.
   - Else: create `Uninterpreted` call expression.
4. At `Return`: assert postconditions under `path_cond`.
5. At `Assert`: assert assertion under `path_cond`.
6. Collect VCs as `(path_cond, goal)` pairs.
7. If any arithmetic, memory, quantifier, branch, or loop construct is encountered in the spec or the straight-line path, emit `VerificationCondition::Unsupported` with the feature name and node ID.

No branch splitting, no phi nodes, no loop handling — those are Phase 5.

## 7. Test Plan

### VC Generation (structure correct, status Unknown)

| Test | Expectation |
|------|-------------|
| `fn foo(x: i32) -> i32 { x + 1 }` with `post: result == x + 1` | `Unknown`, VCs generated: PostCondition with `Add(Var("x"), ConstInt(1))`, reason: `UnsupportedArithmetic` |
| `fn foo(x: i32) -> i32 { x + 1 }` with `post: result > x` | `Unknown`, VCs generated: PostCondition with `Gt(Result, Var("x"))`, reason: `UnsupportedArithmetic` |
| `fn foo(x: i32) -> i32 { x + 1 }` with `post: result < x` | `Unknown`, VCs generated with `Lt`, reason: `UnsupportedArithmetic` |
| Division by zero in post | `Unknown`, VCs generated with `Div`, reason: `UnsupportedArithmetic` |
| Overflow in 32-bit arithmetic | `Unknown`, VCs generated with `Add`/`Mul`/`BitVec`, reason: `UnsupportedArithmetic` |

### Unsupported Constructs → `Unknown` with explicit reason

| Test | Expectation |
|------|-------------|
| `Load/Store` in spec | `Unknown` (reason: `UnsupportedMemory`) |
| `Forall/Exists` in spec | `Unknown` (reason: `UnsupportedQuantifiers`) |
| Branch node in path | `Unknown` (reason: `UnsupportedBranch` — labels are not predicates) |
| Loop node in path | `Unknown` (reason: `UnsupportedLoop`) |
| Call without CallSummary | `Unknown` (reason: `UnresolvedCall` — treated as uninterpreted) |

### Integration

- `cargo test -p codegraph-proof` (default, no features) — all graph claims still pass; new spec tests return `Unknown` with correct VC structure and reasons.
- `cargo test -p codegraph-proof --features solver-z3` — identical behavior in Phase 4 (solver not wired until Phase 6).

## 8. Exit Gate

- Straight-line symbolic executor generates correct VC structure for supported subset.
- All arithmetic, memory, quantifier, branch, and loop encounters return `Unknown` with explicit `Unsupported` reason and node reference.
- No result claims arithmetic proof/refutation without the solver feature (Phase 6).
- VC format is solver-agnostic (no Z3-specific types leak into `vc.rs`).

## 9. Risks

- **Bit-width semantics**: Phase 4 uses mathematical integers (`i128`); Phase 6 adds BV with overflow semantics. Document the gap.
- **Expression explosion**: path conditions can grow large; use Z3's simplification or local rewriting in Phase 6.
- **Solver not yet used**: this phase builds VCs but the solver integration is Phase 6. Keep the VC format solver-agnostic.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `spec.rs` | ~400 |
| `symbolic.rs` | ~300 |
| `vc.rs` | ~150 |
| `solver.rs` (stub) | ~50 |
| `lib.rs` updates | ~100 |
| Tests | ~400 |
| **Total** | **~1400** |

---

**Status**: Not started. Depends on Phase 3A gate.