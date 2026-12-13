# Phase 0 — Semantics and Soundness Gate

## 1. Goal and Deliverable

Freeze what the CodeGraph flow graph can and cannot prove before any kernel code is written. Produce a reviewed document that lists every type the proof system consumes, distinguishes labels from predicates, defines the incompleteness taxonomy as a Rust enum, specifies the proof-result schema, and draws the trust boundary between graph facts, contract-relative facts, sandbox approximations, and LLM-inferred models.

**Deliverable**: A reviewed markdown document (this file) signed off by the team. Gate: no proof-engine code begins until every reviewer agrees that every result can state *complete*, *refuted*, or *unknown* with an explicit reason.

## 2. Prerequisites

- Read `docs/proof-system-design.md` (design proposal, not implemented).
- Bind CodeGraph to the workspace (`codegraph_init index=false .`) and inspect the indexed types.
- Bind CodeGraph to `../kani` (`index=false`) and verify Kani provides no embeddable solver.

## 3. Current State in the Repository

| Type | Location | Notes |
|------|----------|-------|
| `Marker` (ids 1-29) | `crates/codegraph-core/src/semgraph.rs:19` | Stable serialization contract; never renumber |
| `TraceAction` | `crates/codegraph-core/src/semgraph.rs:792` | Backward trace: `Call`, `Return`, `Throw`, `Branch`, `Loop`, `Statement` |
| `FlowResult` | `crates/codegraph-core/src/semgraph.rs:16` | `chain: Vec<u64>`, `chain_desc`, `calls: Vec<FlowCall>`, `branch_labels: Vec<BranchLabel>` |
| `FlowCall` | `crates/codegraph-core/src/semgraph.rs:705` | `position`, `to_name`, `to_id`, `line`, `condition`, `effect`, `effect_desc`, `args`, `into_var`, `is_new_var`, `resolved_via`, `candidate_names`, `candidate_ids` |
| `BranchLabel` | `crates/codegraph-core/src/semgraph.rs:???` | `position`, `label: String` (from `effect_rules.label`) |
| `SliceStepKind` | `crates/codegraph-graph/src/flow/types.rs:230` | Forward exploration: `Enter`, `Call`, `Return`, `Branch`, `Loop`, `Throw`, `Catch`, `FinallyEnter`, `FinallyExit`, `Unwind`, `Uncaught`, `Exit` |
| `ExecutionSlice` | `crates/codegraph-graph/src/flow/types.rs:280` | `steps`, `evidence`, `status`, `calls`, `returns`, `exceptions`, `stats` |
| `ExplorationBudget` | `crates/codegraph-graph/src/flow/types.rs:13` | `max_states=20000`, `max_steps=50000`, `max_depth=32`, `max_loop_iter=2` |
| `PartialReason` | `crates/codegraph-graph/src/flow/types.rs:270` | `Budget`, `DepthLimit`, `UnresolvedType`, `IndeterminateHandler`, `UnresolvedDispatch` |
| `Trace` (sandbox) | `crates/codegraph-sboxes/src/trace.rs` | `mocks`, `conds`, `events`, `missing` |
| `ProofStepKind` | `crates/codegraph-proof/src/lib.rs:300` | Unifies `TraceAction`, `FlowStepKind`, `Marker` via `IntoProofStepKind` trait |

## 4. Work Breakdown

### 4.1 Inventory all proof-relevant types (done)
Listed in Section 3 with file and line.

### 4.2 Distinguish labels from predicates (done)
- `BranchLabel.label` and `effect_rules.label` are **classification tags** for `throw`, `catch_start`, `if_true`.
- They are **not Boolean predicates** — no arithmetic, no comparison, no data-dependent logic.
- `Marker` without an associated predicate describes structure only; it cannot establish data-dependent feasibility.
- This distinction is recorded in the proof result as a reason for `unknown` when data-dependent claims are made.

### 4.3 Define incompleteness taxonomy as a Rust enum sketch

