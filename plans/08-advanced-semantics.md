# Phase 8 — Advanced semantics and optimization

**Status block.** Phase 8 remains **parked** per `decisions.tsv` 2026-12-15
(Phase 9 had better value per effort), with one exception: **8.7 was unparked
separately** (`7b-unpark`, Step 0 ≈39 ms < 100 ms threshold) and is implemented
on branch `feat/phase7b-sandbox-replay`, pending PR merge — so `[proof]
replay_mode` exists on that branch but not yet on `main`. The P1 replay-usability
bundle (eligible=0 warning, `doctor` proof lines, mock scaffolding) rides the
same branch as a continuation of the approved 7b. Everything else in this file
is proposal only and authorizes no work until its own unpark decision, with
reason, is recorded in `decisions.tsv`.

**Proposed execution order if/when unparked** (dependency-driven):

```
PR 0 (prep + Step 0 measurement)
  → 8.7 sandbox replay modes           (only complete design)
  → 8.4 incremental proof caching      (key components exist; may jump ahead of 8.7 if Step 0 > ~100 ms)
  → 8.6 parallel obligation solving    (obligation loop already independent)
  → 8.2 quantifiers + capability negotiation
  → 8.5 diff-scoped proving            (builds on 8.4 keying)
  → 8.3 invariant inference / summaries (needs 8.2 to express invariants)
  → 8.1 typed heap                     (largest; needs 8.2 for array/struct reasoning)
```

## Prerequisites — entry-criteria audit (verified 2026-12-15)

| Item | Catalog precondition | State in tree | Verdict |
|---|---|---|---|
| 8.7 | Phase 7 gate passed | 7a shipped (`#73`); 7b unparked separately (`decisions.tsv` `7b-unpark`) and implemented on `feat/phase7b-sandbox-replay` | ✅ Implemented on branch — PR merge pending (GitHub blocked `createPullRequest` at implementation time) |
| 8.4 | Graph hashing deterministic | `index_version: u64` on `SharedGraphIndex` (`crates/codegraph-graph/src/lib.rs:435,502`), bumped per ingest — usable as the graph component of the cache key without new hashing | ✅ key exists |
| 8.6 | Solver thread-safe | Obligations solved in an independent loop (`crates/codegraph-proof/src/lib.rs:390`); `rayon` is a workspace dependency but not yet linked into `codegraph-proof`; Z3-per-thread audit still owed | ❓ design review |
| 8.2 | Z3 quantifier support verified | `Expr::Forall/Exists` already parse (`crates/codegraph-proof/src/spec.rs:110-115`) but are rejected as unsupported (`spec.rs:285`) — remaining work is solver translation + capability negotiation, not syntax | ⚠️ smaller than catalog implies |
| 8.5 | Diff output stable | `codegraph_graphcode_diff` ships (`dispatch_diff` in `crates/codegraph-api/src/tools.rs`); contract-change detection does not exist | ❓ design review |
| 8.3 | Env models proven sound | Inferred invariants/summaries must enter only as dischargeable obligations; no inference path exists yet | ❓ design review is the soundness gate |
| 8.1 | Memory model reviewed | `Sort` (`spec.rs:42`) has no `Ptr/Array/Struct`; no memory model in `symbolic.rs` | ❌ largest item, proposed last |

## Catalog

| ID | Title | Implementation order | Depends on | Status |
|---|---|---|---|---|
| 8.7 | Sandbox replay modes (policy / guided / auto) | 1 | PR 0 | **Implemented on branch (pending merge)**; full design below |
| 8.4 | Incremental proof caching | 2 (or 0.5, see Step 0) | 8.7 measurement | Design-review brief below |
| 8.6 | Parallel obligation solving | 3 | — | Design-review brief below |
| 8.2 | Quantifiers + solver capability negotiation | 4 | — | Design-review brief below |
| 8.5 | Diff-scoped proving | 5 | 8.4 | Design-review brief below |
| 8.3 | Invariant inference + effect-aware summaries | 6 | 8.2 | Design-review brief below |
| 8.1 | Typed heap, pointers, arrays, structs | 7 | 8.2 | Design-review brief below |

