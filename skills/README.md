# CodeGraph agent skills

Agent-facing skills that teach a coding agent when and how to use CodeGraph's MCP tools. Each directory is a self-contained skill with a `SKILL.md` (frontmatter `name` + `description`).

| Skill | Load it when |
|---|---|
| [`codegraph-development-workflow`](codegraph-development-workflow/SKILL.md) | Before grep/read: locate symbols, trace calls, estimate impact, prove a claim, verify an edit. |
| [`codegraph-lint-rules`](codegraph-lint-rules/SKILL.md) | Adding or fixing a `codegraph lint` rule: choose a hook, wire params/paths, verify violations. |
| [`codegraph-proof-and-sandbox`](codegraph-proof-and-sandbox/SKILL.md) | A claim depends on reachability, guards, call order, branch choice, or a before/after trace. |
| [`codegraph-proof-verdicts`](codegraph-proof-verdicts/SKILL.md) | Interpreting a `codegraph_proof` result: evidence, completeness reasons, assumptions, unused models, vacuous proofs. |
| [`codegraph-document-graph`](codegraph-document-graph/SKILL.md) | The answer lives in YAML/JSON/TOML/HCL/nginx/Markdown: config, manifests, Terraform, exported Figma JSON. |
| [`codegraph-code-review`](codegraph-code-review/SKILL.md) | Reviewing a diff, MR/PR, or uncommitted change. |
| [`codegraph-security-review`](codegraph-security-review/SKILL.md) | Hunting unguarded paths, panic/error paths, or simulating a security-sensitive flow. |
| [`codegraph-reverse-binary`](codegraph-reverse-binary/SKILL.md) | Reversing a compiled binary: entrypoints, imports, exports, JNI symbols, address lookup. |
| [`codegraph-figma-to-frontend`](codegraph-figma-to-frontend/SKILL.md) | Turning a Figma file into frontend code with the document graph plus the code index. |

## Canonical tool names

Use the live MCP surface. Older docs and prompts still use retired or shortened names; map them before calling.

| Canonical | Retired / alias seen in older text |
|---|---|
| `codegraph_explore_flow` | `codegraph_trace_full_flow` (removed) |
| `codegraph_graphcode_sandbox` | `codegraph_sandbox` |
| `codegraph_graphcode_diff` | `codegraph_diff` |
| `codegraph_graphcode_diff_simulate` | `codegraph_diff_simulate` |
| `codegraph_graphcode_origin_simulate` | `codegraph_origin_simulate` |

The rest of the surface is unchanged: `codegraph_init`, `codegraph_index`, `codegraph_status`, `codegraph_context`, `codegraph_symbol`, `codegraph_search_symbol`, `codegraph_callers`, `codegraph_callees`, `codegraph_impact`, `codegraph_flow`, `codegraph_search_flow`, `codegraph_references`, the `codegraph_graphdoc_*` family, and the `codegraph_graphbin_*` family.

## Proof and sandbox scope

Both tools are read-only and answer **structural** questions.

| Question | Tool | Not covered |
|---|---|---|
| Does every path reach the target through a guard? | `codegraph_proof` | Guard semantics, arithmetic |
| Is the target reachable / unreachable? | `codegraph_proof` | Dynamic dispatch beyond the index |
| Does every path call things in order? | `codegraph_proof` | Whether the calls succeed |
| Which calls run for this input shape? | `codegraph_graphcode_sandbox` | Values, arithmetic, guard text, I/O |
| Did a diff change the trace? | `codegraph_graphcode_diff_simulate` | Pure arithmetic changes |
| Are the values correct? | Run the real code/tests | — |

Verdicts: `proved` means the claim holds for every explored path; `refuted` is a blocking finding with a `counterexample.path`; `unknown` is a review finding and **never** a pass. `environment_models` are untrusted assumptions, and `Spec` claims stay `unknown` until the solver phase.

