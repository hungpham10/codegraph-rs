# Phase 7b — Sandbox-Backed Counterexample Replay

## 1. Goal and Deliverable

Integrate the Cranelift JIT + Rhai sandbox (`codegraph-sboxes`) as an optional
replay backend for refuted spec obligations. When enabled and a refuted
obligation has converted arguments, the MCP proof dispatch compiles the entry
function + its in-flow callees, runs the sandbox with the model's concrete
arguments, compares the observed trace against the structural path and the
model's `$ret` assignment, and upgrades the obligation's `SpecCounterexample`
status from `StructuralOnly` to `Validated` (full match) or `Mismatch` (first
divergence). The graph `Counterexample` and the structural replay remain
unchanged; `Validated` is explicitly documented as **not** verifying
fixed-width arithmetic — it certifies path/mock/decision fidelity under the
i64 ABI, plus the return value when the solver model assigns `$ret`.

**Deliverable**: New types in `crates/codegraph-proof/src/replay.rs`
(`SandboxObservation`, `ObservedStep`, `apply_sandbox_replay`,
`sandbox_args`), a shared `sandbox_group_ids` helper in `codegraph-api`,
MCP proof dispatch wiring under `ProofInput.sandbox_replay`, report refresh,
and docs caveats. No new MCP tool; one new schema property on
`codegraph_proof`.

## 2. Prerequisites

- Phase 7 gate passed (structural replay + proof report in `codegraph-proof`).
- `solver-z3` feature enabled at build time (refuted obligations need a Z3
  model; `NullBackend` never produces one).
- Mocks present (files under `[sandbox] mock_dirs` or inline via MCP request);
  otherwise the sandbox adapter is not invoked and the obligation keeps its
  structural replay result.
- Rust toolchain with Cranelift JIT dependencies (`cranelift-jit`,
  `cranelift-native`).

## 3. Current State in the Repository (verified)

| Component | Location | Notes |
|-----------|----------|-------|
| `ReplayStatus`, `SpecCounterexample`, `GraphReplayer`, `attach_to_spec_proof` | `crates/codegraph-proof/src/replay.rs` | Structural replay only; `Validated` exists, unused |
| `VcOutcome.replay: Option<SpecCounterexample>` | `crates/codegraph-proof/src/vc.rs` | serde-default, omitted when `None` |
| `ProofOutput.report: Option<String>` | `crates/codegraph-proof/src/lib.rs` | Present only when spec supplied |
| `SandboxModule::compile_with_mocks`, `SandboxModule::run`, `Trace` | `crates/codegraph-sboxes/src/lib.rs` | Cranelift JIT + Rhai mocks |
| `Trace { mocks, conds, events, missing }` | `crates/codegraph-sboxes/src/trace.rs` | `CondEvent { kind, idx, result }` |
| `SboxConfig::load`, `BranchPolicy` | `crates/codegraph-sboxes/src/config.rs` | `[sandbox] mock_dirs/loop_cap/branch_policy` |
| `dispatch_sandbox`, `codegraph_core::is_marker` | `crates/codegraph-mcp/src/tools.rs` | Group = entry + resolvable callees |
| `GraphApi::index().await -> Arc<GraphIndex>` | `crates/codegraph-api/src/lib.rs` | Shared index accessor |
| `codegraph-mcp` features | `crates/codegraph-mcp/Cargo.toml` | `solver-z3` + `codegraph-sboxes` deps |

## 4. Work Breakdown

### 4.1 Neutral observation types and application (proof crate)

```rust
// crates/codegraph-proof/src/replay.rs

/// One observed step during a sandbox run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObservedStep {
    Cond { kind: CondKind, outcome: bool },
    Call { callee: String },
}

/// Control-flow condition kind as observed by the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CondKind {
    If,
    Loop,
    Switch,
}

/// Complete sandbox observation for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxObservation {
    pub steps: Vec<ObservedStep>,
    pub missing: Vec<String>,
    pub return_value: Option<i64>,
}

/// Convert converted arguments to sandbox i64 ABI.
/// Bool → 1/0; Int → i64::try_from; BitVec → value if ≤ i64::MAX else error.
pub fn sandbox_args(args: &[ConvertedArg]) -> Result<Vec<i64>, ConversionError> { ... }

/// Apply sandbox observation to a spec proof.
/// Upgrades SpecCounterexample.status to Validated or Mismatch; otherwise
/// leaves StructuralOnly/NotAttempted with a reason.
pub fn apply_sandbox_replay(
    proof: &mut SpecProof,
    ir: &ProofIR,
    spec: &Spec,
    obs: &SandboxObservation,
    group_ids: &[u64],
) { ... }
```

