# Phase 5 — Branches, Joins, Loops, and Explicit Contracts

## 1. Goal and Deliverable

Extend the symbolic executor and VC generator to handle branches, joins, loops, exceptions, and explicit callee contracts. Every control-flow construct becomes an explicit verification obligation. A loop-cap run never counts as induction.

**Deliverable**: `kernel/claims.rs` extended with branch/loop/exception handlers; `symbolic.rs` gains phi/guarded merges, loop invariant obligations, exception path splitting, and contract summaries; tests cover valid/invalid invariants, bypass branches, nested loops, exception paths, recursive summaries, and missing contracts.

## 2. Prerequisites

- Phase 4 gate passed (straight-line VC generation works).
- `z3` feature available for testing (though not required for graph claims).
- Phase 1 kernel's CFG structure is stable.

## 3. Current State in the Repository

| Concept | Location | Notes |
|---------|----------|-------|
| `CFGNodeKind` | `crates/codegraph-proof/src/engine.rs` | Branch, Loop, Switch, Try, Catch, Finally |
| `CFGEdgeKind` | `crates/codegraph-proof/src/engine.rs` | BranchTrue, BranchFalse, LoopEnter, LoopBack, LoopExit, ThrowUnwind, etc. |
| `TryRegion`, `CatchRegion`, `FinallyRegion` | `crates/codegraph-graph/src/flow/types.rs` | Structural try/catch/finally |
| `TransitionEvidence` | `crates/codegraph-graph/src/flow/types.rs` | `condition: Option<String>` from `BranchLabel` |
| `PartialReason::IndeterminateHandler` | `crates/codegraph-graph/src/flow/types.rs` | Data-dependent throw → `unknown` |
| `CallSummary` (Phase 4) | `crates/codegraph-proof/src/spec.rs` | `pre`, `post`, `effects` |

## 4. Work Breakdown

### 4.1 Branch Handling

At `BranchIfTrue` node with condition `c` (from `BranchLabel.label` or `None`):

```rust
// Then branch: assume c, recurse
// Else branch: assume ¬c, recurse
// At BranchEnd: merge states
```

**Condition source**: `BranchLabel.label` from effect rules is a classification tag, not a predicate. If no predicate expression is available in the graph, the branch condition is `Unknown` → obligation `NoPredicate`. This is already an `IncompletenessReason`.

### 4.2 Join / Phi Merges

At a merge point (e.g., after `BRANCH_END`, after `SWITCH_END`, after `LOOP_EXIT`, after `FINALLY_END`):

```rust
fn merge_states(states: Vec<SymbolicState>) -> SymbolicState {
    // For each variable v:
    //   if all states agree on v's expression → v = that expression
    //   else → v = Phi(v@state1, v@state2, ...)  // guarded expression
}
```

Represent `Phi` as a guarded expression: `Expr::Phi { guards: Vec<Expr>, values: Vec<Expr> }` where guards are the branch conditions leading to each predecessor.

### 4.3 Loop Obligations

At `LoopHeader` node `L` with back-edge from `LoopBack`:

```rust
// 1. Invariant Entry:  path_cond → invariant
//    Generate VC: path_cond ⇒ invariant

// 2. Loop Body: assume invariant, execute body, produce state S'
//    At LoopBack: invariant Preservation: path_cond ∧ invariant ∧ body_effects ⇒ invariant'
    // Generate VC: (path_cond ∧ invariant ∧ body_effects) ⇒ invariant'

// 3. Loop Exit: path_cond ∧ invariant ∧ ¬loop_cond ⇒ postcondition
//    Generate VC at LoopExit edge

// 4. Decreases: path_cond ∧ invariant ⇒ (decreases' < decreases ∧ decreases ≥ 0)
//    Generate VC at LoopBack
```

**Loop cap is not induction**: The `max_loop_iter` cap bounds exploration only. It never satisfies any VC.

**Modified variable tracking**: The `modified` field of a `LoopInvariant` (from `Spec`) lists variables the loop may change. The invariant preservation check must allow those variables to change; others must be frame-assumed unchanged.

### 4.4 Switch Statements

Each `SwitchCase` is a branch with its own condition (from `BranchLabel.label` if present). At `SwitchEnd`, merge all case states plus the default (no-match) path. Conditions are mutually exclusive (enforced by the CFG structure from the extractor).

### 4.5 Exception Handling (Throw/Catch/Finally)

Reuse the graph's structural try/catch/finally regions (`TryRegion`, `CatchRegion`, `FinallyRegion` from `FlowData`):

