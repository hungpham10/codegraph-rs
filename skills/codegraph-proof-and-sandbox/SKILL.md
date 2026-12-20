---
name: codegraph-proof-and-sandbox
description: Verify structural claims and modeled behavior with CodeGraph — use when a change depends on "every path passes through X", "nothing reaches Y without Z", call order, branch selection, or a before/after trace comparison.
---

# Proof and Sandbox with CodeGraph

Two read-only verification tools sit on the indexed flow graph:

| Tool | Answers | Mutates anything? |
|---|---|---|
| `codegraph_proof` | Does a structural claim hold on **every explored path**? | No |
| `codegraph_graphcode_sandbox` | Which calls run and which branches are taken for one entry flow? | No; runs JIT code with Rhai mocks, not the real program |

Use them for **structure and control flow**, not for values, arithmetic, rendering, or binary execution. For those, run the real code.

> **Tool names:** the live MCP surface is `codegraph_proof`, `codegraph_graphcode_sandbox`, `codegraph_graphcode_diff`, `codegraph_graphcode_diff_simulate`, `codegraph_graphcode_origin_simulate`, and `codegraph_explore_flow`. Older pstack text still says `codegraph_trace_full_flow`; use `codegraph_explore_flow` instead.

## Configuration

Both tools read `<workspace>/.codegraph/config.toml` at call time. The **graph claims** (`Reachable`, `Unreachable`, `GuardedReachability`, `NoUnauthorizedReach`, `CallOrder`) need no solver and no extra config. Only the optional `spec` uses `[proof]`; sandbox runs use `[sandbox]`.

An MCP-supplied `spec` is forced to `source: llmInferredModel`, reported separately, and never treated as a user contract. Do not present a spec result as a pass.

### Configure the Z3 solver

Z3 is only for the optional **`Spec`** claim. It turns a symbolic-execution VC into a `sat`/`unsat` answer so a spec obligation can move off `unknown`. Graph claims ignore it.

```toml
[proof]
solver = "z3"
solver_timeout_ms = 30000     # per-query; must be > 0
solver_rlimit = 10000000      # Z3 resource limit; must be > 0
replay_mode = "off"           # sandbox replay of refuted obligations: off|policy|guided|auto (or per-call "replay_mode" argument)
```

- `solver-z3` is a **build feature**. Release archives, `.deb`/`.rpm`, AUR, and Homebrew link a prebuilt static libz3. A local build needs `cargo build --release --features solver-z3`; without it, `solver = "z3"` still resolves but every obligation reports `solver_unavailable`.
- Runtime selection never substitutes a backend. A compiled backend is not chosen implicitly, so the `solver` key must say `"z3"`.
- Zero limits and unknown solver names are configuration errors, not warnings.
- `solver_timeout` and `solver_unavailable` are `unknown` reasons, not failures of the code. Raise `solver_timeout_ms`/`solver_rlimit` or fix the build; do not call the property proven.
- Even with Z3, an MCP-supplied `spec` carries `source: llmInferredModel` and is reported separately. Treat a speculation result as a hypothesis, and say which artifact (structural claim, spec VC, or real run) you actually verified.

### Theories for spec expressions

When a spec needs domain math (distance, energy, a polynomial invariant), define
it once in a `.theory` file instead of restating the formula at each position.

```text
# theories/geometry.theory
def dist2(x1, y1, x2, y2) = (x1 - x2)^2 + (y1 - y2)^2
def slope_of_square(x) = derivative(x^2, x)
```

```toml
[proof]
theory_files = ["theories/geometry.theory"]
```

Reference a definition wherever an expression is accepted (`pre`, `post`,
`asserts`, `branch_conditions`, `loop_conditions`, `loops[].invariant`) with
`{"kind":"call","args":{"name":"…","args":[…]}}`. Definitions are expanded
before validation. `derivative(f, x)` applies the sum, product, and power rules
to the expanded body, so defined functions need no derivative declarations.

