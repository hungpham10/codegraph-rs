---
name: codegraph-development-workflow
description: CodeGraph-first development workflow — use before grep/read when locating symbols, tracing call chains, estimating change impact, or proving a structural claim in a workspace indexed by CodeGraph MCP.
---

# CodeGraph-First Development Workflow

CodeGraph answers **structural** questions (where is this symbol, who calls it, what breaks if I change it) faster and cheaper than grep. Use it as the FIRST step for structural questions; fall back to grep/read only for the cases listed below.

## Standard loop

```
1. codegraph_init      {path: "<abs workspace root>"}   # bind session (does NOT index)
2. codegraph_context   {query: "..."}                    # symbol + callers + callees in one call
3. codegraph_search_symbol / codegraph_symbol           # locate + signature
4. codegraph_callers / codegraph_callees / codegraph_impact   # upstream / downstream / blast radius
5. codegraph_explore_flow {target_id, max_paths: 20}     # every caller→target path, with completeness

6. **Formulate** the claim the change should satisfy:
   - "Every path to X passes through Y"          → GuardedReachability
   - "No path reaches Z without A"               → NoUnauthorizedReach
   - "X is/is not reachable from here"           → Reachable / Unreachable
   - "Every path to X calls A then B"            → CallOrder

7. **Capture the baseline trace** (when call order or branch choice matters):
   `codegraph_graphcode_sandbox { node, args, mocks, branch_policy }`
   Record `mocks`, `conds`, and `sequence` before you edit.

8. **Prove** the claim:
   `codegraph_proof { "claim": { ... }, "budget": { ... } }`
   - `proved` → the structural fact holds for every explored path; edit
   - `refuted` → your mental model is wrong; `counterexample.path` is the bypass
   - `unknown` → a missing contract or budget gap; never read it as a pass

9. ... edit code ...

10. codegraph_index {}                                   # re-index only when you need fresh data

11. **Re-prove** the same claim, then compare behavior:
    `codegraph_graphcode_diff_simulate { diff, entry }`  # or origin_simulate for uncommitted work
    A changed call/branch shows up in `delta.sequence_added/removed`; arithmetic does not.

12. codegraph_flow / codegraph_search_flow              # verify control flow after the edit
```

> **Note**: `codegraph_proof` and both simulate tools never mutate the index. Re-index after your edits if you need fresh results. A pass covers the index snapshot, the claim's budget, and the modeled structure — not values or arithmetic. Sandbox replay for refuted spec obligations is enabled by `[proof] replay_mode` in config or overridden per call via the `replay_mode` argument (see the proof-and-sandbox skill).

### Which tool answers which verification question

| Question | Tool |
|---|---|
| Is there a path at all, and where does it go? | `codegraph_explore_flow` |
| Does every path pass through the guard? | `codegraph_proof` (`GuardedReachability`, `NoUnauthorizedReach`) |
| Does every path call things in the required order? | `codegraph_proof` (`CallOrder`) |
| Which calls and branches run for this input shape? | `codegraph_graphcode_sandbox` |
| Did a diff change the modeled trace? | `codegraph_graphcode_diff_simulate` |
| Did my uncommitted edits change it? | `codegraph_graphcode_origin_simulate` |
| Are the real values correct? | Run the real code and its tests — not these tools |

### Tool cheatsheet

| Question | Tool |
|---|---|
| Find symbols by name (contains/prefix/suffix/semantic) | `codegraph_search_symbol` |
| Exact symbol by id or name | `codegraph_symbol` |
| Who calls this / what does it call | `codegraph_callers` / `codegraph_callees` |
| What breaks if I change X | `codegraph_impact` |
| Control flow of one function (branches, loops, effects) | `codegraph_flow` |
| Full execution trace to a target: all caller→target paths with call/return/throw/branch info | `codegraph_explore_flow {target_id}` |
| Which functions match a flow pattern (LOOP, THROW, CALL_ENTER…) | `codegraph_search_flow` |
| Bundled context (callers + callees + optional source) | `codegraph_context` |
| Where a library call is used | `codegraph_references` |
| List functions/params/locals of a function | `codegraph_graphcode_function_scope` |
| Class members, all types, files, stats | `codegraph_graphcode_class` / `codegraph_graphcode_list_types` / `codegraph_graphcode_files` / `codegraph_status` |
| Find by annotation (@Override, @GetMapping…) | `codegraph_graphcode_search_by_annotation` |