## PR 0 — Prep (only after an explicit unpark decision; no feature code)

1. Commit the currently dirty tree (`plans/`, `decisions.tsv` untracked; `AGENTS.md`
   modified) so every item branches from a clean base.
2. Baseline: `cargo test --workspace` — record results, including the 4 pre-existing
   `storage::redis` failures that occur without a redis-server.
3. **Step 0** (from the 8.7 design): time one `compile_with_mocks` + `run` on a
   mid-size entry (criterion-style loop in `/tmp`, not a committed bench). If a single
   replay exceeds ~100 ms, 8.4 moves ahead of 8.7.
4. Record in `decisions.tsv`: 7b park reversal, Step 0 measurement, execution order.

---

## 8.7 Sandbox replay modes — full design

> **Implementation note (2026-12-15):** 7b was unparked separately (see
> `decisions.tsv` `7b-unpark` / `7b-step0`) and implemented; the rest of Phase 8
> remains parked. One deviation from the sketch below: replay compiles the
> **entry function alone** (every callee mock-dispatched) instead of mirroring
> `dispatch_sandbox`'s group, so the observed trace compares 1:1 against the
> entry-level structural path. Step 0 measured ≈39 ms compile+run (debug), so
> no 8.4 cache was introduced.

### Today (2026-12-15) — historical snapshot from design time

> Superseded by the implementation note above (`Validated` is now constructed
> by `crates/codegraph-mcp/src/proof_replay.rs`; `[proof] replay_mode` exists
> on the implementation branch).

- `ReplayStatus::{NotAttempted, StructuralOnly, Mismatch}` are returned by `GraphReplayer` (`crates/codegraph-proof/src/replay.rs:372-435`). `Validated` is declared (`replay.rs:48-53`) and never constructed anywhere in the workspace.
- `crates/codegraph-proof/Cargo.toml` has no `codegraph-sboxes` dependency.
- `docs/codegraph.md:93` states "The sandbox-backed replay is not implemented yet; when a path is underdetermined the status is `not_attempted` with a reason, never an implicit pass."

### Mode table

`[proof] replay_mode = "off" | "policy" | "guided" | "auto"`, default `"off"`.

| Mode | Steering | What `validated` establishes | Coverage |
|---|---|---|---|
| `off` | none | — (`structural_only` today) | — |
| `policy` | existing `BranchPolicy` (`if_true`, `if_false`), configured mocks only | An unsteered run reproduces the path: polarities and call order match; return matches when `$ret` is assigned and no mock ran. | Uniform-polarity paths, no loops/switch/try. |
| `guided` | Per-condition decisions from recorded assumptions; zero mocks synthesized. | The lowered CFG realizes the path; return matches only when no mock ran. | Straight-line + if/else. |
| `auto` | `policy` first; `guided` only on mixed polarity. | Labelled by whichever ran. | Union of the two. |

### Evidence labels