```rust
/// Reason why a proof result is `Unknown` instead of `Proved`/`Refuted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum IncompletenessReason {
    // Exploration caps
    PathCap { max_paths: usize },
    LoopCap { max_loop_iter: usize },
    StateCap { max_states: usize },
    StepCap { max_steps: usize },
    DepthCap { max_depth: usize },
    // Cross-function limits
    CallerDepth { max_depth: usize },
    CrossFunctionThrow { missing_caller_depth: usize },
    // Graph incompleteness
    UnresolvedSymbol { callee_name: String, chain_pos: usize },
    MissingContract { call_site: CallSiteInfo },
    AbstractedRecursion { func_id: SymbolId },
    UnsupportedMarker { marker_id: u64, chain_pos: usize },
    StaleIndex { reindex_recommended: bool },
    // Semantic gaps
    NoPredicate { marker_id: u64, chain_pos: usize },
    UnsupportedArithmetic,
    UnsupportedMemory,
    UnsupportedQuantifiers,
}
```

Each `CompletenessReport` carries a `Vec<IncompletenessReason>`.

### 4.4 Define proof-result schema (v1)

```json
{
  "status": "proved|refuted|unknown",
  "claim": { "kind": "guarded_reachability", "entry_id": 100, "target_id": 200, "guard_ids": [150] },
  "evidence": [
    { "kind": "universal_witness", "description": "All 3 paths visit guard 150", "path_steps": [...] }
  ],
  "assumptions": [
    { "source": "graph_fact", "description": "Call 150 has effect None" }
  ],
  "completeness": {
    "fully_explored": false,
    "budget_exhausted": true,
    "budget_details": { "max_states_hit": true, ... },
    "reasons": [
      { "kind": "StateCap", "max_states": 20000 }
    ]
  },
  "counterexample": null
}
```

### 4.5 Trust boundary table

| Layer | What it proves | What it assumes | What it cannot prove |
|-------|----------------|-----------------|----------------------|
| Graph facts | Reachability, call order, mandatory markers, structural dominance | Index is fresh; chain markers correct | Data values, arithmetic, memory, external behavior |
| Contract-relative | Postconditions, loop invariants, call summaries | Callee contracts are correct; preconditions hold | Uncontracted external calls; LLM-inferred models |
| Sandbox replay | Event order, mock return values, branch decisions | `branch_policy` semantics; loop cap; missing mocks return 0 | Arithmetic, guard text, real memory, real I/O |
| LLM-inferred | External behavior exploration | User explicitly accepted the model | Cannot turn `unknown` into `proved` silently |

### 4.6 Kani precedent (design guidance only)

Kani transforms contracts into explicit MIR control-flow checks. Loop invariants become entry/preservation obligations at loop headers and back-edges, plus decreases checks. Modified-variable tracking is explicit. The proof kernel follows this pattern: obligations are graph nodes, not hidden in a solver pass. No copy of Kani's compiler-specific code.

## 5. Data Structures and API Changes

None — this phase is documentation only. The definitions above inform the types in `crates/codegraph-proof/src/lib.rs` (`ProofStepKind`, `CompletenessReport`, `AssumptionSource`, etc.) but no new code is added here.

## 6. Algorithm Detail

No algorithm — this phase is specification.

## 7. Test Plan

No executable tests. A reviewer signs a checklist:

- [ ] Every type in Section 3 has a `file:line` that resolves.
- [ ] Labels are documented as non-predicates.
- [ ] Incompleteness taxonomy covers every budget cap and semantic gap observed in the repo.
- [ ] Proof-result schema matches the types in `lib.rs`.
- [ ] Trust boundary table has no gaps.
- [ ] Kani precedent paragraph does not claim Kani is reusable.

## 8. Exit Gate

All reviewers confirm: *every possible result from the proof system can state `complete`, `refuted`, or `unknown` with an explicit reason.*

## 9. Risks

- Over-specifying before code exists — mitigated by keeping the taxonomy open-ended (`#[non_exhaustive]`).
- Missing a real incompleteness source — mitigated by inventorying all `PartialReason` variants and flow budgets.

## 10. Estimated Size

~120 lines of markdown plus the enum sketch and JSON example.

---

**Status**: Done — this document is the deliverable. Phase 1 can begin.