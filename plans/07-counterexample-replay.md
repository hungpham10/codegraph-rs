# Phase 7 — Counterexample Replay and User-Facing Proof UX

## 1. Goal and Deliverable

Turn a Z3 counterexample model into concrete, replayable evidence for a single refuted obligation. The replay validates the branch decisions and call order against the graph (and optionally the sandbox), producing a `ReplayStatus` that tells the user how much trust to place in that obligation's counterexample.

**Deliverable**: `src/replay.rs` with checked model→concrete conversion, internal replay interface, optional sandbox adapter, and a human-readable report. Every refuted **obligation** carries its solver model, optional concrete arguments, replay status, and a reason when not validated. The graph `Counterexample` remains `{ claim, path }` and is unchanged. One obligation's result is never generalized to a whole-function or whole-program safety claim.

## 2. Prerequisites

- Phase 6 gate passed (Z3 backend returns `Sat` with model, including runtime solver selection via config, commit `6a62336`).
- Phase 5 gate passed (all obligation kinds including loops, exceptions, contracts).

## 3. Current State in the Repository (verified against source)

| Component | Location | Notes |
|-----------|----------|-------|
| `ReplayStatus` | — | Does not exist yet. |
| `Counterexample` | `crates/codegraph-proof/src/lib.rs` | `{ claim, path }` only. Graph-claim witness. |
| `VcOutcome` | `crates/codegraph-proof/src/vc.rs` | `{ kind, status, reason, at, model: Option<Model>, child_of }` |
| `Param` | `crates/codegraph-proof/src/spec.rs` | `{ name: String, sort: Sort }` |
| `Model` / `ModelValue` | `crates/codegraph-proof/src/solver/mod.rs` | `values: HashMap<String, ModelValue>`; variants `Bool(bool)`, `Int(i128)`, `BitVec(u64, u32)`, `Unknown` |
| `Sort` | `crates/codegraph-proof/src/spec.rs` | `Bool`, `Int(u8)` (1–128), `BitVec(u8)` (1–64), `Unknown` |
| `codegraph-sboxes` sandbox | `crates/codegraph-sboxes/` | Cranelift JIT + Rhai mocks |
| `Trace` | `crates/codegraph-sboxes/src/trace.rs` | `mocks`, `conds`, `events`, `sequence()` |

`Model` keys are the program variable names (e.g., `x`), not `param_{name}`. Phase 6 encodes `Int` as Z3 `Int` (unbounded) and bit-vector operations as **unsigned**; `Sort` has no signedness flag.

## 4. Work Breakdown

### 4.1 Checked `ModelValue` → concrete arguments

```rust
// crates/codegraph-proof/src/replay.rs

/// Result of converting one parameter.
pub enum ConvertedArg {
    Bool(bool),
    Int(i128),
    BitVec { bits: u64, width: u32 },
}

/// Outcome of attempting to convert all required parameters for a spec.
pub struct ConversionResult {
    /// `Some(args)` only when every required parameter converted successfully.
    pub args: Option<Vec<ConvertedArg>>,
    /// `ReplayStatus::NotAttempted { reason }` when conversion failed.
    /// `ReplayStatus::StructuralOnly` / `Validated` / `Mismatch` are set
    /// by the replay steps that follow, not here.
    pub status: ReplayStatus,
}

/// Convert model values for a spec's parameters.
/// Lookup key is the parameter `name`. Missing, Unknown, sort mismatch,
/// or out-of-range returns NotAttempted with a specific reason. No default 0.
pub fn convert_model_args(model: &Model, spec: &Spec) -> ConversionResult {
    let mut args = Vec::with_capacity(spec.params.len());
    for param in &spec.params {
        let Some(mval) = model.values.get(&param.name) else {
            return ConversionResult {
                args: None,
                status: ReplayStatus::NotAttempted {
                    reason: format!("missing assignment for `{}`", param.name),
                },
            };
        };
        match (&param.sort, mval) {
            (Sort::Bool, ModelValue::Bool(b)) => args.push(ConvertedArg::Bool(*b)),
            (Sort::Int(w), ModelValue::Int(i)) => {
                let max = (1i128 << (w - 1)) - 1;
                let min = -(1i128 << (w - 1));
                if *i < min || *i > max {
                    return ConversionResult {
                        args: None,
                        status: ReplayStatus::NotAttempted {
                            reason: format!("out of range for `{}`: {} not in i{}", param.name, i, w),
                        },
                    };
                }
                args.push(ConvertedArg::Int(*i));
            }
            (Sort::BitVec(w), ModelValue::BitVec(bits, width)) => {
                if *width != *w {
                    return ConversionResult {
                        args: None,
                        status: ReplayStatus::NotAttempted {
                            reason: format!("bit-vector width mismatch for `{}`: model {} != param {}", param.name, width, w),
                        },
                    };
                }
                if bits >> w != 0 {
                    return ConversionResult {
                        args: None,
                        status: ReplayStatus::NotAttempted {
                            reason: format!("high bits set in bit-vector for `{}`", param.name),
                        },
                    };
                }
                args.push(ConvertedArg::BitVec { bits: *bits, width: *w });
            }
            (Sort::Bool, ModelValue::Unknown) |
            (Sort::Int(_), ModelValue::Unknown) |
            (Sort::BitVec(_), ModelValue::Unknown) => {
                return ConversionResult {
                    args: None,
                    status: ReplayStatus::NotAttempted {
                        reason: format!("unsupported model value for `{}`", param.name),
                    },
                };
            }
            (sort, mval) => {
                return ConversionResult {
                    args: None,
                    status: ReplayStatus::NotAttempted {
                        reason: format!("sort mismatch for `{}`: param {:?} vs model {:?}", param.name, sort, mval),
                    },
                };
            }
        }
    }
    ConversionResult { args: Some(args), status: ReplayStatus::StructuralOnly }
}
```

