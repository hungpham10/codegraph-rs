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
| `ProofStepKind` | `crates/codegraph-proof/src/lib.rs:23` | Unifies step kinds |
| `ProofInput.claim` | `crates/codegraph-proof/src/lib.rs` | 5 graph-claim variants, no arithmetic |
| `FlowResult.chain` | `crates/codegraph-core/src/semgraph.rs` | `u64` markers + symbol IDs (`Marker` enum, IDs 1–29) |
| `FlowCall.condition` | `crates/codegraph-core/src/semgraph.rs` | `Option<String>` — source text label, not a predicate |
| `CFGNodeKind` / `ProofIR` | `crates/codegraph-proof/src/ir.rs` | Pre-amendment: local enum mirroring markers; `classify_marker` misses 8 markers (see §11) |
| `z3` crate | `crates/codegraph-proof/Cargo.toml` | Optional, behind `solver-z3`; 35 proof tests pass with and without the feature |

> Note: there is no `engine.rs` and no `check_proof` free function. The public entry point is `ProofChecker::check_with_flow(&ProofInput, &FlowResult)` (`lib.rs:294`); the MCP `codegraph_proof` tool obtains the flow via `GraphApi::flow`. There is no `NodeId` type — nodes are identified by index + `chain_pos`.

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
| `crates/codegraph-proof/src/lib.rs` | `ProofInput` gains optional `spec`; `ProofOutput` gains `spec: Option<SpecProof>` (graph status unchanged); optional `Claim::Spec { entry_id }` for spec-only; see §11 |
| `crates/codegraph-proof/src/ir.rs` | Pre-requisites: `Marker`-based classification, `CALL_EXIT` fix, `validate_chain` try/catch fix, branch-helper fix (see §11) |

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
| `spec.rs` | ~450 |
| `symbolic.rs` | ~350 |
| `vc.rs` | ~200 |
| `ir.rs` fixes (Marker, CALL_EXIT, validator, helpers) | ~150 |
| `lib.rs` updates | ~120 |
| Tests | ~450 |
| **Total** | **~1700** |

---

## 11. Amendments (CodeGraph review — required before coding)

Verified by re-indexing with CodeGraph (226 files, 16,188 symbols) and reading
`crates/codegraph-proof/src/{lib,ir}.rs`, `kernel/claims.rs`,
`crates/codegraph-graph/src/flow/{types,regions,markers}.rs`. Baseline:
`cargo test -p codegraph-proof` → 35 passed, default and `--features solver-z3`;
clippy `-D warnings` clean in both configurations. The sections above are kept
as the approved design; the items below **override** them where they conflict.

### 11.1 `Marker` is the single source of truth (no new classification table)

`codegraph_core::Marker` (IDs 1–29, `Marker::ALL`, `from_id`, `id`, `as_str`,
`From<Marker> for TraceAction`) is already the stable contract. The proof IR
must not re-encode it with `u64` constants. Change `CFGNodeKind` to a thin
wrapper:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CFGNodeKind {
    Entry,           // synthetic entry node
    CallSite,        // callee symbol id, or 0 for an unresolved call
    Marker(Marker),  // every control marker
    Statement,       // other symbol references
}
```

`normalize_flow_result` classifies with `Marker::from_id(elem)`; a non-marker
element is `CallSite` when a `FlowCall` exists at that `chain_pos`, otherwise
`Statement`. This automatically covers `SwitchStart`/`SwitchClose`, `Break`,
`Continue`, `StmtEnd`, `Go`, `Defer`, `Await`, `RecCall` — all missed by the
pre-amendment `classify_marker`. Evidence uses `Marker::as_str()` instead of a
duplicate `marker_name`. Add a test that every `Marker::ALL` round-trips
through `from_id(m.id())`.

### 11.2 P0 pre-requisites in `ir.rs` (do these first, with regression tests)

1. **`CALL_EXIT` truncation.** `MARKER_CALL_EXIT` currently maps to
   `CFGNodeKind::Return` (`ir.rs:219`) which has no outgoing edge
   (`ir.rs:493`), so `enumerate` terminates at the first call exit and nothing
   after a call is reachable. Fix: `CALL_EXIT` is `Marker(CallExit)` with a
   sequential edge; only `Marker(Return)` is terminal. `CallOrder` must iterate
   `CallSite` nodes only (not `CALL_ENTER`). Add tests: target after a call,
   call order after a call, branch after a call.
2. **`validate_chain` rejects real try/catch/finally.** The extractor layout
   is `TRY_START … TRY_END, CATCH_START … BRANCH_END, FINALLY_START …
   FINALLY_END`, but the current validator pops the try at `TRY_END` and then
   rejects `CATCH_START`, and it requires an `IF_TRUE` for every `BRANCH_END`.
   Fix with a block stack (`If` / `Catch`): `BRANCH_END` closes either, and
   catches/finally belong to the just-closed try. Add tests for try/catch,
   try/finally, try/catch/finally, nested tries.
3. **Branch helpers wrong for `else if` / catch.** Delete the local
   `matching_branch_end` / `if_else_separator`; reuse
   `codegraph_graph::flow::markers::{matching_branch_end, find_if_false}`,
   which increments on `IF_TRUE` and `CATCH_START` only. Add tests for
   `else if` chains and `if` inside a catch.

These change graph-claim results only where the old result was caused by the
truncation/rejection bugs. The 35 existing proof tests and 6 MCP proof tests
must still pass.

### 11.3 Spec additions (predicates and assignments are not in the graph)

`FlowResult` carries no predicate expressions and no assignment nodes:
`BranchLabel.label` is source text, `FlowCall.args` is raw source text, and
`CFGNodeKind::Statement` has no payload. Therefore Phase 4/5 obligations that
need a condition or an update must come from the spec, with provenance.
Add to `Spec` (Phase 5 reuses the same fields):

```rust
pub struct Param { pub name: String, pub sort: Sort }
pub struct LocatedExpr { pub at: u32, pub expr: Expr, pub source: AssumptionSource }

