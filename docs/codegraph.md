# Codegraph — code intelligence over an indexed semantic graph

A SQLite semantic graph of every symbol (function/method/class/…) and its call
chain. Reads are sub-millisecond. Consult it BEFORE editing code.

## Session
One session per process. Bind before querying:
- `codegraph_init {"path":"…"}` — bind root, create `.codegraph/` (idempotent),
  non-blocking, does NOT index (`index` defaults `false`). Then
  `codegraph_index {}` builds/refreshes the index. Re-run with a new `path` to
  re-point. Optional defaults: `"detail":"minimal|medium|verbose"`,
  `"format":"minimal|medium"`.
- `codegraph_deinit {}` — release session (index stays on disk). An unbound
  session refuses all query tools.
A startup `--path` is already bound.

## Tool-enrichment hooks
If the project installed hooks (`codegraph init`), real `grep`/`rg`/`find`/`sed`
output may be followed by a `-- codegraph enrichment --` block. The lines above
the block are the command's real output; the block adds the enclosing function,
callers, callees, and flow. Treat it as CodeGraph context, not grep output.
Re-index after edits: a stale index (`.codegraph/index.stamp`) disables the
block.

## Answer directly
For "how does X work" / trace / where-is-X, answer directly with 2-3 calls:
`codegraph_context` first, then drill down (`codegraph_symbol`,
`codegraph_callers`/`codegraph_callees`). Don't delegate the lookup to a
file-reading subtask — codegraph IS the index.

## Tool selection
| Intent | Tool |
|---|---|
| symbol by id/name | `codegraph_symbol` |
| find symbols by name (match modes + semantic/hybrid; code + binary via `source`) | `codegraph_search_symbol` |
| what (transitively) calls this? | `codegraph_callers` |
| what does this call directly? | `codegraph_callees` |
| change-impact radius | `codegraph_impact` |
| call chain (markers + callees + sites) | `codegraph_flow` |
| forward exploration, all paths (branches + exceptions) | `codegraph_explore_flow {entry_id}` (max_paths defaults to 1; set higher for branch arms) |
| backward trace: how does execution reach X? | `codegraph_explore_flow {target_id}` |
| diagram (Mermaid) of flow/callers/callees/impact | `codegraph_mermaid` (needs `--mermaid`) |
| functions whose chain matches a pattern | `codegraph_search_flow` |
| composed context for a symbol/topic | `codegraph_context` |
| who calls library call `foo`? | `codegraph_references` |
| methods/fields of class X | `codegraph_graphcode_class` |
| check a graph-property claim (reachability, guards, call order) | `codegraph_proof` |
| list all classes/interfaces/enums | `codegraph_graphcode_list_types` (`kind`: class\|interface\|enum) |
| params/locals of function X | `codegraph_graphcode_function_scope` |
| symbols annotated `@X` | `codegraph_graphcode_search_by_annotation` |
| project dependencies | `codegraph_graphcode_dependencies` |
| files under a path | `codegraph_graphcode_files` |
| symbol map of one file (instead of reading it whole) | `codegraph_file_symbols` |
| stats across code + doc + binary | `codegraph_status` |
| behavior sandbox (Rhai mocks) | `codegraph_graphcode_sandbox` |
| MR impact (draft) | `codegraph_graphcode_diff` |
| MR before/after trace compare | `codegraph_graphcode_diff_simulate` |
| ref vs working-tree trace compare | `codegraph_graphcode_origin_simulate` |

## Proof — `codegraph_proof`

Check a structural claim about the indexed flow graph. The tool takes a single claim envelope `{kind, data}` and returns `proved`, `refuted`, or `unknown` with evidence, counterexample path, and a completeness report. The spec result (functional verification) is reported separately and stays `unknown` until the solver phase.

**Supported claims (PascalCase kinds):**

| Kind | Data fields | Meaning |
|---|---|---|
| `GuardedReachability` | `entry_id`, `target_id`, `guard_ids: u64[]` | Every path from entry to target passes through at least one guard. |
| `NoUnauthorizedReach` | `entry_id`, `sensitive_ids: u64[]`, `authorized_guard_ids: u64[]` | No path reaches any sensitive call without passing an authorized guard. |
| `Reachable` | `entry_id`, `target_id` | Target is reachable from entry. |
| `Unreachable` | `entry_id`, `target_id` | Target is not reachable from entry. |
| `CallOrder` | `entry_id`, `target_id`, `required_order: u64[]` | Every path to target calls the required symbols in order. |
| `Spec` | `entry_id` | Functional spec verification; requires `spec` in input. |

**Input shape:**