Report the limits: the language is Boolean/integer arithmetic; division and
modulo are rejected inside `derivative`; integral coefficients must divide
evenly; quantifiers and arrays are unsupported, so `sorted`-style predicates
stay `unknown` (`unsupported_quantifier`). Opaque functions cannot be
differentiated. A failed expansion is an unsupported obligation — never a pass.

## Sandbox and Rhai

Sandbox tuning lives in `[sandbox]` and can be overridden per call:

```toml
[sandbox]
mock_dirs = ["sandbox/mocks"]  # dirs (relative to workspace root) with *.rhai mocks
loop_cap = 10                  # max iterations per loop condition (termination guarantee)
branch_policy = "if_true"      # "if_true" | "if_false"; anything else is an error
```

Missing `[sandbox]` or a missing config file gives these defaults. Per-call `args`, `mocks`, `branch_policy`, and `loop_cap` override the config for that run.

### The Rhai mock contract

A mock is a Rhai function named after the callee, taking **one array of i64** (`args`) and returning an i64:

```rhai
// sandbox/mocks/order.rhai
fn get_stock(args) { 100 }
fn insert_order(args) { args[0] * 2 }   // bodies may read args
fn send_email(args) { 0 }
```

- Every `*.rhai` file under each `mock_dirs` entry is loaded and merged into one mock library.
- **Inline mocks** (`mocks` tool arg) map callee name → source and replace file mocks of the same name.
  - Body-only source (`"77"`, `"args[0] * 10"`) is wrapped as `fn <name>(args) { <source> }`.
  - A full `fn <name>(args) { … }` script is used as-is.
- Values are abstract `i64`. A mock returning `2` does not mean the real callee returns `2`; it means this branch sees `2`.
- Callee names that are not valid Rhai identifiers (for example `Foo::bar`) cannot be mocked inline. Mock a higher-level wrapper or fall back to the real test.

### Link failures vs run-time misses

- **Link time**: before compiling, every callee the flow will dispatch must have a mock. Missing ones abort with `link failed — no mock configured for callee(s): a, b`. Supply exactly those names, then call again.
- **Run time**: a mock that goes missing only during the run records the miss and returns `0`; the names surface in `missing_mocks`. A non-zero `missing_mocks` means the trace is incomplete.

### Control-flow policy

- `branch_policy` picks the arm for **every** `if`: `if_true` takes then, `if_false` takes else. The guard **text is never evaluated**.
- Loops run while a per-condition counter is `<= loop_cap`; `loop_cap` is the termination guarantee.
- `switch` takes the first case once. `sequence` renders `"if:1"`, `"loop:0"`, `"switch:0"`, `"call:<name>"`.
- To cover both arms, run twice with both policies and diff the `sequence` values. Neither run covers values or arithmetic.

## 1. Resolve the symbols first

Proof and sandbox take **symbol ids**, not names.

```json
codegraph_search_symbol {"query": "authorize_request", "match": "exact"}
codegraph_graphcode_function_scope {"id": 1234}
codegraph_explore_flow {"target_id": 2345, "max_paths": 20}
```

- `codegraph_explore_flow` with `entry_id` explores forward; with `target_id` it traces backward from callers. Exactly one id per call.
- Read `SliceStatus` and `FlowCompleteness` before treating a path list as exhaustive. `Partial { reason }` can mean `Budget`, `DepthLimit`, `LoopCap`, `CallerDepth`, `PathCap`, `UnresolvedType`, `IndeterminateHandler`, or `UnresolvedDispatch`.

## 2. Write the claim before you prove it

`codegraph_proof` takes `{ "claim": { "kind", "data" } }` plus optional `budget`, `file`, `spec`, and `environment_models`.

| Claim | Data | Use it for |
|---|---|---|
| `GuardedReachability` | `entry_id`, `target_id`, `guard_ids` | Every path from entry to target passes through at least one guard. |
| `NoUnauthorizedReach` | `entry_id`, `sensitive_ids`, `authorized_guard_ids` | No path reaches any sensitive call without an authorized guard. |
| `Reachable` | `entry_id`, `target_id` | The target can be reached. |
| `Unreachable` | `entry_id`, `target_id` | The target cannot be reached. |
| `CallOrder` | `entry_id`, `target_id`, `required_order` | Every path to target calls the required symbols in order. |
| `Spec` | `entry_id` + `spec` | Functional spec check. `unknown` under `solver = "none"`; Z3 can resolve supported obligations. An MCP-supplied spec is LLM-inferred and stays untrusted. |

