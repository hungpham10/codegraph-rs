# Phase 6 — Z3-Backed Constraint Layer

## 1. Goal and Deliverable

Encode verification conditions (from Phases 4-5) into Z3 and own no solver logic. The `solver-z3` feature gates the Z3 backend; default build uses a `NullBackend` that returns `Unknown` with `solver_unavailable`. The solver interface is a thin trait; all DPLL(T) work lives in Z3.

**Deliverable**: `src/solver/mod.rs` (trait + null impl), `src/solver/z3_backend.rs` (Z3 encoding, model extraction), `src/solver/null.rs`, feature `solver-z3` off by default, CI job that enables it on a clean runner.

## 2. Prerequisites

- Phase 5 gate passed (all VC kinds generated, including loops, branches, contracts).
- `z3` crate 0.25 available (`prove-rs/z3.rs`, docs.rs/z3, MIT).
- `solver-z3` feature compiles; default build does not depend on Z3.

## 3. Current State in the Repository

| File | Status |
|------|--------|
| `crates/codegraph-proof/Cargo.toml` | `solver-z3 = ["z3", "codegraph-graph/sqlite"]` feature defined |
| `src/vc.rs` | All VC kinds from Phases 4-5 |
| `src/symbolic.rs` | Straight-line + branches/loops/exceptions |
| `z3` crate | 0.25, `Solver::new()`, `Bool::fresh_const`, `push`/`pop`, `Params::set_u64("timeout")`, `with_z3_context` |

## 4. Work Breakdown

### 4.1 Solver Trait

```rust
// crates/codegraph-proof/src/solver/mod.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SatResult {
    Sat,      // model exists → counterexample
    Unsat,    // no model → proved
    Unknown,  // timeout, unsupported, etc.
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    // assignments for decision atoms and arithmetic terms
    pub values: HashMap<String, ModelValue>,
}

pub trait Solver: Send + Sync {
    fn push(&mut self);
    fn pop(&mut self);
    fn assert(&mut self, expr: &Expr);
    fn check(&mut self) -> SatResult;
    fn get_model(&self) -> Option<Model>;
    fn set_timeout(&mut self, ms: u64);
    fn set_rlimit(&mut self, limit: u64);
}
```

### 4.2 Null Backend (default)

```rust
// crates/codegraph-proof/src/solver/null.rs
pub struct NullBackend;
impl Solver for NullBackend {
    fn push(&mut self) {}
    fn pop(&mut self) {}
    fn assert(&mut self, _: &Expr) {}
    fn check(&mut self) -> SatResult { SatResult::Unknown }
    fn get_model(&self) -> Option<Model> { None }
    fn set_timeout(&mut self, _: u64) {}
    fn set_rlimit(&mut self, _: u64) {}
}
```

### 4.3 Z3 Backend

```rust
// crates/codegraph-proof/src/solver/z3_backend.rs
pub struct Z3Backend {
    ctx: z3::Context,
    solver: z3::Solver<'ctx>,
    atom_cache: HashMap<String, z3::ast::Bool<'ctx>>, // decision atoms
    term_cache: HashMap<String, z3::ast::Dynamic<'ctx>>, // arithmetic terms
}

impl Z3Backend {
    pub fn new() -> Self {
        let cfg = z3::Config::new();
        let ctx = z3::Context::new(&cfg);
        let solver = z3::Solver::new(&ctx);
        // Default limits
        solver.set_timeout(30_000);
        solver.set_rlimit(10_000_000);
        Self { ctx, solver, atom_cache: HashMap::new(), term_cache: HashMap::new() }
    }

    fn mk_atom(&mut self, name: &str) -> z3::ast::Bool<'_> {
        self.atom_cache.entry(name.to_string()).or_insert_with(|| {
            z3::ast::Bool::fresh_const(&self.ctx, name)
        }).clone()
    }

    fn expr_to_z3(&mut self, expr: &Expr) -> z3::ast::Dynamic<'_> { ... }
}
```

**Encoding decisions:**

- One Boolean atom per branch decision: `d:{func}:{chain_pos}:{true|false}`
- CFG successor edges as implications: `d:caller:10:true → d:callee:0:true`
- Claim negated → `solver.assert(claim.negate())`
- Reachability: assert path prefix, negate claim, `check()`
- Arithmetic: `Expr::Int` → `z3::ast::Int`, `Expr::BitVec` → `z3::ast::BitVec`
- `z3::Params::set_u64("timeout", ms)` per query
- `z3::Params::set_u64("rlimit", 10_000_000)` per query

### 4.4 Model Extraction

```rust
fn extract_model(&self) -> Model {
    let z3_model = self.solver.get_model().unwrap();
    let mut values = HashMap::new();
    for (name, atom) in &self.atom_cache {
        if let Some(val) = z3_model.eval(atom, true) {
            if val.is_true() { values.insert(name.clone(), ModelValue::Bool(true)); }
            else if val.is_false() { values.insert(name.clone(), ModelValue::Bool(false)); }
        }
    }
    // arithmetic terms...
    Model { values }
}
```

### 4.5 Threading

Each proof worker gets its own `Solver` (Z3 context is thread-local). Never share a `Solver` across rayon tasks. Use `z3::Synchronized` only if sharing is unavoidable.

### 4.6 Build Modes