```json
{
  "claim": { "kind": "GuardedReachability", "data": { "entry_id": 100, "target_id": 200, "guard_ids": [150] } },
  "budget": { "max_states": 10000, "max_steps": 5000, "max_depth": 5, "max_loop_iter": 1 },
  "file": "src/auth.rs",
  "environment_models": [{ "callee": "external_lib", "may_throw": false }],
  "spec": { ... }
}
```

**Functional spec (`spec`).** Verification conditions are built from declared
layers. A straight-line function needs `params`, `pre`, `post`, `asserts`, and
`calls` only. A function with control flow also needs, keyed by chain position:

| Field | One entry per | Meaning |
|---|---|---|
| `branch_conditions: [{at, expr}]` | `IF_TRUE` and `SWITCH_CASE` marker | Boolean guard at that position |
| `loop_conditions: [{at, expr}]` | `LOOP` marker with a matching `LOOP_BACK` | Boolean loop guard |
| `loops: [{at, invariant, decreases?, modified?, updates?}]` | `LOOP` marker | Invariant, optional termination measure and body effects |

A missing entry does not fail the call; it leaves obligations `unknown` with
`no_predicate` (branch/loop guard) or `unsupported_loop` (missing invariant),
and the spec response lists each required position in `coverage` with
`{kind, at, label, satisfied}`. `label` is the source trigger text recorded by
the extractor (e.g. `x > 0`), so the list doubles as the declaration checklist.

### Theories in a spec

Theories name formulas so a spec can state the mathematics of the code instead
of restating it inline. Definitions are data: they load from `.theory` files at
call time, and every call is macro-expanded before validation, so the solver
only sees the core expression fragment.

**Where definitions come from** (later sources override earlier ones by name):

| Source | Scope |
|---|---|
| built-in `math`, `physics` sets | embedded `.theory` files, selected by `spec.theories` / `[proof] theories` |
| `[proof] theory_defs` | structured `{name, params, body}` entries in `.codegraph/config.toml` |
| `[proof] theory_files` | `.theory` files, relative to the project root |
| `spec.defs` | definitions carried in the tool call |

```text
# theories/geometry.theory
def dist2(x1, y1, x2, y2) = (x1 - x2)^2 + (y1 - y2)^2
def slope_of_square(x) = derivative(x^2, x)
```

```toml
# .codegraph/config.toml
[proof]
solver = "z3"
theory_files = ["theories/geometry.theory"]
```

**Referencing a definition.** Use a call expression wherever an expression is
accepted — `pre`, `post`, `asserts[].expr`, `branch_conditions[].expr`,
`loop_conditions[].expr`, `loops[].invariant`, and call summaries:

```json
{
  "kind": "call",
  "args": { "name": "slope_of_square", "args": [{ "kind": "var", "args": "x" }] }
}
```

A complete spec claim:

```json
{
  "claim": { "kind": "Spec", "data": { "entry_id": 100 } },
  "spec": {
    "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
    "pre": [{ "kind": "ge", "args": [
      { "kind": "var", "args": "x" },
      { "kind": "int", "args": 0 }] }],
    "asserts": [{ "at": 4, "expr": { "kind": "eq", "args": [
      { "kind": "call", "args": { "name": "slope_of_square", "args": [{ "kind": "var", "args": "x" }] } },
      { "kind": "mul", "args": [{ "kind": "int", "args": 2 }, { "kind": "var", "args": "x" }] }] } }]
  }
}
```

With `[proof] solver = "z3"`, `slope_of_square(x)` expands to `2*x`, so the
assertion `2*x = 2*x` is decided by the solver. Without a solver the
obligation stays `unknown` with `solver_unavailable`; the expansion still happens, and the response still
carries the VCs and `coverage`.

**Derivative and integral.** `derivative(f, x)` walks the expanded expression
with the sum, product, and power rules: `derivative(x^2 + 3*x, x)` gives
`2*x + 3`. Define the pieces and the rules compose:

```text
def f(x) = x^2
def g(x) = 3 * x
def h(x) = derivative(f(x) * g(x), x)   # (2*x)*(3*x) + (x^2)*3
```

No derivative declaration for `f` or `g` is needed, because both have bodies.
The result is syntactic, not algebraically normalized; Z3 closes the gap when
it solves the obligation. `integral(f, x)` returns an antiderivative only when
every coefficient divides the new exponent evenly (`integral(2*x, x)` gives
`x^2`).

**Limits.** The language covers Boolean and integer arithmetic. Division and
modulo are rejected inside `derivative` because they are not polynomial
operations; fractional integral coefficients are rejected rather than rounded.
Quantifiers and arrays are unsupported, so sequence predicates such as `sorted`
stay `unknown` (`unsupported_quantifier`). An opaque function with no body
cannot be differentiated; deriving it would require a declared derivative,
which this release does not support. Unknown definition names, wrong arity, and
failed calculus rewrites become unsupported obligations with a description —
they never turn an obligation into a pass.

