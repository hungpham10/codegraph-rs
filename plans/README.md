# Plans directory

Per-phase implementation plans for CodeGraph. Newest phase last. An entry is implementable when it names files, steps, tests, and a verification command; otherwise it is a sketch.

| Phase | File | Status | Note |
|---|---|---|---|
| 00–03 | (not present) | Implemented | Tracked in `decisions.tsv` and session history; no plan files in this tree. |
| 04 | `04-spec-ir-symbolic.md` | Referenced, not present | Cited by `docs/proof-system-design.md`; file does not exist in this repo. |
| 05 | `05-branches-loops-contracts.md` | Referenced, not present | Cited by `docs/proof-system-design.md`; file does not exist in this repo. |
| 06 | (not present) | — | No plan file; no reference. |
| 07 | `07-counterexample-replay.md` | Shipped, not present | Phase 7a structural replay (`GraphReplayer`) is implemented; Phase 7b (sandbox-backed) is parked. The shipped contract is in `docs/codegraph.md:88-105`. |
| 08 | `08-advanced-semantics.md` | Design complete, execution deferred (parked) | Proposal only: full design for 8.7 (sandbox replay modes), design-review briefs for 8.1–8.6, proposed order 8.7 → 8.4 → 8.6 → 8.2 → 8.5 → 8.3 → 8.1. Unparking requires an explicit decision recorded in `decisions.tsv`. `[proof] replay_mode` does not exist in the shipped config. |
