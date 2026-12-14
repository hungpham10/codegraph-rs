# Proof System Implementation Plans

This directory contains detailed implementation documents for each phase of the CodeGraph proof system. The phases are sequential; each depends on the gate of the previous phase passing.

## Phase Dependency Graph

```
00 — Semantics & Soundness Gate (DONE)
   |
   v
01 — Proof Kernel (DONE)
   |
   v
02 — Flow API Integration
   |
   v
03 — MCP Tool: codegraph_proof
   |
   v
03A — LLM Environment Models
   |
   v
04 — Spec IR & Bounded Symbolic Semantics
   |
   v
05 — Branches, Joins, Loops, Contracts
   |
   v
06 — Z3 Constraint Layer (DONE)
   |
   +-------------------+
   |                   |
   v                   v
07 — Counterexample   09 — Review-Lifecycle
   Replay & UX (DONE)  Skills (DONE)
   |
   v
07b — Sandbox-Backed   (backlog, optional backend)
    Replay & UX

08 — Advanced Semantics & Optimization
   (backlog, non-blocking; each item reviewed independently)
```

## Status Table

| Phase | Document | Status | Primary Crate / Files |
|-------|----------|--------|----------------------|
| 00 | `00-semantics-spec.md` | ✅ Done | (design doc only) |
| 01 | `01-proof-kernel.md` | ✅ Done | `crates/codegraph-proof/src/lib.rs`, `kernel/claims.rs`, `ir.rs` |
| 02 | `02-flow-api-integration.md` | ✅ Done | `crates/codegraph-graph/src/flow/`, `crates/codegraph-api/src/lib.rs` |
| 03 | `03-mcp-tool.md` | ✅ Done | `crates/codegraph-graph/src/flow/`, `crates/codegraph-mcp/src/tools.rs` |
| 3A | `03a-environment-models.md` | ✅ Done | `crates/codegraph-proof/src/lib.rs`, `kernel/claims.rs`, `crates/codegraph-mcp/src/tools.rs` |
| 04 | `04-spec-ir-symbolic.md` | ✅ Done (2026-12-13) | `crates/codegraph-proof/src/spec.rs`, `symbolic.rs`, `vc.rs`, `ir.rs` (Marker/P0 fixes) |
| 05 | `05-branches-loops-contracts.md` | ✅ Done (2026-12-13) | `crates/codegraph-proof/src/symbolic.rs`, `spec.rs`, `vc.rs` (`kernel/claims.rs` unchanged) |
| 06 | `06-z3-constraint-layer.md` | ✅ Done (2026-12-14) | `crates/codegraph-proof/src/solver/` (`solver-z3` opt-in) |
| 07 | `07-counterexample-replay.md` | ✅ Done (2026-12-15) | `crates/codegraph-proof/src/replay.rs` (structural replay + report; sandbox adapter deferred) |
| 07b | `07b-sandbox-replay.md` | ❌ Not started | `crates/codegraph-proof/src/replay.rs`, `crates/codegraph-sboxes/` (optional backend) |
| 08 | `08-advanced-semantics.md` | 📋 Backlog (non-blocking) | `crates/codegraph-proof/`, `crates/codegraph-sboxes/` |
| 09 | `09-review-skills.md` | ✅ Done (2026-12-14) | `skills/`, `docs/codegraph.md`, `crates/codegraph-mcp/src/response_tests.rs` |

## Gate Checklist (per phase)

Every phase must pass these gates before the next begins:

1. **fmt** — `cargo fmt --all`
2. **clippy** — `cargo clippy --workspace --all-targets -- -D warnings`
3. **workspace tests** — `cargo test --workspace` (4 Redis failures expected without server; confirm standalone)
4. **focused tests** — `cargo test -p codegraph-proof`, `cargo test -p codegraph-proof --features solver-z3`, `cargo test -p codegraph-graph --test trace_flow_tests`, and `cargo test -p codegraph-mcp proof`
5. **algorithm review** — before Phase 4, Phase 6, Phase 8 (per backlog item)
6. **MCP contract review** — before Phase 3

## Key Repository Paths (verified)

| Concept | Path |
|---------|------|
| Proof crate | `crates/codegraph-proof/` |
| Proof kernel | `crates/codegraph-proof/src/kernel/claims.rs` |
| Public API | `crates/codegraph-proof/src/lib.rs` |
| Graph flow types | `crates/codegraph-graph/src/flow/types.rs` |
| Flow explorer | `crates/codegraph-graph/src/flow/engine.rs` |
| Full-flow trace | `crates/codegraph-graph/src/lib.rs` → `trace_full_flow` |
| API surface | `crates/codegraph-api/src/lib.rs` |
| MCP tools | `crates/codegraph-mcp/src/tools.rs`, `lib.rs` |
| Core types | `crates/codegraph-core/src/semgraph.rs` |
| Skills | `skills/` (5 files) |

## Shared Conventions

- **Marker IDs** (1-29) and serialized types are a stable contract — never renumber. `codegraph_core::Marker` is the single source of truth for control markers; the proof IR wraps it (`CFGNodeKind::Marker(Marker)`) instead of copying `u64` constants.
- **Amended plans**: Phases 4–5 were amended after a CodeGraph review (`04` §11, `05` §11): `Marker`-based IR, `CALL_EXIT`/`validate_chain`/branch-helper P0 fixes first, spec-supplied predicates and loop updates, `ProofInput.spec`/`ProofOutput.spec` separate from the graph status, `kernel/claims.rs` unchanged in Phase 5, and all spec verdicts `Unknown` until Phase 6.
- **Three-valued result**: every proof outcome is `proved` | `refuted` | `unknown` with an explicit reason.
- **Incompleteness is first-class**: path caps, loop caps, state/step/depth caps, caller-depth caps, cross-function throw limits, unresolved symbols, missing contracts, abstracted recursion, unsupported markers, stale indexes, and lack of predicates are all explicit reasons.
- **No runtime arithmetic claims**: the graph proves structural properties only until Phase 4+.
- **Default binary stays static**: the `solver-z3` feature is opt-in; default build has no native dependency.
- **MCP tool count**: 38 visible tools, including `codegraph_explore_flow` and `codegraph_proof`.
- **Skills**: five files in `skills/` (48-80 lines each); keep size budget, link to `docs/codegraph.md`.

## How to Use These Docs

- Each document follows the same 10-section schema.
- Sections 1-3 establish goal and context; 4-6 are the implementation spec; 7-10 are verification and risk.
- The "Current state" section in each doc is the source of truth for what exists *before* that phase begins.
- If assumptions change during implementation, add an "Amendments" section rather than rewriting.

---
*Generated from the approved plan at `.grok/sessions/.../plan.md` on 2026-12-12.*