When `budget` is omitted, the explorer defaults apply: `max_states: 20000`, `max_steps: 50000`, `max_depth: 32`, `max_loop_iter: 2`. Tighten `max_loop_iter` for loops whose repeated iterations you are not claiming to cover, and raise the caps when `unknown` reports `depth_cap`, `state_cap`, or `step_cap`. (`max_paths` belongs to `codegraph_explore_flow`, not to the proof budget.)

## 3. Read the verdict honestly

| Verdict | Meaning | Action |
|---|---|---|
| `proved` | The claim holds for every explored path; cite `evidence`. | Accept the structural claim, with its scope. |
| `refuted` | A bypass exists; `counterexample.path` is a concrete `file:line` sequence. | **Blocking finding.** Fix the code or the claim. |
| `unknown` | The graph or budget cannot decide; `completeness.reasons` says why. | **Review finding, never a pass.** Resolve the gap or record the accepted risk. |

`environment_models` are **untrusted assumptions**. A claim that depends on one returns `unknown` and lists the assumption. Do not launder an assumption into a proof.

A `Spec` result is reported separately from the graph claim. With `solver = "none"` (default) every obligation is `unknown` with `solver_unavailable`; `solver = "z3"` can resolve supported obligations (see **Configure the Z3 solver**). An MCP-supplied spec is LLM-inferred and stays untrusted. A `structural_only` replay validates the recorded path facts; it does not execute the code or check arithmetic.

**Sandbox replay (Phase 7b).** With `[proof] replay_mode` set to `"policy"`, `"guided"`, or `"auto"` (default `"off"`; or pass `"replay_mode"` directly in the `codegraph_proof` call to override it for that call), a refuted obligation with a model is executed in the JIT sandbox and its trace compared against the structural path; the replay `status` can become `validated` or `mismatch`. Always read the `evidence` label: `"unsteered"` (`policy`: uniform branch policy, configured mocks only) is independent runtime-structure evidence — cite it when a verdict backs a claim; `"guided"` (recorded arms forced, missing callees zero-mocked) only proves the lowered CFG realizes the path, never runtime reachability — do not promote it to a pass. `auto` falls back from policy to guided only on mixed branch polarities, never on missing mocks. Paths crossing **loops, switch, or try/catch are never `validated`** by replay, and fixed-width arithmetic is not verified in any mode.