**Verdict interpretation:**

| Status | Meaning | Action |
|---|---|---|
| `proved` | Claim holds for all explored paths; cite `evidence`. | Accept. |
| `refuted` | A bypass exists; `counterexample.path` shows the exact file:line sequence. | **Blocking finding**. |
| `unknown` | Graph/budget cannot decide; `completeness.reasons` lists why (e.g., `StateCap`, `MissingContract`, `UnresolvedCall`). | **Review finding** — not a pass. Resolve or accept risk. |

**Never** treat `unknown` as `proved`. If the author intended a guarantee, the gap must be resolved before merge.

**Replay and report.** Refuted spec obligations carry a `replay` object: converted
arguments, a status (`structural_only`, `not_attempted`, `mismatch`, or
`validated`), the structural path walked in the IR, the branch arms crossed on
that path (`branch_decisions`), and — when sandbox replay ran — an `evidence`
label. `structural_only` validates the recorded path facts only — it does not
mean the code was executed or that arithmetic was checked. Spec-bearing
responses also include a human-readable `report` string. When a path is
underdetermined the status is `not_attempted` with a reason, never an implicit
pass.

**Sandbox replay (Phase 7b).** With `[proof] replay_mode = "policy" | "guided" |
"auto"` (default `"off"` = structural only), a refuted obligation that has a
model is executed in the JIT sandbox (entry function compiled alone; callees
dispatch to Rhai mocks) and the observed trace is compared against the
structural path: branch polarities, mock call order, and the model's `$ret`
assignment (compared only when no mock ran — mock results are not the real
callees). A `validated` status carries `evidence: "unsteered"` under `policy`
(uniform branch policy, configured mocks only — independent of the recorded
assumptions) or `evidence: "guided"` under `guided` (each recorded arm forced —
this establishes only that the lowered CFG realizes the path, **not** runtime
reachability). `auto` tries `policy` first and falls back to `guided` only on
mixed branch polarities, never on missing mocks. Paths crossing loops, switch,
or try/catch are never `validated`, and **fixed-width arithmetic is not
verified in any mode** (the Z3 model is unbounded-int; the sandbox ABI is i64).
The mode can be overridden per call with the `replay_mode` argument of
`codegraph_proof` (the config value applies when absent). Cite
`policy`/`unsteered` when a verdict will be used as runtime evidence;
treat `guided` as a lowering check. Each replay costs one JIT compile
(measured ≈40 ms on a mid-size entry), so keep the mode `off` for bulk calls.

**If `replay_mode` is set but nothing validates**, check in order: (1) the binary
was built with `solver-z3` and `[proof] solver = "z3"` — with `solver = "none"`
every obligation is `unknown` and replay never runs; (2) the outcome is
`Refuted` with a model (only refuted spec outcomes carry replay); (3) the
structural walk reached the VC target (`structural_only` before replay — a
partial walk is not attempted); (4) the path crosses no `LOOP`/`SWITCH`/`TRY`
marker; (5) under `policy`/`auto`, every callee has a mock in `[sandbox]
mock_dirs` (default `sandbox/mocks/`) — the `NotAttempted` reason lists the
missing names; (6) mixed branch polarities need `guided` or `auto`. The
report's `Replay:` line counts outcomes by status, and each replayed outcome
records whether its return was compared to `$ret` (`return_compared`).

## Document & binary graphs
Document tools are `codegraph_graphdoc_*` (ingest file/dir, search, search_value,
search_struct, hydrate, list, patterns, remove). `codegraph_graphdoc_ingest`
accepts a file or directory; `format` only applies to single files. Binary tools
are `codegraph_graphbin_*` (list with optional addr filter, stats); binary name
search is merged into `codegraph_search_symbol` (`source:"binary"|"all"`).

## Disambiguation
Duplicate names → `ambiguous:true` with a `matches` list. Retry with the
numeric `id` alone. `codegraph_symbol`, `codegraph_graphcode_class`,
`codegraph_graphcode_function_scope`, `codegraph_graphcode_list_types`, and `codegraph_search_symbol`
accept `id`/`name`.

## Large indexes: timeout + resume
Broad searches accept `timeout_ms` (default `20000`; `0` = no limit). When the
budget runs out the tool ERRORS (no partial results) with `"resume":"<id>"` and a
progress count. Retry the SAME call + the SAME args + `"resume":"<id>"` to
continue — nothing re-scans. Resume ids are in-process and invalidated by
re-index or restart; passing one with changed args is rejected.

