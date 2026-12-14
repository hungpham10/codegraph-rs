# Phase 5 — Branches, Joins, Loops, and Explicit Contracts

## 1. Goal and Deliverable

Extend the symbolic executor and VC generator to handle branches, joins, loops, exceptions, and explicit callee contracts. Every control-flow construct becomes an explicit verification obligation. A loop-cap run never counts as induction.

**Deliverable**: `symbolic.rs` gains a region-aware traversal (branches, joins, loops, exceptions, contracts) on top of the Phase 4 `Marker` CFG; `kernel/claims.rs` is **unchanged** (graph claims keep their semantics). Tests cover valid/invalid invariants, bypass branches, nested loops, exception paths, recursive summaries, and missing contracts. All spec verdicts stay `Unknown` until the Phase 6 solver (see §11).

## 2. Prerequisites

- Phase 4 gate passed (straight-line VC generation works).
- `z3` feature available for testing (though not required for graph claims).
- Phase 1 kernel's CFG structure is stable.

## 3. Current State in the Repository

| Concept | Location | Notes |
|---------|----------|-------|
| `Marker` (single source of truth) | `crates/codegraph-core/src/semgraph.rs:19` | 25 variants, IDs 1–29; proof IR wraps it as `CFGNodeKind::Marker(Marker)` after the Phase 4 amendment |
| `CFGNodeKind` / `ProofIR` | `crates/codegraph-proof/src/ir.rs` | No `engine.rs`. Switch/break/continue markers are classified but graph edges stay sequential; symbolic walks the chain itself (see §11) |
| `build_regions`, `TryRegion` | `crates/codegraph-graph/src/flow/regions.rs:26`, `types.rs` | Public helper; takes `chain` + labels map — no `FlowData` needed |
| `switch_layout`, `matching_loop_back` | `crates/codegraph-graph/src/flow/markers.rs` | Case positions + `SWITCH_CLOSE`; loop back-edge matching |
| `TransitionEvidence` | `crates/codegraph-graph/src/flow/types.rs` | `condition: Option<String>` is a label, not a predicate |
| `CallSummary` (Phase 4) | `crates/codegraph-proof/src/spec.rs` | `params`, `pre`, `post`, `effects`, `source` |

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

At a merge point (after `BRANCH_END`, after `SWITCH_CLOSE`, after `LOOP_EXIT`, after `FINALLY_END`):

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
| `crates/codegraph-proof/src/spec.rs` | Add `Expr::Phi`, `LoopInvariant`, extend `CallSummary` (`modifies`, `may_throw`, `throws`, `source`) |
| `crates/codegraph-proof/src/symbolic.rs` | Region-aware traversal: branch split/merge, switch, loop obligations, exception splitting, call contracts |
| `crates/codegraph-proof/src/vc.rs` | New VC kinds: `BranchTrue`, `BranchFalse`, `BranchJoin`, `SwitchCase`, `LoopInvariantEntry`, `LoopInvariantPreserved`, `LoopExit`, `LoopDecreases`, `ThrowHandler`, `Uncaught`, `FinallyEnter`, `FinallyExit`, `CallPre`, `CallPost` (assumed, not proved at the caller) |
| `crates/codegraph-proof/src/kernel/claims.rs` | **Unchanged** — graph-claim enumeration keeps its semantics (see §11) |

## 7. Test Plan

### Valid Invariant
```rust
// while i < n { i += 1 } with invariant i ≤ n, decreases n - i
```
→ Obligations `LoopInvariantEntry/Preserved/Exit/Decreases` are emitted; status `Unknown` (solver arrives in Phase 6).

### Invalid Invariant
```rust
// while i < n { i += 1 } with invariant i < n (fails at i = n-1)
```
→ `LoopInvariantPreserved` obligation is emitted; status `Unknown` until Phase 6 can refute it (no counterexample yet).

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
| `spec.rs` (additions) | +250 |
| `symbolic.rs` (traversal, merges, loops, exceptions) | +700 |
| `vc.rs` (new kinds) | +250 |
| Tests | +600 |
| **Total** | **~1800** |

---

## 11. Amendments (CodeGraph review — required before coding)

Same review basis as Phase 4 §11. These items override §§ 4–7 above where they
conflict. Phase 4 must land first: the `Marker` CFG, the `CALL_EXIT` fix, the
`validate_chain` try/catch fix, and the branch-helper fix are prerequisites.

### 11.1 Traversal lives in `symbolic.rs`, not in `kernel/claims.rs`