**Worked replay example.** Config: `[proof] solver = "z3"`, `replay_mode = "policy"`, plus a mock at `sandbox/mocks/charge_payment.rhai` containing `fn charge_payment(args) { 1 }`. A refuted spec outcome whose path crosses one uniform-polarity branch and calls `charge_payment` returns `replay.status = "validated"`, `replay.evidence = "unsteered"`; the report header counts outcomes (`Replay: validated=1, ...`) and each outcome records `return_compared` (`true`/`false` when `$ret` was assigned and mocks did/didn't run). If the mock file is missing, the same call returns `not_attempted` with reason `missing mocks: charge_payment` — add the file and re-run; do not switch to `guided` to paper over it.

**Gate recipe.** Fail a check only on outcomes you intend to gate: require `replay.status == "validated" && replay.evidence == "unsteered"` for those outcomes (e.g. `jq -e` over the tool JSON). A `not_attempted` on a loop-crossing path is an expected coverage gap, not a code failure — report it as such, never as a pass. For CI gating, pin the mode in the repo's committed config rather than trusting a per-call choice made by the agent.

## 4. Run the modeled trace

```json
codegraph_graphcode_sandbox {
  "node": 1234,
  "args": [1, 0],
  "mocks": {
    "read_config": "0",
    "insert_order": "args[0] * 2",
    "send_email": "fn(args) { 0 }"
  },
  "branch_policy": "if_true",
  "loop_cap": 10
}
```

Mock contract, link-vs-runtime misses, and the branch/loop policy are in **Sandbox and Rhai** above. For this run, read the reliable signals in the response:

- Ordered `mocks` and `conds` (`if`/`loop`/`switch`, index, result) with the interleaved `sequence`.
- `missing_mocks` names any callee dispatched without a mock, which returns `0` — a non-empty list means the trace is incomplete.
- `return` is an abstract `i64`, not proof that the real value is correct.
- A new or removed call or branch shows up in `sequence`; a pure arithmetic change does not.

## 5. Compare before and after

| Question | Tool |
|---|---|
| Did this diff change the modeled trace? | `codegraph_graphcode_diff_simulate {diff, entry, base_ref}` |
| Did my uncommitted work change the modeled trace? | `codegraph_graphcode_origin_simulate {entry, ref}` |
| What does the diff structurally touch? | `codegraph_graphcode_diff {diff}` |

Compare `delta.sequence_added` and `delta.sequence_removed`. Both simulate tools are read-only; `diff_simulate` rebuilds the base tree in a temporary index, so the workspace must be a git repo.

## Worked proof: guard every path to a sensitive call

Goal: prove every path from `handle_request` (100) to `execute_query` (200) passes through `authorize` (150).

```json
codegraph_search_symbol {"query": "handle_request", "match": "exact"}
codegraph_search_symbol {"query": "authorize", "match": "exact"}
codegraph_search_symbol {"query": "execute_query", "match": "exact"}
codegraph_explore_flow {"target_id": 200, "max_paths": 20}  # backward: paths from callers into 200

codegraph_proof {
  "claim": {
    "kind": "GuardedReachability",
    "data": { "entry_id": 100, "target_id": 200, "guard_ids": [150] }
  },
  "budget": { "max_states": 50000, "max_steps": 100000, "max_depth": 16, "max_loop_iter": 2 },
  "file": "src/orders.rs"
}
```

A clean result:

```json
{
  "status": "proved",
  "evidence": [{ "kind": "universal_witness", "description": "all 3 path(s) to 200 pass a guard" }],
  "completeness": { "fully_explored": true, "budget_exhausted": false, "paths_examined": 3, "states_examined": 41 }
}
```

An `unknown` result is actionable, not a pass:

```json
{
  "status": "unknown",
  "completeness": {
    "fully_explored": false,
    "budget_exhausted": true,
    "reasons": ["depth_cap", "loop_cap"],
    "paths_examined": 0,
    "states_examined": 271
  }
}
```

Raise `max_depth` / `max_states` / `max_steps` and retry. Raise `max_loop_iter` only when you are claiming something about repeated iterations. If `reasons` names `missing_contract` or `unresolved_call`, supply an `environment_models` entry only if you accept the assumption, and expect the claim to stay `unknown` because the model is untrusted.

A `refuted` result carries `counterexample.path`: follow those `file:line` steps to the first missing guard or wrong order. That is a blocking finding, not a budget problem.

## Worked sandbox: inspect the actual modeled result

Goal: see which calls run and which branch is taken for `process_order` with `branch_policy` set both ways.

```json
codegraph_search_symbol {"query": "process_order", "match": "exact"}

codegraph_graphcode_sandbox {
  "node": 100,
  "args": [42, 7],
  "mocks": {
    "check_stock": "args[0]",
    "insert_order": "args[0] * 2",
    "send_email": "0",
    "log_skip": "1"
  },
  "branch_policy": "if_true",
  "loop_cap": 3
}
```

Read the response field by field:

| Field | What it tells you | What it does not tell you |
|---|---|---|
| `entry`, `entry_id`, `group` | Which function ran and which resolvable callees were compiled into the group. | That the group is the whole program. |
| `args` | The abstract `i64` arguments used. | That these are realistic values. |
| `return` | The entry's abstract `i64` return, possibly computed by mocks. | That the real function returns this value. |
| `mocks` | Ordered mock invocations, with args and returned values. | That real I/O happened. |
| `conds` | If/loop/switch decisions and their indexes. | That the guard expression evaluated correctly. |
| `missing_mocks` | Callees that ran without a mock and returned `0`. | That the trace is complete. |
| `sequence` | Compact `"call:<name>"` / `"if:1"` / `"loop:0"` order for diffing. | That values or arithmetic are correct. |

Then change `branch_policy` to `"if_false"` and rerun. The delta between the two `sequence` values is the branch coverage you actually observed. If a callee has no mock, the call fails before running with `link failed: no mock configured for callee(s): …`; supply exactly those names. Callee names that are not valid Rhai identifiers (for example `Foo::bar`) cannot be mocked inline; mock a higher-level wrapper or fall back to the real test.

To check a change rather than one run, keep the same `args`, `mocks`, `branch_policy`, and `loop_cap`, and compare:

```json
codegraph_graphcode_diff_simulate { "diff": "<unified diff>", "entry": "process_order", "args": [42, 7], "mocks": { "check_stock": "args[0]", "insert_order": "args[0] * 2", "send_email": "0", "log_skip": "1" } }
```

`delta.sequence_added` / `delta.sequence_removed` is the behavioral evidence. A pure arithmetic edit produces no delta, so do not claim a behavior change from an empty delta.

## Common Pitfall: Test Files Polluting the Flow Graph

**Symptom:** `codegraph_proof` returns `unknown` with `completeness.reasons: ["missing_symbol"]` even though the symbols exist in the index.

**Cause:** Test files (`*_test.go`, `*_test.rs`, etc.) are indexed and contain mock implementations of interfaces. The extractor resolves interface calls to these mocks instead of the real implementations. The proof IR only sees the mock symbols, so the real symbol IDs are "missing" from the flow graph.

**Fix:** Add a `.codegraphignore` file to the project root:

```bash
printf '%s\n' '*_test.go' >> .codegraphignore
# Or for Rust:
printf '%s\n' '*_test.rs' >> .codegraphignore
```

`>>` appends, so existing exclusions stay in place, and it creates the file
when it is missing.

Then re-index: `codegraph_index {}`

This excludes test files from the flow graph so the proof tool sees the real implementations.

---

## 6. Compose with pstack principles

Read the leaf skill for every principle you apply.

| pstack skill | How to compose |
|---|---|
| `principle-query-the-graph-first` | Stop at structure. Use `codegraph_explore_flow` for paths; use grep only for literals, comments, markdown, config, and lines edited since the last index. |
| `blast-radius` | Prove the one fact the change's safety rests on. `codegraph_impact` gives the caller closure; `codegraph_proof` proves the guard/order fact; `codegraph_graphcode_diff_simulate` shows the trace delta. The proof is step 3-4 evidence, not step 5 (ran it). |
| `principle-prove-it-works` | A proof or sandbox trace is a proxy for **structure**. Values and user-visible behavior still need a real run. Say which artifact you verified. |
| `create-formal-verification-skill` | `codegraph_proof` is a cheap first pass for graph-shaped invariants. When the property needs every input, arithmetic, a state machine, or a proof, generate a real formal-verification skill instead of stretching a graph claim. |
| `maintain-formal-verification-skill` | Re-run the claim and `codegraph_index` after covered code moves. A stale index makes a proof describe old code; an `unknown` after refactoring is drift or a real gap, not a pass. |
| `principle-boundary-discipline` | Use `NoUnauthorizedReach` at trust boundaries and name the guard ids that count as authorization. |
| `principle-fix-root-causes` | When a claim is `refuted`, follow the counterexample path to the first missing guard or wrong order. Do not patch the symptom path. |
| `principle-encode-lessons-in-structure` | Turn a repeated review claim into a config effect rule, a proof claim in the project's verify skill, or a test. |

## Scope

- **In scope:** reachability, guards, call order, branch/loop structure, call sequence deltas, code-index and binary symbol lookups.
- **Out of scope:** arithmetic and value correctness, guard-text evaluation, UI rendering, heap/pointer semantics, cross-thread or async behavior, binary execution semantics, and anything not represented in the indexed chain.
- A pass covers the model, the budget, and the index snapshot. State all three. Re-index after edits before trusting a claim about the new code.
