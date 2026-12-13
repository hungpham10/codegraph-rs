# Phase 2 — Flow API Integration: Completeness Metadata

## 1. Goal and Deliverable

Make `explore_flow`, `explore_flow_paths`, and `trace_full_flow` return proof-grade completeness metadata so the proof kernel (Phase 1) and the MCP tool (Phase 3) can cite exact truncation reasons. No result that hit a cap may be read as complete.

**Deliverable**: Updated `ExplorationBudget`, `PartialReason`, `ExecutionSlice`, and `FullFlowPath` responses that echo the caps used and the reason for any early termination. MCP responses must include this metadata.

## 2. Prerequisites

- Phase 1 gate passed (proof kernel returns `Proved`/`Refuted`/`Unknown` with `IncompletenessReason`).
- `crates/codegraph-graph` flow explorer and trace types are stable.

## 3. Current State in the Repository

| Type | Location | Notes |
|------|----------|-------|
| `ExplorationBudget` | `crates/codegraph-graph/src/flow/types.rs:13` | `max_states=20000`, `max_steps=50000`, `max_depth=32`, `max_loop_iter=2` |
| `PartialReason` | `crates/codegraph-graph/src/flow/types.rs:270` | `Budget`, `DepthLimit`, `UnresolvedType`, `IndeterminateHandler`, `UnresolvedDispatch` |
| `SliceStatus` | `crates/codegraph-graph/src/flow/types.rs:280` | `Complete`, `Partial { reason: PartialReason }` |
| `ExecutionSlice` | `crates/codegraph-graph/src/flow/types.rs:280` | `steps`, `evidence`, `status`, `calls`, `returns`, `exceptions`, `stats` |
| `FullFlowPath` | `crates/codegraph-graph/src/lib.rs` | `steps: Vec<FlowStep>`, `ended_with: PathEnding` |
| `PathEnding` | `crates/codegraph-core/src/semgraph.rs:810` | `Returned`, `Threw`, `Asserted`, `DepthLimit`, `PathLimit` |
| `trace_full_flow` | `crates/codegraph-graph/src/lib.rs:3139` | `max_depth`, `max_paths`, `max_loop_iter` |

## 4. Work Breakdown

### 4.1 Extend `PartialReason` (add missing cap reasons)

```rust
// crates/codegraph-graph/src/flow/types.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartialReason {
    Budget,              // existing: max_states or max_steps hit
    DepthLimit,          // existing: max_depth hit
    LoopCap,             // NEW: max_loop_iter hit inside a function
    CallerDepth,         // NEW: max_depth hit in trace_full_flow caller chain
    PathCap,             // NEW: max_paths hit
    UnresolvedType,      // existing
    IndeterminateHandler,// existing
    UnresolvedDispatch,  // existing
}
```

### 4.2 Add `FlowLimits` echo to `ExecutionSlice`

```rust
// crates/codegraph-graph/src/flow/types.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowLimits {
    pub max_states: usize,
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_loop_iter: usize,
    pub max_paths: usize,       // for explore_flow_paths
    pub hit: Vec<PartialReason>, // which caps were hit
}

impl ExecutionSlice {
    pub limits: Option<FlowLimits>,
}
```

When the explorer stops early, `status = Partial { reason }` **and** `limits.hit` lists the reasons.

### 4.3 Update `trace_full_flow` response

`FullFlowPath` already has `ended_with: PathEnding`. Add a `limits` field echoing the parameters and which cap stopped the trace.

```rust
// crates/codegraph-core/src/semgraph.rs (PathEnding stays)
// New struct in codegraph-graph for the trace response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceLimits {
    pub max_depth: usize,
    pub max_paths: usize,
    pub max_loop_iter: usize,
    pub hit: Vec<PartialReason>,
}
```

### 4.4 Preserve path identity through interprocedural expansion

Ensure `CallSiteRef.chain_pos` and `TransitionEvidence` survive `explore_flow_paths` expansion so the proof kernel can cite the exact chain position of a call or branch.

### 4.5 MCP Response Update

`codegraph_explore_flow` and `codegraph_trace_full_flow` responses already go through `format_response`. Add the new fields to the JSON output (they will appear automatically via Serialize if the structs are updated).

## 5. Data Structures and API Changes