No function in this phase may use `unwrap_or(0)` or any other default numeral for a missing or rejected assignment.

### 4.2 Internal Replay Interface

```rust
// Trait for replay backends
pub trait Replayer {
    fn replay(
        &mut self,
        entry: SymbolId,
        args: &[ConvertedArg],
        config: ReplayConfig,
    ) -> ReplayResult;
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
    pub trace: Trace,                 // mocks, conds, events, sequence
    pub path_match: bool,             // does observed path match expected?
    pub mismatch_reason: Option<String>,
}
```

`args` is present only when conversion succeeded. When conversion failed, the graph replay does not run and `ReplayStatus::NotAttempted` is recorded directly on the obligation.

### 4.3 Graph-Based Replayer (fast, no external deps)

Walk the `ProofIR` using **only** the path facts present in the failing VC's assumptions/IR. If those facts do not determine a branch, return `NotAttempted { reason: "path underdetermined at ..." }`. Do not read model branch atoms the VC never recorded.

```rust
fn graph_replay(ir: &ProofIR, vc: &VerificationCondition, _converted: &[ConvertedArg]) -> ReplayResult {
    // At each BranchIfTrue node whose decision is recorded in vc.assumptions:
    //   follow the taken edge, record PathStep
    // At Call nodes: record mock call (no external execution)
    // If a branch decision is absent from assumptions:
    //   return ReplayResult { path_match: false, mismatch_reason: Some("path underdetermined ..."), ... }
    // On success:
    //   return ReplayResult { path_match: true, mismatch_reason: None, ... }  // status = StructuralOnly
}
```

This is fast, dependency-free, and validates the graph structure of the counterexample. It does **not** claim arithmetic execution or sandbox validity. Its status is `StructuralOnly` on success, `NotAttempted` with a reason when the path is underdetermined, `Mismatch` when the observed path diverges from the VC's recorded assumptions.

### 4.4 Sandbox Adapter (later change, validates mock order + branch decisions)

```rust
struct SandboxReplayer {
    module: SandboxModule,  // from codegraph-sboxes
}

impl Replayer for SandboxReplayer {
    fn replay(
        &mut self,
        entry: SymbolId,
        args: &[ConvertedArg],
        config: ReplayConfig,
    ) -> ReplayResult {
        // Requires: all required args converted (args.is_some()), mocks/config available
        // Run sandbox with concrete args, branch_policy, loop_cap
        // Compare sandbox.trace.events with expected_path from VC
        // Return Validated only when observed decisions match the failing obligation
        // Otherwise NotAttempted or Mismatch with reason:
        //   conversion failure, missing mocks, unsupported semantics, divergence, non-determinism
    }
}
```

**When to use which:**
- Default: Graph-based replayer → `StructuralOnly` or `NotAttempted`.
- User requests full replay + mocks configured + conversion succeeded → Sandbox adapter → `Validated` or `Mismatch`.
- Missing mocks **do not** fall back to `StructuralOnly`; the sandbox replayer is simply not invoked, and the obligation carries the graph replay's result.