`SpecCounterexample.evidence: Option<ReplayEvidence>` with variants `Unsteered` (branch polarity chosen by compiled code under the model's args; the args themselves still come from the solver) and `Guided` (polarity forced). A consumer can gate on structure instead of prose.

### Soundness rules

- **Mismatch only where the mode steers.** `policy` reports `Mismatch` only when every branch on the path has the same polarity (so one policy fully determines it) and the run still diverges. Mixed polarity in `policy` is `NotAttempted { reason: "path mixes branch polarities" }`, never a mismatch. `guided` never reports a polarity mismatch (it was forced); it reports `Mismatch` only for call-order/step divergence and return mismatch.
- **No zero-mock fallback in `policy`.** Missing mocks → `NotAttempted { reason: "missing mocks: a, b" }`. A synthesized `0` can fabricate a match.
- **`auto` does not fall back on missing mocks.** An unmodeled callee cannot replay the real call sequence; `guided` evidence would cover marker lowering only. The outcome stays `NotAttempted { reason: "missing mocks: …" }`.
- **`guided` may synthesize `0` mocks**, but the outcome is labelled `Guided` and the return comparison is skipped whenever the trace recorded a mock event. The reason is recorded per outcome.
- **Loops, switch, try** on the path → `NotAttempted` in every mode, with the marker named. These are exactly the obligations Phase 5 cares about; the docs and skill must say this mechanism never validates them.
- **Fixed-width arithmetic** stays unverified in all modes; `policy` at least lets a value-computed branch decide itself.

### Implementation steps (each names files)

1. **Cond sites in `codegraph-sboxes`:**
   - `src/runtime.rs`: add `pub struct CondSite { pub kind: CondKind, pub func: SymbolId, pub chain_pos: usize }` and `pub cond_sites: Vec<CondSite>` on `SandboxModule`.
   - `src/codegen.rs`: change `eval_condition(kind)` to `eval_condition(kind, pos)`, using the existing `Item.pos` (currently `#[allow(dead_code)]`, kept for later pieces). `compile_group` fills `cond_sites` in lockstep with `cond_table`. Invariant to preserve: only `eval_condition` pushes a table entry — switch cases reuse the first case's idx via `eval_condition_at`, loop-back reuses the header idx — so `cond_sites` stays aligned 1:1 with `cond_table`.
2. **Decision override (used only by `guided`):**
   - `RunContext`: add `decisions: HashMap<(SymbolId, usize), bool>`.
   - `SandboxModule`: add `pub decisions: …`, set before `run`, cleared by the caller between modes.
   - `RunContext::decide`: for `CondKind::If`, an override for `(func, chain_pos)` wins; loops and switches keep the policy. Still push the `CondEvent`.
   - Thread the owning `f.id` through `Lower` so the runtime call can key the map.
3. **Expose structural arms — corrected attach point:**
   - `crates/codegraph-proof/src/replay.rs`: `pub fn branch_decisions(ir, vc, spec) -> Vec<(usize, bool)>` returning `(chain_pos, taken_then)` for each `IfTrue` crossed, using the same `branch_predicate` / `assumption_contains_predicate` helpers as `branch_step`. Refactor `branch_step` to return the decision with the edge; `GraphReplayer::replay` behaviour unchanged.
   - **Correction to the original sketch:** MCP no longer has the IR/VC after `check_with_flow` returns, so `branch_decisions` cannot be called from `codegraph-mcp`. Instead, `attach_to_spec_proof` (`replay.rs:371`) computes the decisions while it still has `ir`/`vc`/`spec` and stores them on `SpecCounterexample` as `branch_decisions: Vec<(usize, bool)>` with `#[serde(default, skip_serializing_if = "Vec::is_empty")]`. Wire format is unchanged when empty, so `replay_mode = "off"` stays byte-identical.
   - Add `pub enum ReplayMode { Off, Policy, Guided, Auto }` and `pub evidence: Option<ReplayEvidence>` (`Unsteered` | `Guided`) on `SpecCounterexample` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), so old JSON still decodes.
   - Update `format_proof_report` footer: four statuses, the evidence class, and the loop/switch/try exclusion.