| File | Change |
|------|--------|
| `crates/codegraph-graph/src/flow/types.rs` | Add `LoopCap`, `CallerDepth`, `PathCap` to `PartialReason`; add `FlowLimits` to `ExecutionSlice` |
| `crates/codegraph-graph/src/flow/engine.rs` | Record which caps were hit; populate `FlowLimits` on early exit |
| `crates/codegraph-graph/src/lib.rs` (`trace_full_flow`) | Add `TraceLimits` to response or extend `FullFlowPath` |
| `crates/codegraph-api/src/lib.rs` | Update `explore_flow` / `explore_flow_paths` signatures if needed (prefer adding optional field) |

## 6. Algorithm Detail

No new algorithm. In `engine.rs` exploration loop, track which budget check caused the early exit:

```rust
if states_explored >= budget.max_states {
    state.partial = Some(PartialReason::Budget);
    limits.hit.push(PartialReason::Budget);
    break;
}
if state.frames.len() > budget.max_depth {
    state.partial.get_or_insert(PartialReason::DepthLimit);
    limits.hit.push(PartialReason::DepthLimit);
    // don't break — record and continue? No, push as partial and continue
}
```

At `trace_full_flow`, distinguish caller-depth truncation from loop truncation.

## 7. Test Plan

### Unit Tests (crates/codegraph-graph)

- `trace_flow_tests.rs` additions:
  - `test_loop_cap_reported`: loop with 5 iterations, `max_loop_iter=2` → `PartialReason::LoopCap` in response
  - `test_caller_depth_cap`: trace with `max_depth=2` but chain needs 4 → `PartialReason::CallerDepth`
  - `test_path_cap`: `explore_flow_paths` with `max_paths=1` on a function with 3 distinct paths → `PartialReason::PathCap`
  - Assert `ExecutionSlice.limits.hit` contains the expected reason

### Integration Tests

- `cargo test -p codegraph-graph --test trace_flow_tests` — all 21 existing tests + new ones pass
- `cargo test -p codegraph-proof` — proof kernel still reads the new fields correctly

## 8. Exit Gate

- A capped response **cannot** be read as complete: `status = Partial { reason }` **and** `limits.hit` non-empty.
- `cargo test --workspace` green.
- No breaking change to existing response shapes (only additive fields).

## 9. Risks

- **Response bloat**: `FlowLimits` is small (5 integers + 5 enum variants). Acceptable.
- **Breaking MCP clients**: additive JSON fields only; `format_response` omits defaults. Safe.
- **Performance**: tracking hit reasons is O(1) per check. Negligible.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `types.rs` | +50 |
| `engine.rs` | +40 |
| `lib.rs` (trace) | +30 |
| Tests | +200 |
| **Total** | **~320** |

---

**Status**: Completed (2026-12-13).

Landed:
- `flow/budget.rs` is the single `ExplorationBudget`; `flow/types.rs` re-exports it.
- `PartialReason` gained `LoopCap`, `CallerDepth`, `PathCap`.
- `FlowLimits` and `FlowCompleteness` were moved to `codegraph-core` so both `ExecutionSlice` and `FullFlowPath` can carry the same metadata; `codegraph-graph::flow` re-exports them.
- `ExecutionSlice.completeness` is populated by the explorer; truncation records `PathCap`, budget exhaustion records `Budget`, and `complete` stays visible in MCP minimal/medium payloads.
- `explore_flow` and `explore_flow_paths` merged into `explore_flow(entry, budget, max_paths: Option<usize>) -> Vec<ExecutionSlice>`; `codegraph-api` and both MCP tools updated; graph tests and the flow bench updated.
- Phase 3 completed the backward half: `explore_flow_to` returns `ExecutionSlice` with `FlowCompleteness`, records `CallerDepth` and `LoopCap`, and `trace_full_flow` is a projection of the shared explorer.
- `FullFlowPath` now carries `completeness: Option<FlowCompleteness>` (serde default). `trace_full_flow` fills it from the projected slice, so per-cap metadata is no longer lost on the legacy path shape.

Scope notes:
- `FullFlowPath.ended_with` remains the coarse legacy summary (`Returned`/`Threw`/`DepthLimit`/`PathLimit`); `completeness` is the authoritative source for which caps were hit.
- Semantic (predicate) completeness is intentionally out of scope and belongs to later phases.