### 4.5 Obligation-Level Replay Result (replaces graph `Counterexample.replay_status`)

```rust
// on VcOutcome, both serde-defaulted and omitted when None
pub replay: Option<SpecCounterexample>,

pub struct SpecCounterexample {
    /// Present only when every required parameter converted.
    pub args: Option<Vec<ConvertedArg>>,
    pub status: ReplayStatus,
}
```

`VcOutcome.model` remains the solver assignment. `ProofOutput.counterexample` is unchanged (graph claim only). Reports and MCP text must not describe `StructuralOnly` as executed, arithmetically checked, or safe.

### 4.6 Human-Readable Report

```rust
pub fn format_proof_report(output: &ProofOutput) -> String {
    // For each refuted obligation:
    // 1. Kind and location (VcOutcome.kind, .at)
    // 2. Solver model (VcOutcome.model)
    // 3. Converted args (VcOutcome.replay.args) — only when present
    // 4. Replay status and reason (VcOutcome.replay.status)
    // 5. Trace (from ReplayResult)
    // 6. Completeness (budget hits, unresolved calls)
    // One obligation is never summarized as "the function" or "the program" being safe or unsafe.
}
```

Serde defaults keep old `VcOutcome` JSON valid. Medium and minimal MCP output must still show the obligation and the replay status.

## 5. Data Structures and API Changes

| File | New / Change |
|------|--------------|
| `crates/codegraph-proof/src/replay.rs` | New — `Replayer` trait, `GraphReplayer`, `SandboxReplayer`, `convert_model_args`, `ConvertedArg`, `ConversionResult`, `SpecCounterexample`, path matching, report formatter |
| `crates/codegraph-proof/src/vc.rs` | `VcOutcome` gains `replay: Option<SpecCounterexample>` with `#[serde(default, skip_serializing_if = "Option::is_none")]` |
| `crates/codegraph-proof/src/lib.rs` | `ProofChecker::check` attaches graph replay result (and later sandbox) to refuted `VcOutcome`; `format_proof_report` available for MCP |

## 6. Algorithm Detail

**On a refuted obligation:**
1. `convert_model_args(&vc_outcome.model, &spec)` → `ConversionResult`.
2. If `args` is `None`: record `NotAttempted` with the conversion reason. Skip replay.
3. Else run graph replayer with the `ProofIR` and the VC's assumptions. Record `StructuralOnly`, `NotAttempted`, or `Mismatch`.
4. If user requested sandbox replay AND mocks/config exist AND conversion succeeded: run sandbox replayer. Update status to `Validated` or `Mismatch` with reason.
5. Attach `SpecCounterexample { args, status }` to `VcOutcome.replay`.
6. `format_proof_report` produces the human-readable string.

## 7. Test Plan

**Failure-first tests (before any sandbox or happy path):**

| Test | Expected `ReplayStatus` |
|------|-------------------------|
| Missing assignment in model | `NotAttempted { reason: "missing assignment for `x`" }` |
| 64-bit `BitVec` model for `Sort::Int(32)` param | `NotAttempted` with sort mismatch |
| `Bool` model for `Int` param | `NotAttempted` with sort mismatch |
| `Int` value outside declared width (e.g., 5000 for `Int(8)`) | `NotAttempted` with out-of-range |
| Path not determined by VC assumptions | `NotAttempted { reason: "path underdetermined at ..." }` |
| Structural mismatch against IR | `Mismatch { detail: "..." }` |

Each must not panic, must not invent `0`, and must not be `Validated`.

**After the above pass:**
- Structural happy path: `StructuralOnly` with `path_match = true`.
- Sandbox mismatch, sandbox happy path, and one MCP end-to-end refuted spec VC ship with the sandbox change (§4.4).

## 8. Exit Gate

- Every refuted **obligation** carries `model` (already on `VcOutcome`), `replay: Option<SpecCounterexample>` with `status` and reason when not validated.
- Graph `Counterexample` stays `{ claim, path }`.
- Human-readable report is generated and available via MCP.
- An LLM can cite the report as evidence for that obligation.
- `cargo fmt --all`, workspace clippy, all proof tests pass.

## 9. Risks (updated)

