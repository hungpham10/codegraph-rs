# Phase 7 — Counterexample Replay and User-Facing Proof UX

## 1. Goal and Deliverable

Turn a Z3 counterexample model into concrete, replayable evidence. The replay validates the branch decisions and call order against the graph (and optionally the sandbox), producing a `ReplayStatus` that tells the user how much trust to place in the counterexample.

**Deliverable**: `src/replay.rs` with model→concrete conversion, internal replay interface, optional sandbox adapter, and a human-readable report. Every refutation includes the failing obligation, model, concrete arguments, replay status, trace, and mismatch explanation.

## 2. Prerequisites

- Phase 6 gate passed (Z3 backend returns `Sat` with model).
- Phase 5 gate passed (all obligation kinds including loops, exceptions, contracts).
- `ReplayStatus` enum already declared in `lib.rs`: `Validated`, `StructuralOnly`, `Mismatch`, `NotAttempted`.

## 3. Current State in the Repository

| Component | Location | Notes |
|-----------|----------|-------|
| `ReplayStatus` | `crates/codegraph-proof/src/lib.rs` | `Validated`, `StructuralOnly`, `Mismatch { reason }`, `NotAttempted` |
| `Counterexample` | `crates/codegraph-proof/src/lib.rs` | `claim`, `path`, `assumptions`, `replay_status` |
| `codegraph-sboxes` sandbox | `crates/codegraph-sboxes/` | Cranelift JIT + Rhai mocks |
| `Trace` | `crates/codegraph-sboxes/src/trace.rs` | `mocks`, `conds`, `events`, `sequence()` |
| `Model` | `crates/codegraph-proof/src/solver/mod.rs` | `values: HashMap<String, ModelValue>` |

## 4. Work Breakdown

### 4.1 Model → Concrete Arguments

```rust
// crates/codegraph-proof/src/replay.rs
pub fn model_to_args(model: &Model, spec: &Spec) -> Vec<i64> {
    spec.params.iter().map(|(name, sort)| {
        let key = format!("param_{}", name);
        model.values.get(&key)
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
    }).collect()
}
```

For loop counters and branch atoms, extract from model and pass as part of the replay configuration (loop caps, branch policy).

### 4.2 Internal Replay Interface

```rust
// Trait for replay backends
pub trait Replayer {
    fn replay(&mut self, entry: SymbolId, args: &[i64], config: ReplayConfig) -> ReplayResult;
}

#[derive(Debug, Clone)]
pub struct ReplayConfig {
    pub branch_policy: BranchPolicy,  // if_true / if_false
    pub loop_cap: usize,
    pub max_steps: usize,
    pub expected_path: Vec<ProofStepKind>, // from counterexample
}

#[derive(Debug, Clone)]
pub struct ReplayResult {
    pub return_value: i64,
    pub trace: Trace,                 // mocks, conds, events, sequence
    pub path_match: bool,             // does observed path match expected?
    pub mismatch_reason: Option<String>,
}
```

### 4.3 Internal Graph-Based Replayer (fast, no external deps)

Walk the CFG using the concrete branch decisions from the model, recording the path:

```rust
fn graph_replay(ir: &ProofIR, model: &Model) -> ReplayResult {
    // At each BranchIfTrue node, read the decision atom from model
    // Follow the taken edge, record PathStep
    // At Call nodes, record mock call (no external execution)
    // Return StructuralOnly (no arithmetic execution)
}
```

This is fast, dependency-free, and validates the graph structure of the counterexample.

### 4.4 Optional Sandbox Adapter (validates mock order + branch decisions)

```rust
struct SandboxReplayer {
    module: SandboxModule,  // from codegraph-sboxes
}

impl Replayer for SandboxReplayer {
    fn replay(&mut self, entry: SymbolId, args: &[i64], config: ReplayConfig) -> ReplayResult {
        // Build mocks from environment models (Phase 3A)
        // Run sandbox with args, branch_policy, loop_cap
        // Compare sandbox.trace.events with expected_path
        // Return Validated / Mismatch / StructuralOnly
    }
}
```

**When to use which:**
- Default: Graph-based replayer → `StructuralOnly`
- User requests full replay + mocks configured → Sandbox adapter → `Validated` or `Mismatch`

### 4.5 Path Matching

```rust
fn validate_path(expected: &[ProofStepKind], observed: &Trace) -> (bool, Option<String>) {
    // Map sandbox.events (MockEvent, CondEvent) to ProofStepKind
    // Compare sequence; allow extra MockEvents for environment calls not in graph
    // Mismatch if branch decision differs or call order differs
}
```

### 4.6 Human-Readable Report

```rust
pub fn format_proof_report(output: &ProofOutput) -> String {
    // 1. One-line verdict: "Status: Refuted — guarded reachability claim bypasses guard at b.rs:42"
    // 2. Claim summary
    // 3. Counterexample path with file:line and condition
    // 4. Assumptions (provenance: graph_fact / user_contract / llm_model)
    // 4. Completeness (budget hits, unresolved calls, etc.)
    // 5. Replay status with trace
    // 6. How to cite this result in an LLM response
}
```

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/replay.rs` | New — `Replayer` trait, `GraphReplayer`, `SandboxReplayer`, `model_to_args`, path matching |
| `crates/codegraph-proof/src/lib.rs` | `ProofChecker::check` calls replayer on `Refuted`; `ProofOutput` includes report string |

## 6. Algorithm Detail

**On `Refuted` result:**
1. Extract concrete args from Z3 model.
2. Run graph-based replayer → `path_match` (true/false).
3. If user requested sandbox replay AND mocks available:
   - Run sandbox replayer with same args.
   - Compare sandbox trace to expected path.
   - Set `ReplayStatus` accordingly.
4. Assemble `Counterexample` with `replay_status`.
5. Generate human-readable report string.

## 7. Test Plan

| Test | Expectation |
|------|-------------|
| Graph replayer matches expected path | `path_match = true`, `StructuralOnly` |
| Graph replayer diverges (model error) | `path_match = false`, `Mismatch` |
| Sandbox replay validates mock order | `Validated` |
| Sandbox branch decision differs | `Mismatch { reason: "branch at line 42 took false, expected true" }` |
| Missing mocks → replay falls back to graph | `StructuralOnly` |
| Human report contains file:line for each step | Verified by test |

## 8. Exit Gate

- Every refutation includes a `Counterexample` with `replay_status`.
- Human-readable report is generated and included in `ProofOutput`.
- An LLM can cite the report as evidence.

## 9. Risks

- **Model extraction gaps**: Z3 model may not assign all atoms. Default to 0 for missing args.
- **Sandbox non-determinism**: Rhai mocks may have side effects. Use fresh mock state per replay.
- **Path equivalence**: The graph path and sandbox trace may differ structurally but be semantically equivalent. Accept structural-only when sandbox not configured.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `replay.rs` | ~400 |
| `lib.rs` integration | +80 |
| Tests | +200 |
| **Total** | **~480** |

---

**Status**: Not started. Depends on Phase 6 gate.