## Output detail
`detail` (per call, overrides session default): `minimal` = {id,name,kind,file,
line}; `medium` (default) = +signature; `verbose` = full Symbol.
Every tool inherits session `detail` and `format`; per-call values override them.
Detail controls code symbols, including nested symbols and ambiguous matches;
non-symbol records retain their tool-specific information. Use `detail:verbose`
for full symbol metadata. File paths are relative to the workspace root.

## Response format (`minimal` = default)
Every successful response passes through the same formatter, including admin,
telemetry, documents, binaries, sandbox and diff tools. Errors and short textual
not-found messages remain readable text.
- `minimal` — compact JSON without indentation. Symbol arrays follow the
  requested detail. Repeated object records become `{ "columns": [...],
  "rows": [[...], ...] }` when this reduces serialized size. Columns are sorted;
  every row preserves column positions, with `null` for absent/default cells.
  Small lists can remain arrays of objects. Numeric chains and source text stay intact.
- `medium` — indented JSON with keyed objects, without record tables.
- Both omit default-valued metadata (`null`, `false`, `""`, `[]`, `{}`, and `0`
  for `scope_id`/`type_ref`/`end_line`). Counts (`total`,`limit`,`offset`,…)
  retain zero. **Absent metadata = default.** Document `value` and annotation
  `args` payloads preserve literal values, including false, null and empty strings.
- `codegraph_context` returns JSON `{query,hits}` in both formats; each hit has
  a symbol, callers, callees and optional source (default-valued fields may be absent).
- `codegraph_graphdoc_ingest` uses `output_format` for response formatting;
  its existing `format` still selects `hcl|yaml|json|toml` input parsing.

Symbol arrays (`minimal`) have a fixed layout for each detail:
- `minimal`: `[id,name,kind,file,line]` (5 fields).
- `medium`: `[id,name,kind,file,line,signature]` (6 fields).
- `verbose`: `[id,name,kind,scope,scope_id,type_ref,type_name,file,line,end_line,signature,doc,annotations,language]` (14 fields; legacy full layout).
Never remove default-valued array cells or reorder them. This replaces the old
always-14-field layout for minimal/medium detail; consumers must use the requested detail.

Binary row array (`minimal`), 9 fixed fields in order:
`0` id, `1` name, `2` kind, `3` addr, `4` end_addr, `5` path(rel root), `6` flag,
`7` lib, `8` signature. Returned by `codegraph_search_symbol` (`binary` section,
`source: all|binary`), `codegraph_graphbin_list` and `codegraph_graphbin_addr`.

## Behavior sandbox — `codegraph_graphcode_sandbox`
Compiles an entry function + in-flow callees to machine code; runs against Rhai
mocks; returns the observed trace. Args: `node`/`name` (entry), `args` (`i64[]`),
`mocks` (callee → Rhai body or full `fn`), `branch_policy` (if_true|if_false),
`loop_cap`. Inline mocks win over `[sandbox].mock_dirs`. Before compiling, every
dispatched callee must have a mock or the call fails
`link failed: no mock configured for callee(s): …`. Response: `return`, ordered
`mocks`, condition decisions `conds`, and `missing_mocks` (mock those next).

## Diff draft — `codegraph_graphcode_diff`
Reads a unified diff (MR / `.patch` / `git diff`) against the current index and
returns a DRAFT of graph changes (does NOT mutate the index). Arg: `diff`.
Reports touched symbols, flows with call sites on changed lines, and who
(transitively) calls them. Line numbers come from the new (b-) side (working tree
= "after the MR"). `impact:"removed"` = whole file deleted; `"modified"` = ≥1
line in the symbol's span changed.

## Diff / Origin simulation
`codegraph_graphcode_diff_simulate` (needs `diff`): runs the entry flow twice — current
index (post-MR) and a temp index from `base_ref` (default `HEAD`, via
`git archive`) — and compares traces. `codegraph_graphcode_origin_simulate` is the
standalone before/after of a flow at `ref` (default `HEAD`) vs the working tree.
Args: `entry` (function name), `base_ref`/`ref`, `args`, `mocks`,
`branch_policy`, `loop_cap`. The sandbox follows flow STRUCTURE: mock-call order,
branch presence, loop iterations. `branch_policy` resolves guards (guard text is
NOT evaluated), loops cap at `loop_cap`, and numeric arithmetic is NOT modeled.
The reliable signal is `delta.sequence_added/removed` — a call/branch/callee
change shows up; a pure arithmetic change does not. An unconfigured callee →
`link_error: no mock configured for callee(s): …`.