- **Model extraction gaps**: Z3 model may not assign all atoms. Missing assignment is a hard `NotAttempted`, never a default 0.
- **Signedness**: `Sort::Int(w)` requires a signed value inside `w` bits; Z3 integers are unbounded. `Sort::BitVec(w)` is unsigned bit pattern. A bit-vector is never converted to `i32`/`i64`; callers needing signed machine integers declare `Sort::Int`.
- **Sandbox non-determinism**: Rhai mocks may have side effects. Use fresh mock state per replay.
- **Path equivalence**: Graph path and sandbox trace may differ structurally but be semantically equivalent. Accept structural-only when sandbox not configured.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `replay.rs` | ~450 |
| `vc.rs` integration | +20 |
| `lib.rs` integration | +60 |
| Tests | +200 |
| **Total** | **~730** |

---

**Status**: DONE (Phase 7) — implemented on 2026-12-15. Structural replay and the
proof report ship; the sandbox adapter remains deferred. See §13 for the
implemented shape and §12 for the review findings it resolves.

---

## 11. Decision Log (2026-12-14)

The original sections 2–9 contained a draft that conflicted with the live source in several ways. This log records what was wrong and what was decided.

| Draft claim | Reality | Decision |
|---|---|---|
| `ReplayStatus` exists in `lib.rs` | Does not exist | Define it here with `NotAttempted { reason }`, `StructuralOnly`, `Validated`, `Mismatch { detail }`. |
| `Counterexample` has `assumptions` and `replay_status` | `{ claim, path }` only | Keep graph `Counterexample` unchanged. Replay lives on `VcOutcome.replay: Option<SpecCounterexample>`. |
| `model_to_args` with `param_{name}`, `as_i64()`, `unwrap_or(0)` | Keys are variable names; no `as_i64()`; zero default forbidden | Checked conversion in §4.1 with explicit failure reasons. No zero. |
| `VcOutcome` has no model | Already has `model` and `child_of` | Keep; attach replay via new `replay` field. |
| `StructuralOnly` = graph path matches | Must not imply arithmetic/sandbox execution | Renamed note: "This does not validate arithmetic or concrete execution." |
| Missing mocks → fallback to graph | — | Sandbox not invoked when mocks missing; graph result stands. No implicit fallback. |
| One obligation = whole-function safety | — | Explicitly forbidden in report and gate. |
| Sandbox runs even without converted args | — | Sandbox runs only when `ConversionResult.args.is_some()`. |

These decisions are now encoded in sections 1–10 above. Section 11 is retained as a dated log; future readers should follow sections 1–10.

---

## 12. Phase 7 Design Review Findings (2026-12-14)

The Phase 7 plan is substantially reconciled with the live Phase 6 data model
and correctly keeps graph `Counterexample` separate from spec obligation
outcomes. Before implementation, the following design gaps must be addressed
in this document:

### 12.1 Integer conversion boundary

`Sort::Int(u8)` supports widths up to 128, but the proposed
`1i128 << (w - 1)` max/min arithmetic overflows at width 128 (and must define
behavior for invalid width 0). Specify boundary-safe conversion and tests for
widths 1, 127, 128.

### 12.2 Bit-vector width boundary

`bits >> w` is invalid when `w == 64`; specify a safe high-bit check, with
tests for widths 1 and 64 and width mismatch.

### 12.3 Replay status timing

`ConversionResult` currently labels successfully converted arguments
`StructuralOnly`, before graph replay ran. Make conversion an outcome
independent of replay status; assign `StructuralOnly` only after structural
replay succeeds.

### 12.4 Trace/report shape

The report promises a trace from `ReplayResult`, but `SpecCounterexample`
contains only `args` and `status`. Decide which replay details are serialized
on each obligation (or explicitly limit the report to status/reason and avoid
promising trace data). Ensure minimal and medium MCP output retain the
relevant obligation replay fields.

### 12.5 Replayer interface consistency

`Replayer::replay` requires concrete args, while graph replay is described as
structural and its example ignores them. Define whether graph replay takes
only `ProofIR`/VC assumptions, while sandbox replay additionally requires
converted arguments.

### 12.6 Sandbox scope and completion gate

§4.4 calls the sandbox adapter a "later change," while §6 and the exit gate
appear to make sandbox replay and user-facing MCP reporting part of Phase 7.
Split a minimal Phase 7 structural replay/report gate from an explicitly
deferred sandbox integration if that is the intended scope; otherwise make the
sandbox work and prerequisites explicit. Do not use Phase 8 advanced semantics
as a prerequisite for Phase 7.

### 12.7 Evidence source

Keep the rule that a replay can only validate decisions represented in the
failing VC/IR; model values for unconstrained variables cannot establish a
path. Preserve `Unknown`/`NotAttempted` for underdetermined paths and avoid
presenting structural replay as arithmetic execution or a safety proof.
---