| Mode | Feature | Use Case |
|------|---------|----------|
| `gh-release` | `solver-z3` + `z3/gh-release` | Prebuilt libz3 download; CI default |
| `vendored` | `solver-z3` + `z3/vendored` | Reproducible CI; needs cmake |
| `system` | `solver-z3` + `z3` (no feature) | Local dev; `brew install z3` |

Default workspace build: `cargo build --workspace` (no `solver-z3`) → `NullBackend`.

### 4.6 CI Job

```yaml
# .github/workflows/proof.yml
jobs:
  proof-z3:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install Z3
        run: sudo apt-get update && sudo apt-get install -y z3
      - run: cargo test -p codegraph-proof --features solver-z3
```

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/solver/mod.rs` | New — `Solver` trait, `SatResult`, `Model`, `ModelValue` |
| `crates/codegraph-proof/src/solver/null.rs` | New — `NullBackend` |
| `crates/codegraph-proof/src/solver/z3_backend.rs` | New — `Z3Backend` impl |
| `crates/codegraph-proof/src/lib.rs` | `solver` module; `check_proof` uses `Solver` trait |

## 6. Algorithm Detail

**Per-VC query:**

```rust
fn check_vc(solver: &mut dyn Solver, vc: &VerificationCondition) -> VCResult {
    solver.push();
    solver.assert(&vc.path_cond);
    solver.assert(&vc.goal.negate()); // check path_cond → goal
    match solver.check() {
        SatResult::Unsat => VCResult::Proved,
        SatResult::Sat => VCResult::Refuted { model: solver.get_model() },
        SatResult::Unknown => VCResult::Unknown,
    }
}
```

**Aggregation:** All VCs must be `Proved` for the claim to be `Proved`. One `Refuted` → counterexample. Any `Unknown` → `Unknown`.

## 7. Test Plan

| Test | Expectation |
|------|-------------|
| Boolean graph claim (Phase 1) | `Proved` / `Refuted` with model |
| Arithmetic postcondition (Phase 4) | `Proved` / `Refuted` with model |
| Loop invariant (Phase 5) | `Proved` / `Refuted` with model |
| Timeout (1ms) | `Unknown` with `timeout` reason |
| Translation failure (unsupported expr) | `Unknown` with `Unsupported` reason |
| Default build (no feature) | `Unknown` with `solver_unavailable` |

### CI

- Separate job `proof-z3` enables `solver-z3` and runs `cargo test -p codegraph-proof --features solver-z3`
- Default job `cargo test --workspace` stays fast, no Z3

## 8. Exit Gate

- CI job on a clean runner with `solver-z3` enabled is green.
- Default workspace build and tests are green with feature disabled.
- Every VC kind from Phases 4-5 is handled.

## 9. Risks

- **Z3 version drift**: pin `z3 = "0.25"` exactly; upgrade only with design review.
- **Threading**: one `Solver` per worker; never share across rayon tasks.
- **Model extraction**: Z3's `Model::eval` requires the exact `Ast`; cache atoms by name.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `solver/mod.rs` | ~120 |
| `solver/null.rs` | ~50 |
| `solver/z3_backend.rs` | ~500 |
| `lib.rs` integration | ~100 |
| Tests | ~200 |
| CI config | ~50 |
| **Total** | **~1020** |

---

## 11. Amendments (alignment with the implemented Phase 5 shape)

These items override §4–§6 where they differ from the code that Phase 5
actually ships.

### 11.1 The solver consumes `VerificationCondition`, not `path_cond`

The live VC type is:

```rust
pub struct VerificationCondition {
    pub kind: VcKind,
    pub goal: Expr,
    pub assumptions: Vec<Expr>,   // includes the path condition and contracts
    pub at: VcNodeRef,
    pub source: AssumptionSource,
}
```

There is no `path_cond` field and no `Expr::negate`. Phase 6 adds negation or
`Not(goal)` at the encoding boundary.

### 11.2 Only `VcKind::is_obligation()` VCs are checked

`PreCondition`, `BranchTrue`, `BranchFalse`, `BranchJoin`, `SwitchCase` and
`CallPost` are structural records. They must never be asserted as
`assumptions ⇒ goal`: entry preconditions are assumed, branch guards are path
facts, and caller-side call postconditions are proved in the callee's own check.
Aggregation ignores them.

### 11.3 Per-VC query

```rust
solver.push();
for assumption in &vc.assumptions { solver.assert(assumption); }
solver.assert(&Expr::Not(Box::new(vc.goal.clone()))); // assumptions ∧ ¬goal
match solver.check() { ... }
```

`Unsat` → proved, `Sat` → refuted with a model, `Unknown` → unknown. An
unsupported or opaque expression (`Expr::Unsupported`, `Expr::Unknown`, an
untranslatable `Sort`) yields unknown with its recorded reason; it is never an
error and never `Proved`. `Expr::Phi` encodes as a chain of `Ite`s over its
guard/value arms.

### 11.4 Report fields

`VcOutcome` currently carries `kind`, `status`, `reason`, `at`. Phase 6 must add
the counterexample assignment (or emit it from `SpecProof`) so a `Refuted` VC
can report values. `SpecProof.status` must be derived from obligations only:
all proved → proved, one refuted → refuted, otherwise unknown.

### 11.5 Feature state

`solver-z3` and the optional `z3` dependency exist, but no `solver` module is
implemented. Enabling the feature currently changes nothing; the work in §4–§5
is still required.

---

**Status**: Not started. Depends on Phase 5 gate.