```rust
// Throw node:
//   - If throw type is known: find matching catch in innermost try region
//   - If throw type unknown: Indeterminate → Unknown with reason IndeterminateHandler
//   - If no handler in current function: propagate to caller (ThrowUnwind edge)

// Catch node:
//   - Bind exception variable, execute handler body
//   - After handler: merge with post-try state (if no rethrow)

// Finally:
//   - Execute on all paths exiting try region (normal, throw, return)
//   - If throw in flight: resume after finally (FinallyExit → ThrowUnwind or return)
//   - Finally can throw (replaces previous) or suppress (try-with-resources)
```

**Data-dependent throw**: If the throw condition depends on runtime values (no predicate in graph), the path becomes `Unknown` with `IncompletenessReason::IndeterminateHandler`.

### 4.5 Contract Summaries for Calls

Extend `CallSummary` (Phase 4) with explicit pre/post:

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallSummary {
    pub pre: Vec<Expr>,          // caller must prove
    pub post: Vec<Expr>,         // callee guarantees
    pub effects: Vec<EffectKind>,// sql_query, http_call, etc.
    pub modifies: Vec<String>,   // for loop/frame frame tracking
}
```

**Kani-inspired separation**: Contracts are transformed into explicit obligations at the call site, not hidden in a solver pass.
- Caller proves `path_cond ⇒ pre` (VC: `CallPre`).
- Callee guarantees `pre ∧ body ⇒ post` (proved in callee's own proof).
- Caller assumes `post` and updates state (VC: `CallPost` assumed).

For unresolved calls without a contract: `MissingContract` → `Unknown`.

### 4.6 Recursion

For a recursive call (callee already on call stack):

```rust
// Option 1: Use callee's contract summary (if available)
// Option 2: Inline up to depth limit (already bounded by max_depth)
// Option 3: Abstract as uninterpreted with contract assumption
```

Generate a VC: `path_cond ⇒ pre` at recursive call site, assuming the callee's postcondition holds for the recursive call. This is the standard approach for deductive verification.

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/spec.rs` | Add `Expr::Phi`, `LoopInvariant`, extend `CallSummary` |
| `crates/codegraph-proof/src/symbolic.rs` | `merge_states`, loop VC generation, exception path splitting |
| `crates/codegraph-proof/src/vc.rs` | New VC kinds: `BranchTrue`, `BranchFalse`, `BranchMerge`, `LoopInvariantEntry`, `LoopInvariantPreserved`, `LoopExit`, `LoopDecreases`, `ThrowHandler`, `FinallyEnter`, `FinallyExit`, `CallPre`, `CallPost` |
| `crates/codegraph-proof/src/kernel/claims.rs` | Branch/loop/exception handling in explorer |

## 7. Test Plan

### Valid Invariant
```rust
// while i < n { i += 1 } with invariant i ≤ n, decreases n - i
```
→ Proved (entry, preservation, exit, decreases all hold).

### Invalid Invariant
```rust
// while i < n { i += 1 } with invariant i < n (fails at i = n-1)
```
→ Refuted (preservation VC fails with counterexample i = n-1).

### Bypass Branch
```rust
if (x > 0) { foo() } else { bar() }
// claim: every path to foo() passes guard x > 0
```
→ Refuted (else branch bypasses guard; counterexample path shown).

### Nested Loops
```rust
for i in 0..10 { for j in 0..10 { ... } }
```
→ Proved with separate invariants and decreases for each loop.

### Exception Path
```rust
try { risky() } catch (e) { handle(e) }
// claim: handle() always called if risky() throws
```
→ Proved if `risky()` has `may_throw: true` in its contract; `Unknown` if `IndeterminateHandler`.

### Recursive Summary
```rust
fn fact(n) -> i32 {
    if n == 0 { 1 } else { n * fact(n-1) }
}
// with contract: pre n ≥ 0, post result > 0
```
→ Proved (induction via recursive call contract).

### Missing Contract
```rust
// call to external function with no contract
```
→ `Unknown` with `MissingContract` reason.

## 8. Exit Gate

- Each obligation kind has a passing and failing fixture in `cargo test -p codegraph-proof`.
- Loop cap never yields `Proved` for termination.
- `Unknown` reasons are explicit: `NoPredicate`, `IndeterminateHandler`, `MissingContract`, `Budget`.

## 9. Risks

- **Phi explosion**: guarded expressions can grow. Mitigation: simplify at merge (constant propagation, redundant guard elimination).
- **Induction vs. bounded unrolling**: the `max_loop_iter` cap bounds exploration but never proves termination. The `decreases` VC is the only termination proof.
- **Exception precision**: `IndeterminateHandler` is common for data-dependent throws. This is honest — `unknown` is correct.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `spec.rs` (additions) | +200 |
| `symbolic.rs` (merges, loops) | +400 |
| `vc.rs` (new kinds) | +200 |
| `kernel/claims.rs` | +300 |
| Tests | +500 |
| **Total** | **~1600** |

---

**Status**: Not started. Depends on Phase 4 gate.