## 13. Implemented shape (as built, 2026-12-15)

Files: `crates/codegraph-proof/src/replay.rs` (new), `vc.rs`, `lib.rs`;
tests in `replay.rs`, `lib.rs`, and `crates/codegraph-mcp/src/proof_tests.rs`
plus a formatter test in `response_tests.rs`.

### 13.1 Types

- `ConvertedArg { Bool, Int(i128), BitVec { bits, width } }` — converted
  arguments, serialized with a `kind`/`value` tag.
- `ConversionError { reason }` — conversion outcome, independent of replay
  status (review finding 12.3).
- `ReplayStatus { NotAttempted { reason }, StructuralOnly, Validated,
  Mismatch { detail } }` — `Validated` exists for the deferred sandbox adapter.
- `SpecCounterexample { args: Option<Vec<ConvertedArg>>, #[serde(flatten)]
  status: ReplayStatus, path: Vec<PathStep> }` — attached to refuted
  `VcOutcome.replay`. Flattening keeps JSON as `{"status":"structural_only"}`
  or `{"status":"not_attempted","reason":...}`; empty args/path are omitted.
  The structural path is serialized as evidence (review finding 12.4).
- `ProofOutput.report: Option<String>` — human-readable report, produced only
  when a spec is supplied; graph-only responses are unchanged.

### 13.2 Conversion boundary handling

`Sort::Int(w)` widths outside 1..=128 are rejected; width 128 uses the full
`i128` range and widths 1..=127 shift safely. `Sort::BitVec(w)` requires the
model width to match; width 64 accepts every `u64`, widths 1..=63 reject high
bits without shifting by the width. Missing assignments, `ModelValue::Unknown`,
and cross-sort values are explicit errors — no default 0. `Sort::Unknown`
accepts integer assignments, matching Phase 6's integer encoding of unknown
sorts.

### 13.3 Structural replay

`GraphReplayer::replay(ir, vc, spec, file)` walks the IR from chain position 0
to `vc.at.chain_pos`, recording `PathStep`s. Branch arms come only from the
spec's `branch_conditions` and the failing VC's assumptions: predicate present →
`BranchTrue`, `Not(predicate)` present → `BranchFalse`. Both polarities →
`Mismatch`; neither → `NotAttempted`. `LoopBack` follows `LoopExit` (one
iteration); `SwitchStart`/`SwitchCase`/`TryStart`/`CatchStart`/`FinallyStart`
and loops without an exit edge return `NotAttempted` because their selection or
handlers are not recorded in the obligation (review findings 12.5–12.7). A walk
that cannot reach the recorded location, a detected cycle, or an exhausted step
budget returns `Mismatch`.

### 13.4 Wiring and report

`replay::attach_to_spec_proof` runs after the solver loop and attaches evidence
to every refuted obligation with a model (including decomposed children, which
reuse their parent VC). `format_proof_report` renders the graph claim result,
each refuted obligation's kind/location/model/args/replay status/path, spec
assumptions, and completeness, and states that the evidence is structural.
Reports never describe `structural_only` as execution, arithmetic checking, or
whole-function safety.

### 13.5 Verification

| Gate | Result |
|---|---|
| `cargo fmt --all` | clean |
| `cargo clippy -p codegraph-proof --all-targets -- -D warnings` | clean, with and without `solver-z3` |
| `cargo test -p codegraph-proof` | 126 passed |
| `cargo test -p codegraph-proof --features solver-z3` | 128 passed |
| `cargo test -p codegraph-mcp` | 34 passed (report/replay absent without solver) |
| `cargo test -p codegraph-mcp --features solver-z3` | 35 passed (refuted spec carries `structural_only`) |

### 13.6 Implemented as a separate phase

The sandbox adapter is implemented in **Phase 7b** (`plans/07b-sandbox-replay.md`).
Phase 7b adds a neutral observation layer in `codegraph-proof`, a shared
`sandbox_group_ids` helper in `codegraph-api`, and MCP wiring under
`ProofInput.sandbox_replay`. It upgrades `SpecCounterexample.status` to
`Validated`/`Mismatch` when the observed trace matches the structural path
and (when assigned) the model's `$ret`; otherwise leaves `StructuralOnly`/
`NotAttempted` with a reason. `Validated` is documented as certifying
path/mock/decision fidelity under the i64 ABI, plus the return value when the
solver model assigns `$ret` — not fixed-width arithmetic. The graph
`Counterexample` and structural replay remain unchanged.