4. **Mode-driven replay in `codegraph-mcp`:**
   - New module `crates/codegraph-mcp/src/proof_replay.rs`, called from the `codegraph_proof` arm after `check_with_flow` when `replay_mode != off`.
   - **Correction — index access:** `compile_with_mocks` needs `&GraphIndex`, but the proof arm (`crates/codegraph-mcp/src/tools.rs:739`) holds a `GraphApi`. The sandbox tools solve this by routing through `codegraph-mcp/src/lib.rs` with the `SharedGraphIndex` (`dispatch_sandbox`); do the same (route the arm or expose the fresh index from `GraphApi`). Group building mirrors `dispatch_sandbox` in `crates/codegraph-api/src/tools.rs:226-237`.
   - For each `refuted` spec outcome with `args: Some(..)`, a non-empty path, and non-empty `branch_decisions`:
     - Group = entry + every resolvable non-marker callee in `api.flow(entry).await?.chain` (same as `dispatch_sandbox`).
     - Path contains `Loop`/`LoopBack`/`SwitchStart`/`SwitchCase`/`TryStart`/`CatchStart`/`FinallyStart` → `NotAttempted` naming the marker.
     - Convert `ConvertedArg` → `i64` (`Bool` → 0/1, `Int` via `i64::try_from`, `BitVec` bits); failure → `NotAttempted { reason }`.
   - `policy`: compile with mocks from config only. `Error::MissingMocks(names)` → `NotAttempted`. Run twice (`IfTrue`, `IfFalse`). A run validates when its `cond_sites`-mapped polarities and mock-call order equal the structural path's, and, if `$ret` is assigned and the trace has no mock events, the return matches. If neither run matches but the path's polarities are uniform → `Mismatch { detail: first divergence }`; mixed polarity → `NotAttempted { reason: "path mixes branch polarities" }`.
   - `guided`: compile, retrying once with `fn(_args) { 0 }` for missing names. Fill `module.decisions` from the stored `branch_decisions` translated to `(entry_id, chain_pos)`. Run, then compare call order and step order. Return comparison only when the trace has no mock events. Evidence `Guided`.
   - `auto`: run `policy`; on `NotAttempted(mixed polarity)` run `guided` and use its outcome; otherwise keep the `policy` outcome.
   - Set `outcome.replay.status` / `evidence`, then regenerate `output.report` (via a new public helper or by rebuilding `ProofOutput`) so JSON and text agree.
5. **Config + docs:**
   - `crates/codegraph-extract/src/config.rs`: `replay_mode: Option<String>` on `ProofConfig` (`config.rs:216`); `ReplayMode` on `ProofSettings` (default `Off`); reject unknown values with a config error; add the commented sample to `PROOF_CONFIG_NOTE`.
   - `docs/codegraph.md:88-105`: replace both paragraphs with shipped behaviour, keeping the arithmetic caveat and the per-mode evidence description.
   - `docs/configuration.md` `[proof]`: `replay_mode` row (`off|policy|guided|auto`, default `off`) with the JIT-cost and evidence caveats.
   - `skills/codegraph-proof-and-sandbox/SKILL.md`: four statuses, `unsteered` vs `guided` evidence, the loop/switch/try gap, and the recommendation to use `policy` when a verdict will be cited as runtime evidence.

### Tests

Nine cases in `crates/codegraph-mcp/src/proof_tests.rs` (and helpers in `codegraph-sboxes` and `codegraph-proof`):

1. `policy` + uniform path → `validated` with `evidence: "unsteered"`.
2. `policy` + mixed polarity → `not_attempted` with the polarity reason.
3. `policy` + missing mocks → `not_attempted`, no `validated`.
4. `auto` + missing mocks → stays `not_attempted` (no silent guided fallback).
5. `guided` + straight-line path → `validated` with `evidence: "guided"`.
6. `guided` + path containing `LOOP` → `not_attempted`.
7. `auto` + mixed polarity → `validated` with `evidence: "guided"`.
8. `$ret` assigned + no mock events → return comparison recorded; with mock events → skipped with a reason.
9. `replay_mode` absent → `structural_only`, byte-identical to today.

Supporting tests:
- `crates/codegraph-sboxes/tests/end_to_end.rs`: `cond_sites` positions match the chain's `IfTrue` markers; an override forces the opposite arm from the configured policy.
- `crates/codegraph-proof/src/lib.rs` (`replay_*` block): `branch_decisions` returns then/else arms for the same chain under the two assumption sets; old JSON without `evidence`/`branch_decisions` still decodes.

### Acceptance criteria for leaving "design only"

The nine tests pass, `replay_mode` default leaves existing output byte-identical, and the docs' four statuses match the enum.

### Risks

- JIT compile per proof call is slow; no cache in this change. Say so in the config docs; a cache keyed by `(entry, index version)` is 8.4.
- `guided` validates lowering and return, not runtime reachability; the evidence label and report must carry that, not just the docs.
- `policy` coverage is narrow (uniform polarity, no loops). That is the price of independent evidence; `auto` makes the trade explicit instead of silent.
- Zero mocks can fabricate a call-order match in `guided`; the return comparison skip and the evidence label are the guard. Do not promote `guided` output to a pass.

