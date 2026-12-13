# Phase 3 — One shared flow, one flow tool, `codegraph_proof`

## 1. Goal and Deliverable

Collapse the two flow implementations into one explorer, expose a single MCP flow tool for both directions, delete hidden tool aliases, and register `codegraph_proof` against the real kernel.

**Deliverable**

- `FlowExplorer` is the only search engine. `run_flow_sim`, `dfs_call_paths_to_target`, `SimFrame`, `SimState`, and `state_key` are deleted.
- `GraphIndex::trace_full_flow` is a projection of `GraphIndex::explore_flow_to` to `Vec<FullFlowPath>`, kept for GraphQL and existing API callers.
- `codegraph_explore_flow` takes `entry_id` (forward) or `target_id` (backward) and returns `{direction, paths}` where every path carries `FlowCompleteness`.
- Every `hidden_tool` alias is gone, including `codegraph_trace_full_flow`, `codegraph_explore_flow_paths`, the `*_stats` aliases, the pattern aliases, and the duplicate `codegraph_graphdoc_ingest_dir`.
- `codegraph_proof` is a visible tool that runs `ProofChecker::check_with_flow` and returns `proved` / `refuted` / `unknown` with evidence, counterexample, and completeness.

## 2. Prerequisites

- Phase 1 kernel: `ProofChecker::check_with_flow(&ProofInput, &FlowResult)`.
- Phase 2 forward completeness: `ExecutionSlice.completeness` already populated.
- `crates/codegraph-proof` compiles and its tests pass.

## 3. Current State After This Phase

| Component | Location | Status |
|---|---|---|
| Shared explorer | `crates/codegraph-graph/src/flow/engine.rs` | forward + multi-start backward |
| Backward entry | `crates/codegraph-graph/src/flow/mod.rs` → `explore_flow_to` | caller walk + goal filter |
| Legacy projection | `crates/codegraph-graph/src/lib.rs` → `trace_full_flow` | no search of its own |
| MCP flow tool | `crates/codegraph-mcp/src/tools.rs` → `codegraph_explore_flow` | one tool, two directions |
| Proof tool | `crates/codegraph-mcp/src/tools.rs` → `codegraph_proof` | visible, 38th visible tool |
| Proof tests | `crates/codegraph-mcp/src/proof_tests.rs` | reachable proved, unreachable refuted, budget unknown |

## 4. Work Breakdown

### 4.1 Shared explorer

- `FlowExplorer::explore_from_starts(starts)` runs the existing worklist from each start and returns all finished slices, richest first.
- `GraphIndex::explore_flow_to(target, budget, max_paths)` resolves callers with `callers(target, max_depth)`, detects truncation by comparing against `callers(target, max_depth + 1)`, starts from the callers (or from the target when none exist), and drops slices that never contain the target.
- Caps use the existing `PartialReason` values. `CallerDepth` comes from the caller walk, `LoopCap` from the explorer loop bound, `PathCap` from `max_paths` truncation, `Budget` from state/step caps.
- `on_continue` now charges the loop iteration cap, because `continue` skips `LOOP_BACK`.
- `on_switch_start` forks one state per `SWITCH_CASE`; previously only the first case ran.
- An unmatched handler in an intermediate frame no longer marks the slice `IndeterminateHandler`; only the frame that gives up does.
- A bare `catch` / untyped macro handler matches an untyped throw.
- Unresolved calls keep the call record's name in the step (`cleanup`, `ereport`, ...) instead of an empty symbol name.
- A self id at a non-entry chain position is a statement placeholder, not a recursive call.

### 4.2 Backward projection

`trace_full_flow(target_id, max_depth, max_paths, max_loop_iter)` builds a budget from those arguments, calls `explore_flow_to`, and maps each slice:

- `SliceStepKind` → `TraceAction`
- last `Uncaught` / `Throw` step → `PathEnding::Threw`
- `Partial { PathCap }` → `PathLimit`
- other partials → `DepthLimit`
- complete → `Returned`
- `call_site.chain_pos` → `call_pos`; `call_site.into_var` → `into_var`

