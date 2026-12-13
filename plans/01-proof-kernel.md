# Phase 1 — Proof Kernel for Bounded Graph Properties

## 1. Goal and Deliverable

Build the core claim-checking kernel that operates on normalized CFGs from `FlowResult` without any solver. It must check the five claim kinds (`Reachable`, `Unreachable`, `GuardedReachability`, `NoUnauthorizedReach`, `CallOrder`) against the graph, return deterministic counterexample paths with source evidence, and propagate every budget cap as an explicit `Unknown` with the matching `IncompletenessReason`.

**Deliverable**: A working `codegraph_proof::check_proof(input) -> ProofOutput` that returns `Proved`, `Refuted`, or `Unknown` with structured evidence, counterexample, and completeness report. No Z3, no arithmetic.

## 2. Prerequisites

- Phase 0 signed off.
- `crates/codegraph-proof` compiles and its 10 tests pass.
- `crates/codegraph-graph` flow explorer and trace types are stable.

## 3. Current State in the Repository

| Component | Location | Status |
|-----------|----------|--------|
| `ProofIR`, `CFGNode`, `CFGEdge`, `ProofStepKind` | `crates/codegraph-proof/src/engine.rs` | ✅ Implemented |
| `normalize_flow_result` | `crates/codegraph-proof/src/engine.rs:??` | ✅ Builds CFG from `FlowResult` |
| `classify_marker` | `crates/codegraph-proof/src/engine.rs:??` | ✅ All markers |
| `find_matching_branch_end` / `find_matching_loop_header` | `crates/codegraph-proof/src/engine.rs:??` | ✅ Nesting-aware |
| `FlowData`, `TryRegion`, `CatchRegion`, `FinallyRegion` | `crates/codegraph-graph/src/flow/types.rs` | Available for try/catch/finally |
| `ExplorationBudget` | `crates/codegraph-graph/src/flow/types.rs` | 20k states, 50k steps, depth 32, 2 loop iter |
| `ProofChecker::check` | `crates/codegraph-proof/src/lib.rs` | ❌ Stub returning `Unknown` |
| Claim checking logic | — | ❌ Missing |

## 4. Work Breakdown

### 4.1 Split `engine.rs` into focused modules

```
crates/codegraph-proof/src/
  lib.rs              // re-exports only
  ir.rs               // ProofIR, CFGNode/Edge, validation, call sites, try regions
  kernel/
    mod.rs            // exports
    explore.rs        // worklist exploration with budgets
    claims.rs         // claim-specific checkers
  error.rs            // MalformedChain, UnsupportedFeature
  lib.rs              // ProofChecker::check() entry point
```

### 4.2 `ir.rs` — Proof IR and Validation

```rust
// Validation pass: marker stack machine
pub fn validate_chain(chain: &[u64]) -> Result<(), MalformedChain> {
    // if/else pairs: IF_TRUE ... IF_FALSE? ... BRANCH_END
    // loop/back pairs: LOOP ... LOOP_BACK
    // call pairs: CALL_ENTER ... CALL_EXIT
    // try/catch/finally: TRY_START ... TRY_END with CATCH_START/FINALLY_START
    // break/continue legality (inside a loop)
}

// NodeId: stable identity across chain positions
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId {
    pub func: SymbolId,
    pub chain_pos: u32,
}
```

### 4.3 `explore.rs` — Bounded Worklist Explorer

```rust
struct ExplorerState {
    node: NodeId,
    call_stack: Vec<CallFrame>,
    branch_decisions: Vec<(NodeId, bool)>, // node -> branch taken
    loop_iters: HashMap<NodeId, usize>,
    steps: usize,
    depth: usize,
}

// Worklist = Vec<ExplorerState> (DFS order by chain_pos)
fn explore(
    ir: &ProofIR,
    claim: &Claim,
    budget: ExplorationBudget,
) -> ExplorationResult {
    // DFS over CFG edges
    // Dedup: (frame_node_ids, branch_decisions, loop_iters)
    // Any budget cap -> return Unknown with matching IncompletenessReason
}
```

### 4.4 `claims.rs` — Claim Checkers

```rust
enum ClaimResult {
    Proved { witness: Vec<PathStep> },
    Refuted { counterexample: Vec<PathStep> },
    Unknown { reason: IncompletenessReason },
}

fn check_reachable(ir: &ProofIR, entry: NodeId, target: NodeId, budget: Budget) -> ClaimResult
fn check_unreachable(...) -> ClaimResult
fn check_guarded_reachability(ir: &ProofIR, entry: NodeId, target: NodeId, guards: &[NodeId], budget: Budget) -> ClaimResult
fn check_no_unauthorized_reach(ir: &ProofIR, entry: NodeId, sensitive: &[NodeId], authorized: &[NodeId], budget: Budget) -> ClaimResult
fn check_call_order(ir: &ProofIR, entry: NodeId, target: NodeId, required: &[NodeId], budget: Budget) -> ClaimResult
```

- **Universal claims** (`GuardedReachability`, `NoUnauthorizedReach`, `CallOrder`): DFS until a violating path is found → `Refuted` with that path. If all explored paths satisfy and exploration complete → `Proved`. If budget hit → `Unknown`.
- **Existential claims** (`Reachable`, `Unreachable`): first satisfying path → `Proved`/`Refuted`; exhaustive search without witness → opposite.

### 4.5 Counterexample Evidence