`kernel/claims.rs` is the bounded path enumerator behind the five graph
claims. Phase 5 must not change it: graph claims keep their current semantics
(including their pre-existing exception-blindness) while the symbolic walker
handles branches/loops/exceptions itself over the chain:

```rust
let labels: HashMap<usize, String> = flow.branch_labels.iter()
    .map(|b| (b.position, b.label.clone())).collect();
let regions = codegraph_graph::flow::regions::build_regions(&flow.chain, &labels);
```

Reuse `switch_layout` / `matching_loop_back` from `flow::markers`. The IR
edges stay as Phase 4 left them (sequential for try/switch/throw nodes);
exception and switch forks exist only in the symbolic walker.

### 11.2 Switch semantics (plan above is wrong about `SWITCH_END`)

Real chain layout:

```
SWITCH_START, SWITCH_CASE, body..., SWITCH_END,
SWITCH_CASE, body..., SWITCH_END, SWITCH_CLOSE
```

`SWITCH_END` ends **one case**; the join is `SWITCH_CLOSE`. `BREAK` jumps to
`SWITCH_CLOSE`; `CONTINUE` (inside a loop) jumps to the loop. If no case is
labelled `default`, add a no-match path — but mark it `NoPredicate` unless the
spec proves exhaustiveness. Case guards come from
`Spec.branch_conditions` keyed by the `SWITCH_CASE` `chain_pos`.

### 11.3 Loops: conditions and updates come from the spec

The graph has no assignment nodes and no loop predicate expression, so:

- `Spec.loop_conditions` (keyed by `LOOP` `chain_pos`) supplies the guard; a
  missing one yields `NoPredicate` and no exit obligation.
- `LoopInvariant { at, invariant, decreases, modified, updates }`: `updates`
  are spec-declared body assignments applied in order at `LOOP_BACK`. Without
  `updates`, modified variables are havocced with fresh temporaries and
  preservation is still emitted as `Unknown` — never silently assumed.
- `BREAK` exits the innermost loop (exit obligation at the break position);
  `CONTINUE` returns to the header and charges the decreases obligation.
  Nested loops are matched with a loop stack (`matching_loop_header`).
- Exploration caps (`max_loop_iter`, state/step budgets) apply only to graph
  claims. Symbolic loop obligations are generated once per loop and are not
  unrolled, so a cap can neither prove induction nor termination.

### 11.4 Exceptions: derive handlers from `build_regions` + labels

`check_with_flow` receives only `FlowResult`; `FlowData` is not available.
`build_regions(chain, labels)` is public and sufficient.

- Normal completion of a try body skips catch clauses to the `else`/finally
  span end. Python `try/except/else/finally` puts the `else` block between
  the last catch end and `FINALLY_START`; infer that span and run it only on
  the non-throw path.
- Throw type comes from the label at the throw position (`"throw <Type>"`,
  same parse as `flow::engine::on_throw`); catch types come from
  `parse_catch_types` (empty = catch-all). Catch-all → definite handler.
  Typed catch with an unknown throw type, or several matching candidates →
  `IndeterminateHandler`. No enclosing catch → propagate to the parent region;
  no parent → `Uncaught`.
- `finally` runs on normal, handler, throw and return exits. Emit
  `FinallyEnter`/`FinallyExit`; with a throw in flight the exit rethrows (and
  a throwing finally replaces it — model that as a second throw obligation,
  status `Unknown`).
- `return` inside a try: route through the finally of every enclosing region
  before the postcondition obligation.

`validate_chain` must accept this layout first (Phase 4 §11.2); without it,
`check_with_flow` errors before the walker runs.

### 11.5 Calls: all sites, contracts, recursion

- Iterate **all** `ir.call_sites` (the graph-claim `node_for_symbol` first-hit
  behaviour does not apply here). Bind `into_var` to the result; unnamed
  results get a fresh `$call@<chain_pos>` temporary.