- `ObservedStep` and `CondKind` are neutral (no `codegraph-sboxes` import).
- `sandbox_args` is the only place Int/BitVec widths are checked against
  i64 range; out-of-range → `ConversionError` (status → `NotAttempted`).
- `apply_sandbox_replay` compares `obs.steps` against the structural path
  of the first refuted outcome with a structural path (and converted args).
  Comparison rules (see §6): missing mocks → `NotAttempted`; then mock
  sequence + `If` decisions against structural path; then `$ret` check when
  the model assigns it; first divergence → `Mismatch`; full match →
  `Validated` with `checks` listing exactly what was compared.

### 4.2 Shared group-ids helper (API crate)

```rust
// crates/codegraph-api/src/lib.rs

/// Extract the set of symbol ids that the sandbox should compile: the entry
/// plus every *resolvable* callee appearing in the entry's flow chain.
/// Uses `codegraph_core::is_marker` to filter marker elements.
pub async fn sandbox_group_ids(
    index: &GraphIndex,
    entry_id: u64,
) -> Result<Vec<u64>> { ... }
```

- Identical to the group construction in `dispatch_sandbox`; extracted so
  both MCP replay and the CLI can reuse it.

### 4.3 MCP proof dispatch wiring

In `codegraph-mcp/src/tools.rs`, `codegraph_proof` handler:

- Add serde-defaulted `ProofInput.sandbox_replay: Option<SandboxReplayInput>`:
  `enabled: bool`, `mocks: map<string, string>` (inline, wins over
  config files), optional `branch_policy`, optional `loop_cap`.
- After `check_with_flow` when `spec` is present:
  1. Find the first refuted outcome with `replay.args.is_some()` and
     `replay.status == StructuralOnly`.
  2. If `sandbox_replay.enabled` and args present:
     - `idx = api.index().await; group = sandbox_group_ids(&idx, entry_id).await;`
     - `config = SboxConfig::load(root).unwrap_or_default();` merge inline
       mocks, override `branch_policy`/`loop_cap` if provided.
     - `compile_with_mocks(&idx, &group, &config, &inline_mocks).await?`
     - `sandbox_args(replay.args) -> Result<Vec<i64>>`; on error record
       `NotAttempted { reason }` and skip.
     - `module.run(&call_args) -> (ret, trace);`
     - `Trace → SandboxObservation` (filter `CondKind::Loop`; filter calls
       whose `callee_id` is in `group`; observe `ret` as `return_value`).
     - `apply_sandbox_replay(&mut spec_proof, &ir, spec, &obs, &group);`
     - Refresh `output.report` via `format_proof_report`.

### 4.4 Report updates

`format_proof_report` adds a sandbox section for each outcome with
`replay.status` in `{Validated, Mismatch, NotAttempted}`:
```
Sandbox:
  policy: if_true
  loop_cap: 1
  args: [42]
  observed_sequence: ["if:true", "call:target", "if:false", "return"]
  observed_return: 0
  missing: []
  checks: ["path", "mock_order", "branch_decisions", "return_value"]
  verdict: Validated
  reason: "trace matches structural path and model return value"
```
If the model has no `$ret` assignment, `checks` omits `return_value`,
the observed return is still printed, and the reason says "return was not
verified". The report keeps the "not arithmetic/proof of safety" caveat
and states that `validated` covers path/mock/decision fidelity under the
i64 ABI, plus the return value only when listed.

### 4.5 Docs

`docs/codegraph.md` proof section: add the forward-looking caveat
(prepared in Phase 7 plan) next to the existing replay paragraph.

## 5. Data Structures and API Changes