```rust
struct PathStep {
    step_kind: ProofStepKind,   // from TraceAction / FlowStepKind / Marker
    node_id: NodeId,
    file: String,
    line: u32,
    marker: Option<String>,
    condition: Option<String>,  // BranchLabel.label if present
}
```

Return the first violating path in DFS order.

### 4.5 `lib.rs` — Public Entry Point

```rust
pub async fn check_proof(input: ProofInput) -> Result<ProofOutput> {
    let flow = graph.flow(input.context.entry_id.unwrap()).await?;
    let ir = normalize_flow_result(&flow)?;
    validate_chain(&flow.chain)?;
    let result = match input.claim {
        Claim::GuardedReachability { ... } => explore(&ir, ...),
        ...
    };
    assemble_output(result, &ir)
}
```

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/ir.rs` | New — `ProofIR`, `NodeId`, `CFGNode`, `CFGEdge`, `CallSiteInfo`, `validate_chain` |
| `crates/codegraph-proof/src/kernel/explore.rs` | New — worklist explorer |
| `crates/codegraph-proof/src/kernel/claims.rs` | New — 5 claim checkers |
| `crates/codegraph-proof/src/error.rs` | New — `MalformedChain`, `UnsupportedFeature` |
| `crates/codegraph-proof/src/lib.rs` | `check_proof` replaces stub |

## 6. Algorithm Detail

**DFS with explicit branch decisions and budget tracking**

1. Start at `Entry` node (chain_pos 0).
2. Pop state from worklist (DFS: LIFO).
3. If `state.node == target`:
   - For `Reachable`: return `Proved` with path.
   - For `Unreachable`: continue (need to prove no path exists).
   - For universal: check if path satisfies claim; if violated, return `Refuted`.
4. For each outgoing edge:
   - Apply budget: if `steps >= max_steps` or `states >= max_states` or `depth > max_depth` or loop iter > cap → record `IncompletenessReason`, continue.
   - Dedup: key = (frame nodes, branch decisions, loop iters). Skip if seen.
   - Push successor state.
4. If worklist exhausted:
   - Universal claim + fully explored → `Proved`.
   - Existential claim without witness → opposite.
   - Any `Unknown` reason recorded → `Unknown`.

**Branch decision recording**: at `BranchIfTrue` node, fork two states:
- `branch_decisions.push((node, true))` for true edge
- `branch_decisions.push((node, false))` for false edge

**Loop iteration tracking**: at `LoopHeader`, `loop_iters[header]++`; if `> max_loop_iter`, take `LoopExit` edge only.

**Dedup key**: `(Vec<NodeId>, Vec<(NodeId, bool)>, HashMap<NodeId, usize>)`. This matches the graph explorer's `StateSignature` logic.

## 7. Test Plan

### Synthetic Fixtures (no index required)

| Fixture | Claims Tested |
|---------|---------------|
| Nested if/else (3 levels) | Guarded reachability, call order |
| Two call sites to same callee | Call-site identity, guarded reachability |
| Loop with break inside | `CallOrder`, `GuardedReachability` |
| Loop with continue | Loop iteration tracking |
| Throw inside try, caught | Exception paths, guarded reachability |
| Throw not caught, unwinds | Cross-function throw |
| Recursive call (self) | Abstracted recursion → `Unknown` |
| Unresolved external call | Missing contract → `Unknown` |
| Malformed chain (missing BRANCH_END) | Validation error |

### Golden JSON Cases

```json
// proved.json
{ "claim": "guarded_reachability", "status": "proved", "evidence": [{ "kind": "universal_witness", "paths_checked": 3 }] }

// refuted.json
{ "claim": "guarded_reachability", "status": "refuted", "counterexample": { "path": [...], "first_violation": "bypassed guard at line 42" } }

// unknown.json
{ "claim": "guarded_reachability", "status": "unknown", "completeness": { "reasons": ["StateCap"] } }
```

### Integration Tests (require index)

- `cargo test -p codegraph-graph --test trace_flow_tests` — assert existing 21 tests still pass
- `cargo test -p codegraph-proof` — new 10+ tests pass

## 8. Exit Gate

- `cargo test -p codegraph-proof` green (target ≥ 20 tests)
- No result claims arithmetic or runtime values
- Every budget cap produces a distinct `IncompletenessReason` in the output
- Deterministic counterexample: same input → same path

## 9. Risks

- **State explosion**: dedup key must be strong enough. Mitigation: reuse `StateSignature` from `codegraph-graph` if possible.
- **Cross-function throw semantics**: graph explorer has `catch_stack` unwind; kernel must mirror it or delegate to `trace_full_flow` evidence. Start with same structural logic.
- **Determinism**: DFS order must be stable (sort edges by `chain_pos`).

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `ir.rs` | ~400 |
| `kernel/explore.rs` | ~300 |
| `kernel/claims.rs` | ~250 |
| `error.rs` | ~80 |
| `lib.rs` updates | ~100 |
| Tests | ~500 |
| **Total** | **~1630** |

---

**Status**: Done (Phase 1 kernel and IR normalization landed in `crates/codegraph-proof`).

**Amendment (2026-12-13)**: `validate_chain` and branch normalization now treat the extractor's canonical `IF_TRUE … IF_FALSE … BRANCH_END` shape as one if/else. `IF_FALSE` is the else separator rather than a nested branch, the then-arm joins at `BRANCH_END`, and the else separator enters the else body. Before this fix, canonical if/else chains were rejected as malformed and their else bodies were unreachable.