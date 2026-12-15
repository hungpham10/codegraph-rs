---
name: codegraph-security-review
description: Security-focused analysis with CodeGraph — use when hunting unvalidated paths, panic/error paths, or simulating how a change alters runtime behavior in a sandbox.
---

# Security Review with CodeGraph

Use CodeGraph's marker search and sandbox simulation to find dangerous control-flow paths and prove (in a mocked sandbox) how a function behaves on different branches — without executing the real program.

## 1. Hunt patterns with `codegraph_search_flow`

Effects (semantic classes like `sql_query`, `http_call`, `panic`) and markers (`throw`, `try_start`, `loop`, …) are how call sites get classified — see the "Effects & markers" section in the codegraph-development-workflow skill. Rules are customized via `[[effect_rules]]` in `.codegraph/config.toml` or the `codegraph_config_effects` MCP tool (changes require a re-index to re-classify call records). Typical pattern uses: `panic` for crash paths, custom effects you declared (e.g. `sql_query`) as tokens in a pattern.

Pattern = comma-separated tokens: numeric symbol ids, marker names, or symbol names.

| Goal | Pattern |
|---|---|
| Error/panic paths without a nearby catch | `THROW` (then inspect flows for missing `CATCH`) |
| Exception handling structure | `THROW,CATCH` |
| Unbounded-looking loops | `LOOP` (review `loop_cap` and exit conditions) |
| Entry points into a subsystem | `CALL_ENTER` / specific callee names |
| Flows containing a known-dangerous call | `my_sql_exec,THROW` or the call name alone |

Use `codegraph_references {query: "dangerous_lib_call"}` to find every call site of a library function (includes unresolved external calls), then walk each site with `codegraph_flow` to check the guards above it.

For a dangerous **target** function, enumerate every path that can reach it with `codegraph_explore_flow {target_id}` — it returns all caller→target paths with call/return/throw/branch info. Defaults: `max_depth: 32` (forward frames; backward uses caller hops), `max_paths: 1`, `max_loop_iter: 2`. Raise `max_paths` to enumerate branch arms, and set `max_loop_iter: 1` when one pass through a loop body is enough. Read `SliceStatus`/`FlowCompleteness`: a `Partial` path is not a complete enumeration. For a structured verdict, pass the same guard/target ids to `codegraph_proof` with a `GuardedReachability` or `NoUnauthorizedReach` claim. Unvalidated-input review = for each returned path, check where the guard (if any) sits relative to the entry.

### Mandatory Proof Claims for Security Review

For every sensitive operation (SQL execution, HTTP call, file write, crypto, auth decision):

1. **Guarded Reachability**: Every path to the sensitive call passes through the
   authorization guard.

   ```json
   codegraph_proof {
     "claim": {
       "kind": "GuardedReachability",
       "data": { "entry_id": <app_entry>, "target_id": <sensitive_call>, "guard_ids": [<auth_check>] }
     }
   }
   ```

2. **No Unauthorized Reach**: No path reaches the sensitive call without passing
   through at least one authorized guard.

   ```json
   codegraph_proof {
     "claim": {
       "kind": "NoUnauthorizedReach",
       "data": { "entry_id": <app_entry>, "sensitive_ids": [<sensitive_call>], "authorized_guard_ids": [<auth_check_1>, <auth_check_2>] }
     }
   }
   ```

**Interpretation:**

| Verdict | Action |
|---------|--------|
| `proved` | Property holds; cite the evidence in the review. |
| `refuted` | **Blocking finding**. The `counterexample.path` shows the exact bypass. |
| `unknown` | **Review finding**. The `completeness.reasons` list why (e.g., `MissingContract` on an external auth library). The author must either provide a contract or accept the risk. |

**Never** treat `unknown` as a pass for a security property.

Claim data takes **symbol ids**, not names. Resolve them with `codegraph_search_symbol` first, and re-resolve after `codegraph_index` because ids are per-snapshot. `environment_models` are untrusted assumptions: a claim that depends on one comes back `unknown` with the assumption listed, so it does not discharge the security property. A `Spec` claim is reported separately and stays `unknown` until the solver phase; it is not a substitute for the graph claims above.

## 2. Simulate with `codegraph_graphcode_sandbox`

Run a function's compiled flow with mocks for callees:

```json
codegraph_graphcode_sandbox {
  "node": 1234,
  "args": [1, 2, 3],
  "mocks": {"read_config": "fn(args) { 0 }"},
  "branch_policy": "if_true",
  "loop_cap": 10
}
```

- `mocks` maps callee names to Rhai `fn` bodies — every callee reachable from the entry must have a mock or the call fails with `missing_mocks`; the response lists any callees that ran unmocked.
- `branch_policy: "if_true" | "if_false"` forces branch decisions (guards' *text* is not evaluated); sweep both to cover both sides.
- `loop_cap` bounds iterations — raise it only when auditing a loop body.
- Output: ordered mock invocations, branch decisions, entry return value. Anything that runs without a mock appears in `missing_mocks`.
- The trace follows **structure only**. Guard text is not evaluated and numeric arithmetic is not modeled, so `return` is an abstract `i64`. A resource-leak claim from mock order is evidence about the model; confirm it against the real code.

## 3. Compare behavior across a change

- `codegraph_graphcode_diff_simulate {diff, entry, args, mocks}` — run the sandbox on the current index AND a temporary index built from `base_ref` (default HEAD = pre-change), then compare traces (mock call order, branch decisions). Requires a git repo.
- `codegraph_graphcode_origin_simulate {entry, ref: "origin/main"}` — same comparison without a diff (working tree vs a ref).

Use these to demonstrate: a guard now skipped, a call now unreachable, a new panic path, or changed call ordering.

## Compose with pstack principles

Read the leaf skill for each principle you apply.

| pstack skill | Composition |
|---|---|
| `principle-boundary-discipline` | Put guards at system boundaries, then prove `NoUnauthorizedReach` with the boundary guard ids as `authorized_guard_ids`. |
| `principle-fix-root-causes` | A `refuted` claim names the bypass path. Fix the first missing guard or wrong order, not the downstream symptom. |
| `principle-prove-it-works` | A sandbox trace proves call order and branch choice only. Confirm the real app/test still handles the input. |
| `create-formal-verification-skill` | When the security property needs every input, arithmetic, concurrency, or a state machine, generate a real formal-verification skill instead of stretching a graph claim. |
| `principle-query-the-graph-first` | Enumerate reachability with `codegraph_explore_flow`; read files only after the graph names the line. |
| `principle-encode-lessons-in-structure` | Encode a recurring bypass as an `[[effect_rules]]` entry, a proof claim in the project verify skill, or a regression test. |

## Review checklist

1. Enumerate `THROW` flows in changed code; verify each has a catch or documented escalation.
2. For each external input, walk `codegraph_flow` upward from the consuming call — is there a guard before it?
3. Simulate both branch policies on handlers; check mock-call order for resource leaks (e.g., lock taken, never released on the throw path).
4. `diff_simulate` every behavioral change; report trace deltas as evidence.
5. Contracts: marker ids and serialized types must not be renumbered; markers must not be inserted between `CALL_ENTER` and `CALL_EXIT`.
6. Re-index after code or effect-rule edits, then re-run the proof. A pass covers the indexed snapshot, the claim budget, and the modeled structure only.

All simulate tools are **read-only** — the index is never mutated, no code is executed for real.