---

## 8.4 Incremental proof caching — design-review brief

**Goal:** reuse VC sets and proof results across edits. **Key exists:**
`(entry_id, index_version, spec_hash, solver_config_hash, replay_mode)` —
`index_version` is already bumped on ingest; `spec_hash`/`solver_config_hash` are
new and must be deterministic (canonical serialization, no HashMap iteration order).

**Review must answer before coding:**
1. Cache verdicts only, or VC sets too? (VC reuse is what makes 8.5 cheap; verdict-only is simpler and safer.)
2. In-memory first (no new on-disk format to invalidate) vs SQLite table in
   `.codegraph/`? Recommendation: in-memory LRU with a size cap; persist only if a
   measured need appears.
3. Invalidation: `index_version` change drops everything — acceptable? Or per-entry
   dependency keys (symbols touched by the proof) for finer granularity?
4. Interaction with 8.7: cache compiled `SandboxModule`s keyed `(entry, index_version)`,
   or cache replay outcomes? (Modules can't outlive an index rebuild; outcomes can.)
5. Size bounds and eviction; behaviour when the MCP binary restarts mid-session.

**Likely files:** new `crates/codegraph-proof/src/cache.rs`; key plumbing in
`ProofChecker::check_with_flow` (`lib.rs:343`); config knobs in
`crates/codegraph-extract/src/config.rs` (`[proof] cache = off|memory|...`).

**Gate tests:** same input twice → second call served from cache (counter/timing
assert); ingest between calls → miss; spec/solver-config change → miss; cache-off
config → byte-identical to today.

## 8.6 Parallel obligation solving — design-review brief

**Goal:** solve independent VCs concurrently with deterministic aggregation.
Obligations are already independent (`check_obligation` loop, `lib.rs:390`);
aggregation rule: all `Proved` → `Proved`, any `Refuted` → `Refuted`, else `Unknown`.

**Review must answer before coding:**
1. Z3 thread-safety: one `Context`/solver per thread, never shared? Verify against
   the `z3` crate's `Send`/`Sync` impls and pick the unit of parallelism
   (per-VC vs per-SCC partition — per-VC is simpler and matches the existing loop).
2. Determinism: fixed thread count? Fixed Z3 seed (`SolverConfig`)? Partition and
   aggregation order fixed regardless of completion order — results must be
   bit-identical at any thread count.
3. Resource limits per thread (timeout/rlimit already in `SolverConfig`); total
   wall-clock bound for many-VC specs.
4. Single-VC latency must not regress (rayon pool spin-up on a 1-obligation proof).

**Likely files:** `crates/codegraph-proof/Cargo.toml` (add `rayon` workspace dep),
solver loop in `crates/codegraph-proof/src/lib.rs`, seed plumbing in
`crates/codegraph-proof/src/solver.rs`.

**Gate tests:** determinism suite (same spec → identical `ProofOutput` at 1 and N
threads, repeated runs); a refuted-among-proved aggregation fixture; timing guard
for the single-VC case.

## 8.2 Quantifiers + solver capability negotiation — design-review brief

**Goal:** `Forall`/`Exists` specs actually check; solver reports supported logics at
startup. **Starting point (cheaper than the original catalog assumed):** the syntax
exists (`spec.rs:110-115`, with substitution support at `spec.rs:392-397`) and is
rejected at `spec.rs:285` as `UnsupportedExpr`. The work is translation, not parsing.

**Review must answer before coding:**
1. Instantiation strategy: Z3 E-matching with explicit `Pattern`s in the spec, MBQI,
   or both behind a config knob? Decidability boundary to document (which spec
   shapes return `Unknown` with which reason — never hang, never silently drop).
2. Where capability lives: a `capabilities()` query on the solver trait
   (`crates/codegraph-proof/src/solver.rs`) returning supported logics/features;
   unsupported spec features become `Unknown { reason: "unsupported: quantifiers" }`
   at check time, not errors at load time.
3. Solver coupling: `Pattern`/quantifier flags are Z3-specific — keep them behind
   the trait; the `none` solver must report quantifiers unsupported identically.

**Likely files:** `crates/codegraph-proof/src/spec.rs` (lift the rejection at
`:285` into a capability check), `crates/codegraph-proof/src/solver.rs` +
Z3 backend (quantifier translation), `crates/codegraph-proof/src/symbolic.rs`
if VC generation needs quantifier-aware assumption handling.

**Gate tests:** quantified spec that Z3 proves; quantified spec that times out →
`Unknown` with reason; `solver = "none"` + quantified spec → `Unknown`, not panic;
capability mismatch reported at startup config validation.

## 8.5 Diff-scoped proving — design-review brief

**Goal:** re-prove only changed functions and affected callers. **Input exists:**
`codegraph_graphcode_diff` output (touched symbols, call-site changes). **Builds on
8.4:** the cache key is what makes "only re-prove" cheap to scope.

**Review must answer before coding:**
1. Soundness of scoping (the catalog's open question): a callee whose *contract*
   changed but whose signature/diff didn't — recommendation: any `[[effect_rules]]`
   or spec change touching a callee invalidates all its transitive callers, diff or
   no diff. Confirm or refute in review.
2. Caller closure computation: transitive `codegraph_callers` over the *new* index;
   what happens to symbols deleted by the diff?
3. Verdict propagation: `Proved`/`Refuted`/`Unknown` combine upward how, and what
   does "scoped" mean in the reported completeness (must say which obligations were
   served from cache vs re-proved)?
4. Entry point: new MCP tool, or a flag on `codegraph_proof`? (New tool changes the
   tool count in `crates/codegraph-mcp/src/response_tests.rs` and needs a binary
   rebuild/reinstall for agents to see it.)

**Likely files:** new module in `crates/codegraph-mcp` or `crates/codegraph-proof`
for scoping; diff types already re-exported at crate roots (see `#69`).

**Gate tests:** fixture diff changing a leaf → only its caller closure re-proves
(cache counters); contract-only change → callers invalidated; unchanged subgraph →
all served from cache with completeness saying so.

## 8.3 Invariant inference + effect-aware summaries — design-review brief

**Goal:** synthesize loop invariants (from sandbox traces / graph patterns) and
callee effect summaries (from `[[effect_rules]]`), so more obligations close.
**Hard soundness rule:** inferred facts are *candidate obligations only* — the
solver must discharge them; an inferred invariant that fails validation is dropped
and reported, never assumed. This is the item most likely to launder assumptions
into proofs if built carelessly.

**Review must answer before coding:**
1. Inference source and shape: template-based (bounds, monotonicity, equalities from
   traces) vs ML heuristic? Recommendation: templates only in v1 — auditable,
   each template maps to one obligation shape.
2. Validation path: invariant → `LoopInvariant` obligation (`spec.rs` already
   exports the type) → solver must prove initiation + preservation before use.
3. Summary source: `[[effect_rules]]` in `.codegraph/config.toml` as the summary
   store; conflicts between rules and inferred summaries resolve to `Unknown`.
4. Provenance in output: every verdict depending on an inferred (even validated)
   fact lists it under `assumptions` with source `inferred` — consumers must be
   able to discount it.

**Likely files:** `crates/codegraph-proof/src/symbolic.rs` (obligation shapes),
`crates/codegraph-sboxes` (trace mining), `crates/codegraph-extract/src/config.rs`
(summary rules).

**Gate tests:** inferable invariant validates and closes an obligation; wrong
candidate invariant is rejected by the solver and the verdict falls back to
`Unknown` (never `Proved`); summary-dependent verdict lists the assumption.

## 8.1 Typed heap, pointers, arrays, structs — design-review brief

**Goal:** memory-safety and data-structure obligations. **Starting point:** nothing
exists — `Sort` (`spec.rs:42`) is `Bool/Int/BitVec/Unknown`; `symbolic.rs` has no
memory model. Largest item; proposed last, after 8.2 (quantified array/struct
reasoning is a prerequisite for useful bounds claims).

**Review must answer before coding:**
1. Memory model choice: flat (single address→value map, may-alias everywhere) vs
   region-based vs separation logic. Recommendation: flat first — weakest alias
   precision needed, honest `Unknown` where aliasing is undecidable. Separation
   logic only if a concrete consumer case demands it.
2. `Sort` extensions: `Ptr { pointee: Box<Sort> }`,
   `Array { elem: Box<Sort>, len: Option<Box<Expr>> }`,
   `Struct { fields: Vec<(String, Sort)> }` — serde shape is a stable contract;
   choose field names/tags deliberately (marker/ID stability rule applies to
   serialized forms consumers persist).
3. VC kinds: `MemorySafety`, `Load`, `Store`, `Alias`, `Modifies` — which are
   obligations vs assumptions, and how `Modifies` interacts with existing
   `[[effect_rules]]` summaries from 8.3.
4. Solver mapping: Z3 arrays + uninterpreted functions for heap; quantified frame
   conditions via 8.2 patterns; out-of-bounds → `Refuted` only when the model is
   concrete, else `Unknown`.

**Likely files:** `crates/codegraph-proof/src/spec.rs` (`Sort`, validation),
`crates/codegraph-proof/src/symbolic.rs` (alloc/load/store/alias),
`crates/codegraph-proof/src/vc.rs` (new `VcKind`s), Z3 backend translation.

**Gate tests:** in-bounds access proves; out-of-bounds refutes with a concrete
model; may-alias store → `Unknown` with alias reason (never a guessed verdict);
struct field load/store round-trip.

---

## Replay usability backlog (post-7b)

Usability follow-ups for effective replay use, split by cost. P0 and P1 shipped
with 7b; P2 items need their own design review when unparked.

- **P0 (shipped with 7b):** `return_compared` per outcome + `Replay:` counts in
  the report; troubleshooting order in `docs/codegraph.md`; mock_dirs
  cross-link in `docs/configuration.md`; skill worked example + evidence gate
  recipe.
- **P1 (shipped on the same branch):** eligible=0 warning assumption when
  `replay_mode` is on but no outcome is replayable; `codegraph doctor` prints
  resolved solver + replay mode and warns when the binary lacks `solver-z3`;
  `codegraph sandbox <entry> --scaffold-mocks` writes stub mocks for missing
  callees (never overwrites).
- **P2 (design pending):** group compilation with caller-tagged trace events
  (today replay compiles the entry alone, so owned callees must be mocked);
  bounded loop/switch replay (today never validated); `SandboxModule` cache
  keyed `(entry, index_version)` (= 8.4 minimal); CLI `codegraph prove` for
  non-MCP/CI use.

## Per-item gate (all items)

1. Design review recorded above + `decisions.tsv` entry (8.7's design is already
   complete; corrections noted inline).
2. Implementation branch; conventional commit.
3. Verification per AGENTS.md, in order:
   `cargo fmt --all` → `cargo clippy --workspace --all-targets -- -D warnings`
   (plus storage-feature clippy when touching `codegraph-graph`) →
   `cargo test --workspace` (4 `storage::redis` failures without redis-server are
   pre-existing) → targeted regression suites for the touched area.
4. PR; CI green (test matrix + clippy + web build); no coverage regression.
5. Any tool-surface change: rebuild/reinstall the `codegraph` binary — agents see
   the installed binary, not `target/debug`.

## Risks

- **Scope creep:** mitigated by per-item gates and this fixed order; an item that
  fails its design review returns to "design pending" without blocking later
  independent items (8.6 is independent of 8.4/8.5).
- **Solver coupling:** 8.2/8.6 must keep Z3 specifics behind the solver trait;
  capability negotiation (8.2) is the mechanism that keeps `solver = "none"`
  honest.
- **Performance:** 8.4 + 8.6 must not regress single-VC latency — both gate tests
  assert this.
- **7b reversal risk (8.7):** sandbox replay evidence is weaker than it looks
  (`guided` especially). The evidence label, report footer, docs, and skill all
  carry the caveat; `validated` must never be quoted as runtime proof.