pub struct Spec {
    pub params: Vec<Param>,
    pub ret_sort: Sort,
    pub pre: Vec<Expr>,
    pub post: Vec<Expr>,
    pub asserts: Vec<LocatedExpr>,            // at = chain_pos of the assert node
    pub branch_conditions: Vec<LocatedExpr>,  // at = IF_TRUE / SWITCH_CASE (Phase 5)
    pub loop_conditions: Vec<LocatedExpr>,    // at = LOOP (Phase 5)
    pub calls: BTreeMap<String, CallSummary>,
    pub source: AssumptionSource,
}
```

Rules:

- A missing branch/loop condition yields `NoPredicate`; never parse the label
  text as a predicate. A branch condition whose `at` is not a branch node is a
  validation error.
- `CallSummary` gains `params: Vec<Param>` so pre/post can be substituted with
  actual arguments. Arguments are raw source text: map a plain identifier
  (`x`, `self.x`) to a variable; anything else is `UnsupportedCallArguments`.
  Reuse `codegraph_core::EffectType` for `effects`; do not invent `EffectKind`.
- `Sort` validation: `Int` width in `1..=128`, `BitVec` width in `1..=64`,
  `ConstInt` range-checked against its sort, comparison operands must share a
  sort, arithmetic is `Int` only in Phase 4, bitwise is `BitVec` only. Add
  `Sort::Unknown` (or `Expr::Unknown { sort, reason }`) for opaque values so
  unsupported code stays representable instead of failing deserialization.
  Represent `Load`/`Store`/`Forall`/`Exists` as explicit unsupported
  expressions rather than commenting them out.
- Use `BTreeMap` for `calls` and `SymbolicState` env so VC order is
  deterministic. `Spec.source` defaults to `UserContract` for the library API;
  when the spec arrives via MCP the tool must override it to
  `LlmInferredModel` (same rule as Phase 3A models), so Phase 6 can never
  `Proved` from an LLM-inferred predicate. Record spec provenance in
  `SpecProof.assumptions`.
- `Expr::sort()` returns `Result<Sort, SpecError>`; validation errors (bad
  width, sort mismatch, assert at a non-node, duplicate `at`) are `Err(...)`
  from `check_with_flow`. Unsupported-but-representable features are **not**
  errors: they become `Unknown` with an `UnsupportedFeature`.

### 11.4 API integration (do not merge graph and spec status)

```rust
pub struct ProofInput {
    pub claim: Claim,
    pub budget: Option<ExplorationBudget>,
    pub file: Option<String>,
    pub environment_models: Vec<EnvironmentModel>,
    #[serde(default)] pub spec: Option<Spec>,
}

pub struct ProofOutput {
    pub status: ProofStatus,   // graph claim only — unchanged behaviour
    // ... existing fields ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<SpecProof>,
}