Test assertions that encoded simulator-only ownership of Call steps now read the callee-side Call (the shared engine's attribution) while keeping the same call-site identity checks.

### 4.3 One MCP flow tool

`codegraph_explore_flow`:

| Argument | Meaning |
|---|---|
| `entry_id` | forward; default `max_depth` 32, `max_paths` 1, `max_loop_iter` 2 |
| `target_id` | backward; default `max_depth` 5, `max_paths` 50, `max_loop_iter` 1 |
| both / neither | `Error::Invalid` |

Response: `{ "direction": "forward"|"backward", "paths": [ExecutionSlice] }`.

The `codegraph_trace_full_flow` tool and match arm are removed.

### 4.4 Hidden aliases removed

Deleted from `tool_defs()` and dispatch:

- `codegraph_explore_flow_paths`
- `codegraph_graphcode_stats`, `codegraph_graphdoc_stats`, `codegraph_graphbin_stats`
- `codegraph_graphdoc_ingest_dir` (hidden alias and the second visible registration)
- `codegraph_graphdoc_mine_patterns`, `codegraph_graphdoc_list_patterns`

`ToolDef` no longer has `hidden` / `canonical`; `dispatch_doc_stats` is deleted.

### 4.5 `codegraph_proof`

- Argument `claim` uses the kernel's serde shape: `{ "kind": "...", "data": {...} }`.
- Optional `budget` (`max_states`, `max_steps`, `max_depth`, `max_loop_iter`) and `file`.
- `ProofInput.budget` / `ir::ExplorationBudget` use `#[serde(default)]`, so a partial budget fills the rest from defaults.
- Dispatch calls `api.flow(claim.entry_id())` and then `ProofChecker::new().check_with_flow`.
- `format_response` keeps `fully_explored` and `budget_exhausted` even when false, because they carry the unknown verdict.

## 5. Data Structures and API Changes

| File | Change |
|---|---|
| `crates/codegraph-graph/src/flow/engine.rs` | `explore_from_starts`, switch forking, continue cap, handler and unresolved-name fixes |
| `crates/codegraph-graph/src/flow/mod.rs` | `explore_flow_to` |
| `crates/codegraph-graph/src/flow/resolve.rs` | bare catch matches untyped throw |
| `crates/codegraph-graph/src/lib.rs` | delete simulator; `trace_full_flow` projection; `slice_to_full_flow_path` |
| `crates/codegraph-api/src/lib.rs` | `explore_flow_to` |
| `crates/codegraph-mcp/src/tools.rs` | merged flow tool, hidden aliases removed, `codegraph_proof` |
| `crates/codegraph-mcp/src/proof_tests.rs` | new fixture-based tests |
| `crates/codegraph-mcp/src/response_tests.rs` | 38 visible tools; alias test removed |
| `crates/codegraph-proof/src/ir.rs` | budget serde defaults |

## 6. Algorithm Detail

Backward reachability is not a reverse graph walk. It is the forward explorer run from the caller frontier, with a filter on the goal symbol:

```text
callers = callers(target, max_depth)
slices  = explore_from_starts(callers or [target])
keep    = slices where any step.symbol == target
```

This keeps one region model, one exception engine, and one completeness shape for both directions.

## 7. Test Plan

- `crates/codegraph-graph/tests/trace_flow_tests.rs` — 21 pass on the shared explorer.
- `crates/codegraph-graph/tests/flow_explore_tests.rs` — 13 pass.
- `crates/codegraph-graph/tests/flow_exception_tests.rs` — 12 pass.
- `crates/codegraph-extract/tests/effects_config.rs` — PG_TRY/PG_CATCH end-to-end passes.
- `crates/codegraph-mcp/src/proof_tests.rs` — proved, refuted with counterexample, unknown on `max_states: 0`.
- `crates/codegraph-mcp` response tests — 38 visible tools, all advertise `detail`/`format`.

## 8. Exit Gate

- `rg run_flow_sim|dfs_call_paths_to_target` under `crates/` is empty.
- `tools/list` has one flow tool, no aliases, and `codegraph_proof`.
- Forward and backward capped slices both expose `completeness.complete == false` with reasons.
- `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- `cargo test -p codegraph-graph --test trace_flow_tests`, `--test flow_explore_tests`, `-p codegraph-mcp`, `-p codegraph-proof`.

## 9. Risks

- Breaking rename: clients calling `codegraph_trace_full_flow` or the doc/binary `*_stats` aliases must switch to `codegraph_explore_flow {target_id}` / `codegraph_status`.
- Backward output is now `ExecutionSlice`, not `FullFlowPath`; GraphQL keeps the old shape through the projection.
- Backward tool defaults (5 caller hops, 50 paths, 1 loop iteration) differ from forward defaults; documented in the tool description.

## 10. Estimated Size

| Area | Lines |
|---|---|
| Explorer + backward entry | ~260 |
| Projection + simulator deletion | ~-500 |
| MCP merge + aliases + proof | ~180 |
| Tests | ~160 |
| Docs/plans | ~120 |