Graph claims (`Reachable`, `GuardedReachability`, `NoUnauthorizedReach`, `CallOrder`) need no solver. Configure the optional spec solver in `.codegraph/config.toml`:

```toml
[proof]
solver = "z3"              # "none" (default) | "z3"; reads config on every call
solver_timeout_ms = 30000  # must be > 0
solver_rlimit = 10000000   # must be > 0
```

`z3` needs a binary built with `solver-z3` (release archives include it; local: `cargo build --release --features solver-z3`). Without the feature, `solver = "z3"` still resolves but every obligation reports `solver_unavailable`. A compiled backend is never selected implicitly. An MCP-supplied spec is forced to `llmInferredModel` and reported separately, so do not present it as a pass.

Sandbox defaults live in `[sandbox]` (`mock_dirs`, `loop_cap`, `branch_policy`) and every run can override `args`, `mocks`, `branch_policy`, and `loop_cap`. A mock is a Rhai function `fn <callee>(args) { <i64> }`; inline `mocks` replace file mocks, and a missing callee fails at link time with `link failed — no mock configured for callee(s): …`. See [`codegraph-proof-and-sandbox`](codegraph-proof-and-sandbox/SKILL.md) for the mock contract, worked proof, Z3 setup, and how to read `return`, `mocks`, `conds`, `missing_mocks`, and `sequence`.

## Document graph

The document graph is a separate dataset for structured config and design files. Configure ingest in `.codegraph/config.toml`, then query without reading files:

```toml
[docgraph]
enabled = true
paths = ["infra/*.tf", "config/**/*.yaml"]   # globs from project root; "path:format" overrides detection
aliases = [["instances", "replicas"]]
```

Use `codegraph_graphdoc_ingest` (file or directory; formats `hcl`, `yaml`, `json`, `toml`, `nginx`, `markdown`), then `codegraph_graphdoc_search` by dotted key path, `codegraph_graphdoc_search_value` by value, `codegraph_graphdoc_search_struct` by shape, and `codegraph_graphdoc_hydrate` to read a node subtree. `codegraph_graphdoc_list`/`codegraph_graphdoc_remove` manage ingested docs, and `codegraph_graphdoc_patterns` mines recurring structures. Node ids are per ingest and the code index never sees documents. See [`codegraph-document-graph`](codegraph-document-graph/SKILL.md).

## Composing with pstack principles

The skills are written to sit inside the pstack (`harness/pstack`) principle loop. Read the leaf skill for any principle you apply.

| pstack skill | CodeGraph role |
|---|---|
| `principle-query-the-graph-first` | The whole point of `codegraph-development-workflow`: graph before grep for structure. |
| `blast-radius` | `codegraph_impact` + `codegraph_proof` + `diff_simulate` supply the caller closure and the one proved safety fact. |
| `principle-prove-it-works` | Proof/sandbox are structural proxies; values and user-visible behavior still need the real artifact. |
| `create-formal-verification-skill` | Use proof as a cheap first pass; generate a real verifier when the property needs every input, arithmetic, concurrency, or a state machine. |
| `maintain-formal-verification-skill` | Re-index + re-prove after covered code moves; a stale index makes a pass describe old code. |
| `principle-boundary-discipline` | `NoUnauthorizedReach` at trust boundaries with explicit authorized guard ids. |
| `principle-fix-root-causes` | Follow a refuted `counterexample.path` to the first missing guard or wrong order. |
| `principle-encode-lessons-in-structure` | Promote a repeated claim into an effect rule, project verify skill, or test. |

## Ground rules

- The index is a snapshot. Re-index after code changes before trusting a query about the new graph, and never reuse symbol ids across snapshots.
- `codegraph_init` binds only; it does not index unless `index: true`.
- Use grep for string literals, comments, markdown, config, and lines edited since the last index.
- Large searches take `timeout_ms`; on timeout, retry the same call with the `resume` id.
- Do not commit `.codegraph/`.