- `CallSummary` gains `modifies: Vec<String>`, `may_throw: bool`,
  `throws: Vec<String>`, `source`. At a call with a summary: emit `CallPre`,
  assume the postcondition, havoc `modifies`. `CallPost` is an *assumption*
  at the caller (proved in the callee's own check), never a caller obligation.
- Missing summary → `MissingContract`; unresolved callee without a summary or
  an applicable `EnvironmentModel` → `UnresolvedCall`; ambiguous dynamic
  dispatch candidates → `Unknown`.
- Recursive call (callee == entry or `Marker::RecCall`): use the declared
  summary at the call site; missing summary → `MissingContract`.
- Summaries keyed by callee name in a `BTreeMap`; arguments are raw source
  text — only plain identifiers map to variables, the rest is
  `UnsupportedCallArguments`.

### 11.6 Verdicts and tests

No solver exists in Phase 5, so `SpecProof.status` stays `Unknown` for every
fixture. Tests assert **obligation structure** (kind, path condition,
node/line) plus the reason set — not `Proved`/`Refuted`. The valid/invalid
invariant, bypass-branch and recursive-summary examples in §7 describe
structure only; deciding them is Phase 6. Required fixtures: branch guard and
bypass, equal/differing merge, valid/invalid invariant, nested loops,
decreases, loop-cap unknown, handled/unhandled/indeterminate exceptions,
finally on each exit kind, recursive summary, missing contract.

### 11.7 Obligation versus structural VCs (post-review fixes)

`VcKind::is_obligation` separates what Phase 6 must discharge from what is
recorded for reporting:

- **Structural, never solver goals**: `PreCondition` (declared entry contract,
  assumed for the body), `BranchTrue`/`BranchFalse` (path guards for each arm),
  `BranchJoin`, `SwitchCase`, and `CallPost` (callee postcondition assumed at
  the caller and proved in the callee's own check). A branch never asks the
  solver to prove both `c` and `¬c`.
- **Obligations**: `PostCondition`, `Assertion`, `CallPre`, the loop kinds,
  `ThrowHandler`, `Uncaught`, and `FinallyEnter`/`FinallyExit`.

Function-entry state is initialized from `Spec.params` (each parameter bound to
itself as a stable symbol) and every declared `pre` is added to the body
assumptions. Call handling substitutes actual arguments, havocs the declared
`modifies` frame **before** assuming the summary postcondition so the post can
constrain the havocked values, records `CallPost`, then binds `into_var`.

A summary with `may_throw` records a pending exceptional edge tagged with the
enclosing try depth. The owning try drains it through its catches (and then
finally); a typed catch matches when `throws` names exactly one type, while an
empty or multi-type `throws` stays indeterminate. A `may_throw` call with no
enclosing handler emits a possible `Uncaught` instead of silently continuing.

Loop preservation evaluates the invariant over the post-body state (after
`updates` or havoc). `LoopDecreases` is the conjunction
`decreases' < decreases ∧ decreases' ≥ 0`; a loop cap still proves neither
induction nor termination.

---

**Status**: DONE (Phase 5) — implemented with §11 amendments on 2026-12-13;
post-review fixes for §11.7 landed on 2026-12-14.

### Verification (Phase 5)

Commands run from the workspace root:

| Gate | Result |
|---|---|
| `cargo fmt --all` | clean |
| `cargo clippy -p codegraph-proof --all-targets -- -D warnings` | clean |
| `cargo clippy -p codegraph-proof --all-targets --features solver-z3 -- -D warnings` | clean |
| `cargo test -p codegraph-proof` | 82 passed (default) |
| `cargo test -p codegraph-proof --features solver-z3` | 82 passed |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace --no-fail-fast` | all pass except the 4 pre-existing `storage::redis::tests::*` failures (no Redis server) |
| `cargo test -p codegraph-mcp proof` | 7 passed |

Implemented in `symbolic.rs`: structural `Flow` states (`Normal`/`Return`/`Break`/
`Continue`/`Throw`); entry state built from `Spec.params` with preconditions
assumed for the body; branch split with spec predicates and `BranchJoin` plus
guarded `Phi` merges (`BranchTrue`/`BranchFalse`/`BranchJoin` are structural,
not obligations); switch routing on `SWITCH_CASE` guards with `SwitchCase`
records and a `NoPredicate` no-match path when no `default` exists; loops with
`LoopInvariantEntry`/`LoopInvariantPreserved`/`LoopExit`/`LoopDecreases`
(post-state preservation and `decreases' < decreases ∧ decreases' ≥ 0`), spec
`updates` or havoc, `break`/`continue` exit obligations, and nested loops;
try/catch/finally via `build_regions`, throw typing from labels and from a
summary's single `throws` type, catch-all and typed matching,
`IndeterminateHandler` on ambiguity, `ThrowHandler`, python `else` spans,
`FinallyEnter`/`FinallyExit` on every exit kind, top-level `Uncaught`, and
`may_throw` edges routed through the owning try or reported as possible
`Uncaught` when no handler exists; call contracts with argument substitution,
`CallPre`, frame havoc before the assumed postcondition, `CallPost` records and
`into_var` binding. Every status stays `Unknown` (`SolverUnavailable` or a
specific reason); `kernel/claims.rs` semantics are unchanged for graph claims.