| File | Change |
|------|--------|
| `crates/codegraph-proof/src/replay.rs` | + `ObservedStep`, `CondKind`, `SandboxObservation`, `sandbox_args`, `apply_sandbox_replay` |
| `crates/codegraph-proof/src/lib.rs` | re-export new replay types |
| `crates/codegraph-proof/src/vc.rs` | `SpecCounterexample.status` gains `Validated` via attachment |
| `crates/codegraph-api/src/lib.rs` | + `sandbox_group_ids` helper |
| `crates/codegraph-mcp/src/tools.rs` | `ProofInput.sandbox_replay` schema; MCP wiring in proof dispatch |
| `docs/codegraph.md` | one forward-looking caveat paragraph |

## 6. Algorithm Detail

**On a refuted obligation with converted args and `sandbox_replay.enabled`:**

1. `sandbox_args(converted_args) -> Result<Vec<i64>>` — fails on
   out-of-range Int/BitVec; error → `NotAttempted`, skip.
2. Build group via `sandbox_group_ids(index, entry_id)`.
3. `SboxConfig::load(root)`; merge inline mocks from request (inline wins
   over config file mock dirs per `compile_with_mocks`); override
   `branch_policy`/`loop_cap` if provided.
4. `compile_with_mocks(index, group, config, inline_mocks).await?`
5. `module.run(&call_args) -> (ret, trace)`.
6. Convert `Trace -> SandboxObservation`:
   - `CondEvent { kind, idx, result }` → `ObservedStep::Cond { kind,
     outcome }` (filter `CondKind::Loop`; `Switch` stays).
   - `MockEvent { callee, args, result }` → `ObservedStep::Call { callee }`
     only if `callee_id` is NOT in `group_ids` (real calls are compiled,
     not mocked).
   - `ret` → `return_value: Some(ret)`.
   - `trace.missing` → `missing`.
7. `apply_sandbox_replay(proof, ir, spec, obs, group)`:
   a. Let `structural_path = outcome.replay.path` (already `StructuralOnly`).
   b. Compare `obs.steps` against `structural_path`:
      - If `missing` non-empty → `NotAttempted { missing }`, stop.
      - Walk both sequences; filter `structural_path` to `If`/`Call` steps.
      - Strict ordered equality of mock-call names and `If` outcomes.
        Divergence → `Mismatch { detail }`.
      - If model assigns `$ret` (lookup `ret` assignment in the obligation's
         model), compare `obs.return_value` vs model `$ret`; mismatch →
         `Mismatch { detail: "return mismatch: observed 0, modeled 1" }`.
      - Full match → `Validated` with `checks = ["path", "mock_order",
         "branch_decisions", "return_value"]` (omit `return_value` if
         model has no `$ret`).
   c. Update `SpecCounterexample.status`; keep `args` and `path` from
      structural replay; set `reason` if `Mismatch`/`NotAttempted`.
8. Refresh `output.report = format_proof_report(...)` for the whole proof.

**Branch-policy v1** (compute structural `IF` decisions):
- No `If` steps on path → follow config policy.
- All true / all false → force matching policy (config conflict →
  `NotAttempted { reason: "branch policy conflict" }`).
- Mixed true/false → `NotAttempted { reason: "mixed branch outcomes require mixed policy" }`.

**Loop cap**: require `loop_cap = 1` when `LOOP` tokens appear on the
structural path (single-iteration structural walk matches). Paths with
`Switch` or `Try`/`Catch`/`Finally` markers stay `NotAttempted`.

## 7. Test Plan

**Unit (proof crate, no solver):**
- `sandbox_args`: Bool/Int/BitVec in-range; Int overflow → error; BitVec > i64 → error.
- `sandbox_args` with model missing `$ret` returns args without it.
- `apply_sandbox_replay` with missing mocks → `NotAttempted`.
- `apply_sandbox_replay` call-order divergence → `Mismatch`.
- `apply_sandbox_replay` decision divergence → `Mismatch`.
- `apply_sandbox_replay` `$ret` mismatch → `Mismatch`.
- `apply_sandbox_replay` no `$ret` in model → `Validated` with `checks` omitting `return_value`.
- `apply_sandbox_replay` missing mocks → `NotAttempted`.
- `apply_sandbox_replay` mixed branch policy → `NotAttempted`.
- `apply_sandbox_replay` switch/try path → `NotAttempted`.
- `apply_sandbox_replay` loop tokens filtered from comparison.