pub struct SpecProof {
    pub status: ProofStatus,               // Unknown in Phases 4–5
    pub vcs: Vec<VerificationCondition>,
    pub outcomes: Vec<VcOutcome>,
    pub unsupported: Vec<UnsupportedFeature>,
    pub assumptions: Vec<Assumption>,
    pub completeness: CompletenessReport,
}
```

`Claim` stays the five graph claims. For a spec-only check, add
`Claim::Spec { entry_id }` (spec still lives in `ProofInput.spec`); the MCP
`codegraph_proof` schema gains the `spec` property and that variant. Do not
merge statuses: a graph `Refuted` plus a spec `Unknown` stays `Refuted` in
`status` and `Unknown` in `spec.status`.

### 11.5 Reasons and completeness semantics

Extend `IncompletenessReason` with unit variants (keep it `Copy`):
`UnsupportedArithmetic`, `UnsupportedBitVector`, `UnsupportedMemory`,
`UnsupportedQuantifier`, `UnsupportedBranch`, `UnsupportedLoop`,
`UnsupportedSwitch`, `UnsupportedException`, `UnresolvedCall`,
`MissingContract`, `NoPredicate`, `IndeterminateHandler`, `SolverUnavailable`,
`MissingSymbol`. Update `description()` for each.

Fix the derivation in `check_with_flow`:

```rust
let budget_exhausted = outcome.incompleteness.iter().any(|r| matches!(r,
    IncompletenessReason::StateCap | IncompletenessReason::StepCap
    | IncompletenessReason::DepthCap | IncompletenessReason::LoopCap));
```

Unsupported reasons must not be reported as budget exhaustion.
`CompletenessReport.fully_explored` stays `false` whenever any reason is
present. Also replace the misleading `Missing target → StateCap` in
`kernel/claims.rs` with `MissingSymbol`.

### 11.6 Executor scope for Phase 4

`symbolic::verify(&ProofIR, &Spec)` walks sequential / `CallSite` /
`Marker(CallEnter|CallExit)` edges. It binds `into_var` to the call result
(fresh `$call@<chain_pos>` when unnamed), emits located assertions, `CallPre`
for a known summary, and assumes the summary postcondition; a missing summary
is `MissingContract`, an unresolved callee without a summary is
`UnresolvedCall`. At `Marker(Return)` it emits `PostCondition`. Encountering
`IfTrue`, `Loop`, `Switch*`, `Throw`, `Try*`, `Catch*`, `Finally*`, `Go`,
`Defer`, `Await` stops the straight-line walk with an `Unsupported` outcome
(Phase 5 handles them). Arithmetic/bitwise/memory/quantifier expressions
still produce their VC (with the goal intact) plus an `Unsupported` outcome —
they are never `Err` and never `Proved`/`Refuted`.

No `solver.rs` stub: Phase 4 returns `VcOutcome::Unsupported` /
`VcOutcome::Unknown` directly; Phase 6 introduces the solver trait.

### 11.7 Tests

- Existing: 35 proof tests + 6 MCP proof tests stay green (default and
  `solver-z3`); `proof_output_decodes_without_new_fields` covers `spec` absent.
- New: IR regressions from 11.2; `Marker::ALL` round-trip; sort validation and
  substitution; straight-line VCs for pre/assert/call/post; unsupported
  arithmetic/memory/quantifier/branch/loop/switch; missing contract;
  unresolved call; `SpecProof.status == Unknown` in both feature configs.

---

**Status**: DONE (Phase 4) — implemented with §11 amendments on 2026-12-13.

### Verification (Phase 4)

Commands run from the workspace root:

| Gate | Result |
|---|---|
| `cargo fmt --all` | clean |
| `cargo clippy -p codegraph-proof --all-targets -- -D warnings` | clean |
| `cargo clippy -p codegraph-proof --all-targets --features solver-z3 -- -D warnings` | clean |
| `cargo test -p codegraph-proof` | 55 passed (default) |
| `cargo test -p codegraph-proof --features solver-z3` | 55 passed |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace --no-fail-fast` | all pass except the 4 pre-existing `storage::redis::tests::*` failures (no Redis server) |
| `cargo test -p codegraph-mcp proof` | 7 passed |

Implemented: `Marker`-based `CFGNodeKind { Entry, CallSite, Marker(Marker), Statement }`;
`CALL_EXIT` is sequential and only `Marker(Return)` is terminal; `validate_chain`
accepts real try/catch/finally and rejects unknown marker ids; branch helpers are
the graph's `matching_branch_end`/`find_if_false` (re-exported from
`codegraph-graph`). New `spec.rs`, `vc.rs`, `symbolic.rs`; `ProofInput.spec`,
`ProofOutput.spec: Option<SpecProof>`, `Claim::Spec { entry_id }`; all spec statuses
stay `Unknown` with `SolverUnavailable` or a specific unsupported reason. The MCP
tool exposes `spec`, forces its provenance to `llmInferredModel`, and reports the
spec result separately from the graph claim.