There is no generic `codegraph_search` or `codegraph_flows` tool — symbol search is `codegraph_search_symbol` and flow-pattern search is `codegraph_search_flow`.

### Example calls

```json
codegraph_init        {"path": "/abs/path/to/workspace"}
codegraph_context     {"query": "parse config", "limit": 5}
codegraph_impact      {"node": 1234, "max_depth": 3}
codegraph_search_flow {"pattern": "THROW,CATCH"}
```

## Effects & markers (how call sites get classified)

Flow output annotates each call site with an **effect** (semantic class such as `sql_query`, `http_call`, `panic`, …) and the call chain carries **markers** (control-flow landmarks: `try_start`, `throw`, `loop`, `return`, …). Both come from pattern-match rules matched first-to-last:

- Built-in default rules are bundled with the classifier; projects can add overrides in `.codegraph/config.toml` under a single `[[effect_rules]]` table — each rule sets `effect` and/or `marker` (at least one), with a `matcher` of `exact` | `prefix` | `contains` (prefer exact/prefix; `contains` can over-match, e.g. `longjmp` also hits `siglongjmp`).
- The legacy `[[flow_rules]]` key is gone: old keys are ignored with a warning.
- Runtime changes go through the MCP tool `codegraph_config_effects` (`op`: `list` | `add` | `remove`). New rules apply to the current thread immediately, but call records are **re-classified only on the next `codegraph_index`** — re-index to see effects change in flow output.
- Markers/ids are a stable serialization contract — never renumber existing ones (`crates/codegraph-core/src/semgraph.rs`). Do not insert markers between `CALL_ENTER` and `CALL_EXIT` (`CALL_ENTER` reads the next chain position as the callee).

## When to fall back to grep/read

| Situation | Use |
|---|---|
| Text literals (strings, comments, config keys) | grep |
| `docs/`, `README.md`, `config.toml`, `.md` files | read |
| Files not indexed by the language parsers | read |
| You just edited code and haven't re-indexed | read to confirm |
| You need the full implementation of a large file | read after `codegraph_symbol` narrows the location |

## Critical rules

1. **The index is a snapshot.** Results are stale until you run `codegraph_index`. After your own edits, always re-index (or read the file) before trusting a query about the edited code.
2. **`codegraph_init` does NOT index by default** — it just binds the session. Call `codegraph_index {}` when you need a fresh index.
3. **Large indexes:** search tools take `timeout_ms` (default 20000). On timeout the error returns a `resume` id — retry the SAME call with the SAME arguments plus `resume`, instead of re-scanning from scratch.
4. **Unbound session:** if tools report the session has no root, call `codegraph_init` with an absolute path. Never substitute a filesystem scan.
5. Symbol ids are per-index. After re-indexing, do not reuse ids from a previous snapshot — re-resolve by name via `codegraph_search_symbol` or `codegraph_symbol`.

## Compose with pstack principles

When the harness loads the pstack skills, run this workflow inside them. Read the leaf skill for each principle you apply.

| pstack skill | Composition |
|---|---|
| `principle-query-the-graph-first` | This workflow is the concrete tool order. Start with `codegraph_context`; use `codegraph_explore_flow` for paths, not grep. |
| `blast-radius` | `codegraph_impact` gives the caller closure; `codegraph_proof` proves the one safety fact; `diff_simulate` shows the trace delta. State which evidence step you reached. |
| `principle-prove-it-works` | Proof and sandbox are **structural proxies**. Values and user-visible behavior still need a real run. |
| `principle-sequence-verifiable-units` | End each unit with a re-index, a re-prove, and a sandbox/diff trace check before starting the next. |
| `create-formal-verification-skill` / `maintain-formal-verification-skill` | Promote a repeated graph claim into a project-local verify skill. Keep its sync commit in step with `codegraph_index`. |
| `principle-make-operations-idempotent` | Re-running `codegraph_index`, `codegraph_proof`, and the simulate tools must be safe and converge to the same answer for the same snapshot. |

For claim syntax, verdict semantics, mock contract, and scope limits, see the `codegraph-proof-and-sandbox` skill.

