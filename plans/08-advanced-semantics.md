# Phase 8 — Advanced Semantics and Optimization

## 1. Goal and Deliverable

A backlog of advanced features that each require their own design review before implementation. This phase is **not a green light** — it is a catalog of known next steps with clear scope and entry criteria.

**Deliverable**: A living document (this file) that tracks each item's status, dependencies, and review requirements.

## 2. Prerequisites

- Phases 6 and 9 gates passed (Z3 constraint layer complete; review-lifecycle skills integrated).
- Phase 7 is independent and may proceed in parallel or later; backlog items may depend on Phase 7 replay stability where noted.
- No item here is implemented without a separate design review.

## 3. Catalog

### 8.1 Typed Heap, Pointers, Arrays, Structs

- **Goal**: Memory-safety obligations and data-structure proofs.
- **Requires**: Typed `Sort` extensions (`Ptr { pointee: Sort }`, `Array { elem: Sort, len: Option<Expr> }`, `Struct { fields: Vec<(String, Sort)> }`), memory model in `symbolic.rs` (allocation, load, store, aliasing).
- **VC kinds**: `MemorySafety`, `Load`, `Store`, `Alias`, `Modifies`.
- **Review needed**: Memory model choice (separation logic vs. region-based vs. flat), alias analysis precision.

### 8.2 Quantifiers and Solver Capability Negotiation

- **Goal**: `Forall`/`Exists` in specs; solver reports supported logics.
- **Requires**: `Expr::Forall`, `Expr::Exists` in `spec.rs`; Z3 quantifier patterns (`Pattern`); solver capability query at startup.
- **Review needed**: Quantifier instantiation strategy (E-matching, MBQI), decidability boundaries.

### 8.3 Invariant Inference and Effect-Aware Summaries

- **Goal**: Synthesize loop invariants from Rhai mocks or graph patterns; summarize callee effects automatically.
- **Requires**: Integration with `codegraph-sboxes` mocks; `[[effect_rules]]` as summary sources; maybe ML-based heuristic.
- **Review needed**: Soundness of inferred invariants (must be validated as obligations, never assumed).

### 8.4 Incremental Proof Caching

- **Goal**: Reuse VCs and proof results across edits.
- **Key**: `(graph_hash, spec_hash, solver_config_hash)` → cached VC set + results.
- **Invalidation**: graph change (index version), spec change, solver upgrade.
- **Storage**: SQLite table in `.codegraph/` or in-memory with optional persistence.
- **Review needed**: Cache invalidation correctness; cache size bounds.

### 8.5 Diff-Scoped Proving

- **Goal**: Only re-prove changed functions and affected callers.
- **Input**: `codegraph_graphcode_diff` output (touched symbols, call-site changes).
- **Algorithm**: Compute transitive callers of changed symbols; re-run proof kernel only on affected subgraph; propagate `Proved`/`Refuted`/`Unknown` up.
- **Review needed**: Soundness of diff scoping (what if a callee's contract changed but its signature didn't?).

### 8.6 Parallel Obligation Solving

- **Goal**: Solve independent VCs in parallel with deterministic aggregation.
- **Algorithm**: Partition VCs by SCC in call graph; solve each partition in rayon thread pool; aggregate results (all `Proved` → `Proved`, any `Refuted` → `Refuted`, any `Unknown` → `Unknown`).
- **Determinism**: Fixed thread count, fixed partition order, fixed Z3 random seed.
- **Review needed**: Determinism proof; resource limits per thread.

## 4. Entry Criteria per Item

| Item | Minimum Preconditions |
|------|----------------------|
| 8.1 Heap | Phase 6 Z3 backend stable; memory model paper reviewed |
| 8.2 Quantifiers | Z3 quantifier support verified on target queries |
| 8.3 Inference | Phase 3A environment models proven sound; mocks sufficient |
| 8.4 Caching | Phase 7 replay stable; graph hashing deterministic |
| 8.5 Diff | `codegraph_graphcode_diff` output stable and complete |
| 8.6 Parallel | Phase 6 solver thread-safe; determinism test suite |

## 5. Gate per Item

Each item gets its own:
- Design review (async, documented in this file)
- Implementation branch
- Test plan with passing/failing fixtures
- Gate: `cargo test --workspace` green + dedicated tests pass

## 5. Risks

- **Scope creep**: This phase is open-ended. The gate per item prevents unbounded work.
- **Solver coupling**: Z3-specific features (quantifier patterns, tactics) reduce portability. Keep solver trait abstract.
- **Performance**: Parallel solving + caching must not increase latency for single-VC queries.

## 6. Estimated Size

Open-ended — each item is a separate effort.

---

**Status**: Backlog only. No implementation until individual design review passes.