**MCP integration (`solver-z3`):**
- Refuted assertion with `$ret` assignment + mocks → `Validated` with `checks` including `return_value`.
- Same but observed return diverges → `Mismatch` reporting both values.
- Refuted obligation with no `$ret` assignment → `Validated` with `checks` omitting `return_value`.
- Missing inline mocks for a called external → `NotAttempted` listing callees.
- Mixed branch outcomes on path → `NotAttempted`.
- Path contains switch/try/catch → `NotAttempted`.
- Graph-only claim → no sandbox attempted, no report replay section.

**Doc-level assertion:** the generated report text contains the phrase
"under the i64 ABI" and states that fixed-width arithmetic is not validated.

**Gates:** `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` (with and without `solver-z3`), `cargo test -p codegraph-proof` (both feature sets), `cargo test -p codegraph-mcp` (both), `cargo test -p codegraph-sboxes`, `cargo test --workspace` (expecting the 4 pre-existing `storage::redis` failures without a Redis server).

## 8. Exit Gate

- Every refuted spec obligation with converted args, available mocks, and
  `sandbox_replay.enabled` carries `replay.status` ∈ {`Validated`,
  `Mismatch`, `NotAttempted`} with `checks` listing what was compared.
- `Validated` is never emitted when fixed-width arithmetic could differ;
  the report text names the i64/width limitation.
- `Validated` includes `return_value` in `checks` only when the solver
  model assigned `$ret` and the observed return matched.
- Graph `Counterexample` and structural replay remain unchanged.
- `cargo fmt --all`, workspace clippy (with/without `solver-z3`), all
  proof/MCP/sboxes tests pass.

## 9. Risks

- **Fixed-width arithmetic**: `Validated` does **not** mean the counterexample
  was executed at the source language's bit-width; it means the i64 ABI trace
  matched the structural path. Documented in status docstring, 07b §1/§9,
  report text, and `docs/codegraph.md`.
- **Mixed branch outcomes**: v1 restricts to single global `BranchPolicy`.
  Mixed outcomes on the structural path yield `NotAttempted`; a future phase
  could support per-branch policy.
- **Switch/try/catch/finally**: no expected decisions recorded → v1 skips.
  Phase 8+ could record per-arm expectations.
- **Return value representability**: `$ret` assignments wider than i64
  (e.g., `BitVec(128)`) cause `NotAttempted` with conversion error; the
  report says "return was not verified".
- **Sandbox non-determinism**: Rhai mocks may have side effects; fresh
  mock state per replay required (current `SandboxModule` is single-run).

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `crates/codegraph-proof/src/replay.rs` | +200 |
| `crates/codegraph-api/src/lib.rs` | +50 |
| `crates/codegraph-mcp/src/tools.rs` | +120 |
| Tests (proof + MCP) | +250 |
| Docs | +20 |
| **Total** | **~640** |

---

**Status**: ❌ Not started. Depends on Phase 7 gate (structural replay + proof report).

## 11. Cross-References

- `plans/07-counterexample-replay.md` §13.6 → points here.
- `plans/README.md` dependency graph shows 07b as a branch under 07.
- `docs/codegraph.md` proof section has forward-looking caveat (from Phase 7 plan).

---

## 12. Decision Log (2026-12-15)

| Design question | Decision | Rationale |
|---|---|---|
| `codegraph-proof` depends on `codegraph-sboxes`? | No — neutral types in proof crate, application in MCP | Keeps proof crate free of Cranelift/JIT; sandbox is an optional backend |
| Single `BranchPolicy` vs per-branch? | Single global v1 | Matches `SandboxModule` design; mixed outcomes → `NotAttempted` |
| Switch/try/catch expected decisions? | Not recorded in VC → `NotAttempted` v1 | No structural path facts for arm selection; Phase 8+ |
| `loop_cap` required? | Yes, `=1` when `LOOP` on path | Matches single-iteration structural walk |
| Return value check | When model assigns `$ret` | Model may not constrain return; then skip and report |
| `Validated` name | Keep, with explicit caveats | Status name stronger than evidence — caveats in docstring, §1/§9, report, docs |
| Missing mocks → `NotAttempted`? | Yes, listing callees | `missing` non-empty means sandbox couldn't run the path; not a trace mismatch |
| `checks` list on `Validated` | Required, names exactly what was compared | Prevents overclaiming; `return_value` absent when model lacks `$ret` |