## Encode repo conventions as lint rules

When a workspace has conventions an agent must follow (layout, naming, test
structure), encode them in that workspace — not in codegraph. Builtin rules are
language-agnostic; a repo's own rules live in `.codegraph/`:

```
.codegraph/policy.toml        # enables + scopes rules ([[rhai.rule]])
.codegraph/rules/<id>.rhai    # the rules themselves
.codegraph/packs/*.toml       # optional fragments merged into the policy
```

Write a rule as a rhai script whose id is its file stem, then reference it:

```rhai
// .codegraph/rules/architecture.entrypoint.main.rhai
const ADVICE = "Each entrypoint directory defines exactly one `main` function.";

fn describe(params) { "Each entrypoint directory defines exactly one `main`." }

fn check_dir(dir, files) {            // once per directory
    let mains = [];
    for f in files {                  // every file in the dir, with its symbols
        for s in f.symbols {
            if s.kind == "function" && s.name == "main" { mains.push(s); }
        }
    }
    if mains.len() == 1 { return false; }
    if mains.len() == 0 {
        return #{ message: "entrypoint `" + dir + "` defines no `main`",
                  hint: "add `package main` with `func main()`" };
    }
    #{ message: "entrypoint `" + dir + "` defines " + mains.len() + " `main` functions",
       hint: "give each program its own directory",
       file: mains[1].file, line: mains[1].line }
}
```

```toml
# .codegraph/policy.toml
[[rhai.rule]]
use = "architecture.entrypoint.main"
paths = ["cmd/*", "cmd/**"]
```

Hook selection:

| Need | Hook | Scope matches |
|---|---|---|
| One symbol (function, method, class, field) | `check(sym)` | the symbol's file |
| Callers/callees of a function | `check_calls(sym, callees, callers)` | the function's file |
| Control-flow markers | `check_flow(sym, markers)` | the function's file |
| A whole package/directory (layout, required files) | `check_dir(dir, files)` | the directory path |

`check_dir` receives every file in the directory — including files outside a
`--diff` scope — so "package has a test file" does not false-positive when the
test file is unchanged. Each file map is
`{ path, language, symbols: [{ name, kind, line, end_line, exported, ... }] }`.

For methods, `sym.type_name` is the receiver type and `sym.type_file` is the
file that declares it (both empty when unknown). Use `type_file` to tell a mock
from production code: a method whose receiver type is declared in a test file
implements a test helper, whatever the type is called.

```rhai
fn check(sym) {
    if sym.kind != "method" { return false; }
    // Mock/fake declared in a test file: not production surface.
    if (sym.type_file ?? "").ends_with("_test.go") { return false; }
    #{ message: "test file declares method `" + sym.name + "`" }
}
```

Naming heuristics (`fake*`, `mock*`) miss helpers called `prepareConn`; the
declaring file is the reliable signal.

Return `false` to pass, a string for a default violation, or a map with
`message`, `hint`, `severity`, and optional `file`/`line`/`symbol` overrides.
`params` on the policy entry becomes the script's `params` map, so one script
serves several configurations.

Example conventions worth encoding (each is a few lines of rhai):

- `cmd/<name>/` defines exactly one `main`; shared packages define none.
- Every package with source files ships a test file (`suffix` / `test_suffix`).
- Test files declare only `Test*/Benchmark*/Example*/Fuzz*` functions (plus
  `init` and, by choice, unexported helpers).
- Naming or layering rules specific to the repo (`paths` globs per layer).

Workflow: write the rule → `codegraph lint check --diff -` → fix violations →
`codegraph lint guide` prints the enabled rules for future agents. Keep the
policy in version control; `codegraph init`'s `.codegraph/.gitignore` already
tracks `config.toml`, `policy.toml`, `rules/`, and `packs/` while ignoring the
index. A complete worked example lives in
`crates/codegraph-lint/tests/fixtures/goshop`.

## Hygiene

- `codegraph_deinit` releases the session; `.codegraph/` stays on disk. Its `.gitignore` ignores index data (`db.sqlite`, caches) and tracks `config.toml`, `policy.toml`, `rules/`, `packs/` — commit the latter so the whole team (and its agents) share one policy.
- `codegraph_query_usage_report` shows token savings per tool; use it to tune how often you reach for graph queries vs grep.
