---
name: codegraph-proof-verdicts
description: Read a codegraph_proof result correctly — evidence, completeness, assumptions, and unused models. Use whenever interpreting a proof verdict before accepting, blocking, or retrying a claim.
---

# Read `codegraph_proof` output

Never quote `status` alone. Report in this order: `status` → `completeness` → `assumptions`/`unused_models` → `evidence` or `counterexample` → (Spec only) `spec`.

## 1. Status

| `status` | Report it as | Then do |
|---|---|---|
| `proved` | proven **for the explored paths in this entry flow** | cite `evidence`; check vacuity (§2) |
| `refuted` | blocking violation | cite `counterexample.path` file:line steps; fix code or claim |
| `unknown` | **inconclusive, never a pass** | act on `completeness.reasons` (§3), then retry once |

## 2. Evidence (only with `proved`)

`evidence[]` = `{kind, description, path[]}`; each `path[]` step = `{step_kind, chain_pos, symbol_id, symbol_name, file, line, marker, condition}`.

- `universal_witness` — every explored path satisfies the claim (`path` is usually empty; read `description`, which states the count).
- `existing_witness` — one path satisfies it (used by `Reachable`; its `path` is the witness).
- **Vacuous proof:** `description` contains `holds vacuously` / `no path reaches …` (GuardedReachability, CallOrder). Report: "proved vacuously — nothing reaches the target in this flow", and add a `Reachable` check if reachability itself matters.
- `counterexample` kind is reserved in the enum; a refuted graph claim returns `counterexample.path`, not `evidence`.
- Sanity-check the witness: if an `existing_witness` path does not visibly reach the target (e.g. only the ENTRY step), flag the evidence as inconsistent instead of accepting blindly.

## 3. Completeness — why `unknown`, what to change

`completeness = {fully_explored, budget_exhausted, reasons[], paths_examined, states_examined}`. Act on each reason:

| `reasons[]` (snake_case) | Fix |
|---|---|
| `state_cap` / `step_cap` / `depth_cap` / `loop_cap` | raise only that budget field (`max_states`/`max_steps`/`max_depth`/`max_loop_iter`); `loop_cap` only if you claim repeated iterations |
| `missing_symbol` | an id is absent from the entry flow: re-index, resolve ids again, or pick the entry that contains them |
| `environment_model` | verdict depends on a model (§4) — accept the risk explicitly or drop the model; retrying with more budget won't help |
| `unresolved_call`, `missing_contract`, `unsupported_*`, `no_predicate` | semantic gap (unmodeled call, missing callee summary/predicate, unsupported feature): resolve it, run the real code, or record the gap |
| `solver_unavailable` / `solver_timeout` / `solver_resource_limit` | Spec only: build with `solver-z3` + set `[proof] solver="z3"`, or raise `solver_timeout_ms`/`solver_rlimit` |
| `decomposition_cap`, `solver_translation_failure`, `indeterminate_handler` | report as a tool/coverage finding; do not retry blindly |

Rules: `fully_explored=true` ⇔ `reasons` empty. `budget_exhausted=true` only for the four `*_cap` reasons. Low `paths_examined`/`states_examined` with `unknown` means exploration stopped early — that is the gap, not evidence. **Anomaly guard:** if `status=proved` but `reasons` is non-empty or `fully_explored=false`, treat it as proved only for the explored paths and retry after raising the named cap before claiming a universal result.

## 4. Assumptions and unused models

`assumptions[] = {source, description, affects_proof}` (source is camelCase, e.g. `llmInferredModel`).

- Any entry with `affects_proof=true` caps the verdict at `unknown` (adds reason `environment_model`) — except a clean `refuted` whose counterexample path avoids the modeled callee, which stays `refuted`. Never upgrade such a result to `proved`.
- `unused_models[]` matched no call site or did not affect the verdict: the verdict stands; fix or drop the model, and do not cite it as support.
- MCP forces every `environment_models` entry and every supplied `spec` to `source: llmInferredModel`. State that provenance when you rely on it.

## 5. Spec is a separate verdict

`spec` (when present) is never merged into the top-level `status`. Read `spec.status` + `spec.outcomes[]` (`{kind, status, reason?, at, model?, replay?}`) and `spec.completeness`/`spec.assumptions` separately; report graph and spec verdicts in two sentences. `solver_unavailable` per outcome = solver not configured/built.

## One-line report template

`status=proved (universal_witness, "all N path(s)…"); completeness=fully_explored, reasons=[]; assumptions=none; scope: entry flow <id>, budget <…>` — adapt for `refuted` (cite first `counterexample.path` step) and `unknown` (cite `reasons` + the fix you applied).
