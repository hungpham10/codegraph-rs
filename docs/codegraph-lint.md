# `codegraph lint` — team convention linter

`codegraph lint` is a team-specific engineering convention and code-quality
policy engine. It runs like a linter (`codegraph lint check`) and answers one question:

> Does this code look and behave like code that this team would normally write
> and maintain?

It is designed for both developers and LLM coding agents: the agent reads the
conventions pack **before** writing code (`codegraph lint guide`) and fixes every
reported violation **after** (`codegraph lint check`). Each violation carries a
`fix_hint`, so the LLM repairs code instead of guessing.

The linter does not re-implement code analysis — it consumes the facts produced
by CodeGraph (symbols, kinds, line spans, call graph, call sites). Each run
parses the repository fresh into an in-memory CodeGraph, so there is no index
to maintain and no staleness: just run it.

```text
Code → CodeGraph (in-memory) → Facts → codegraph lint → Violations + fix hints
```

## Install / build

```bash
cargo build -p codegraph        # the `codegraph lint` subcommand ships in this binary
cargo install --path crates/codegraph
```

## Quick start

```bash
codegraph lint init                  # write .codegraph/policy.toml (commented starter)
codegraph lint guide                 # print the conventions pack for the LLM / team
codegraph lint check                 # lint the whole repository
codegraph lint check src/services    # lint a subtree
git diff | codegraph lint check --diff -   # lint only changed symbols
codegraph lint policy                # print the effective resolved policy
```

Suggested `AGENTS.md` / `CLAUDE.md` snippet (also printed by `codegraph lint init`):

```markdown
## CodeGraph lint conventions
Run `codegraph lint guide` before writing or modifying code, and `codegraph lint check`
(or `codegraph lint check --diff -`) after, then fix every violation by severity.
```

## Policy file

`.codegraph/policy.toml` (TOML; loaded by walking up from the current
directory). Every section is optional — an empty policy simply checks nothing.

```toml
version = 1

[style.function]
max_lines = 60          # function body length (end_line - line + 1)
max_parameters = 4      # real parameters parsed from the signature (self excluded)
max_nesting = 4         # best-effort depth from control-flow markers

[[style.naming.rule]]
kind = "class"          # SymbolKind: function/method/class/...
pattern = "*Service"    # glob matched against the symbol name
paths = ["src/services/**"]   # optional scoping

[[style.naming.rule]]
kind = "method"
pattern = "*Async"            # async methods must end in Async
signature_contains = "async"  # condition: only applies to async declarations

[[architecture.layer]]
name = "controller"
paths = ["src/controllers/**", "**/*Controller.java"]

[[architecture.layer]]
name = "repository"
paths = ["src/repositories/**", "**/*Repository.java"]

[[architecture.boundary]]
deny = ["controller -> repository"]      # enforced
allow = ["controller -> service"]        # informational in MVP

[testing]
require_tests_for_changed_logic = true
test_paths = ["tests/**", "**/*_test.go", "**/*_test.rs", "**/test_*.py", "**/*Test.java"]
logic_selectors = [{ layers = ["service"] }, { min_lines = 20 }]

[testing.coverage]   # call-graph coverage estimate + threshold
line = 80
test_paths = ["tests/**", "**/*_test.rs", "**/*_test.go", "**/test_*.py"]
layers = [{ name = "service", paths = ["src/services/**"] }]
selectors = [{ layers = ["service"] }, { min_lines = 20 }]

[severity]                    # per-rule severity overrides
"style.function.max_lines" = "warning"

[[override]]                  # scoped relaxation (e.g. legacy code)
paths = ["legacy/**"]
[override.style.function]
max_lines = 120
```

## Rules

| Rule id | Category | Checks | Default severity |
|---|---|---|---|
| `style.function.max_lines` | Style | Function length in lines | `warning` |
| `style.function.max_parameters` | Style | Parameter count from the signature (`self` excluded) | `warning` |
| `style.function.max_nesting` | Style | Nesting depth heuristic from flow markers | `warning` |
| `style.naming` | Style | Name matches the configured glob per kind | `warning` |
| `style.no_underscore_prefix` | Style | Variables and parameters whose name starts with `_` (Rust `_unused`, `let _guard`) | `warning` |
| `architecture.boundary` | Architecture | Resolved call graph edges across denied layer boundaries | `blocking` |
| `testing.missing_test` | Testing | Business logic with no reference from test paths | `required` |
| `proof.missing_spec` | Proof | Function or method with no `fn` contract in `[codegraph.flow.settings] theory_files` | `warning` |
| `proof.vacuous_spec` | Proof | Empty, `true`-only, tautological, or contradictory contract | `warning` |

Builtin rules are language-agnostic. Layout conventions that are specific to a
project or stack (Go `cmd/` entrypoints, package test files, …) are written as
project-local rules under `.codegraph/rules/`; see "Directory rules" below and
the `codegraph-development-workflow` skill.

`proof.missing_spec` only runs when `theory_files` lists at least one file
(`[codegraph.flow.settings] theory_files` in the V2 config layout); without it
the engine publishes no `has_spec` value and the rule stays silent rather than
reporting every function. Symbols in test files are skipped
(`skip_tests = false` disables that), and `kinds` narrows it below the default
`["function", "method"]`.

`proof.vacuous_spec` rejects contracts that prove nothing: empty contracts,literal-`true`-only contracts, syntactic tautologies, contradictory
preconditions, and loop functions without an invariant. `skip_no_params = true`
exempts zero-arg/self-only functions (the engine has no `result`/state model to
express a meaningful clause for them). A contract may also declare
`coverage_only;` explicitly; that marker counts for `proof.missing_spec`, is
skipped by `proof.vacuous_spec`, and is reported as `coverage-only` by
`codegraph lint check --spec` / `codegraph lint contracts`. See
[`spec-language-design.md`](spec-language-design.md).

`style.no_underscore_prefix` is opt-in: add
`[[rhai.rule]] use = "style.no_underscore_prefix"` to the policy. It rejects
variables and parameters whose name starts with `_` (Rust `_unused`,
`let _guard = ...`) and accepts an `allow = ["<glob>"]` list for intentional
exceptions. The bare `_` wildcard is ignored. On an existing codebase, enable it
for changed code with `codegraph lint check --diff -` first.

Severity model (least → most serious): `info`, `warning`, `required`,
`blocking`. Layers are mapped from file-path globs; boundary edges are
evaluated against the resolved call graph (caller file layer → callee file
layer). "Logic" for the testing rule is anything matching a `logic_selectors`
entry (a layer, or a minimum function size).

### Writing rules (Rhai API)

A rule is a Rhai script. The engine injects the facts CodeGraph already knows and
reads back "pass" or a violation; five hooks are available:

| Hook | Facts |
|---|---|
| `check(sym)` | symbol map: name, kind, scope, file, line/end_line, signature, doc, language, exported, type_name, annotations, plus `type_file` (methods) and `has_spec` (when theory files are configured) |
| `check_calls(sym, callees, callers)` | symbol plus direct call edges, each `{ name, file }` |
| `check_flow(sym, markers)` | symbol plus the ordered lowercase flow markers (`loop`, `if_true`, …) |
| `check_ident(sym)` | variable and parameter symbols only; used by `style.no_underscore_prefix` |
| `check_dir(dir, files)` | directory and its files, each with `path`, `language`, `symbols` |

A hook returns `false`/`()` to pass, a string for a default violation, or a map
`{ message, hint, severity, file, line, symbol }`. Two host functions are
registered: `glob(pattern, text)` and `regex_match(pattern, text)`; everything
else is the Rhai standard library.

```rhai
const ADVICE = "Functions stay below 60 lines.";

fn describe(params) {
    "Functions stay below " + (params.max ?? 60).to_string() + " lines."
}

fn check(sym) {
    if sym.kind != "function" && sym.kind != "method" { return false; }
    let max = params.max ?? 60;
    if sym.end_line - sym.line + 1 <= max { return false; }
    #{ message: "`" + sym.name + "` is too long",
       hint: "split it into smaller functions" }
}
```

The complete authoring reference — every field and type, severity labels, the
policy entry fields (`use`, `id`, `params`, `paths`, `exclude`, `severity`),
worked examples for each hook, debugging, and links to the Rhai book — is
[`rhai-rules.md`](rhai-rules.md).

### Directory rules (`check_dir`)

Most rules are per symbol (`check(sym)`), but layout and package rules need to
see a whole directory. A rule script may instead define:

```rhai
fn check_dir(dir, files) { ... }   // once per directory
```

- `dir` — repo-relative directory (`""` for files at the repo root).
- `files` — every file in that directory (not just the files in `--diff`
  scope), each a map:
  `{ path, language, symbols: [{ name, kind, line, end_line, exported, ... }] }`.
  `exported` is true when the name starts with an uppercase letter. For methods,
  `type_name` is the receiver type and `type_file` is the repo-relative file
  declaring it (both empty when unknown), so a rule can distinguish a mock
  declared in a test file from a method added to a production type.

Return `false`/`()` to pass, a string for a default violation, or a map
`{ message, hint, severity, file, line, symbol }`. `file`/`line`/`symbol`
override where the violation points, so a rule can blame the exact function
while still being evaluated per directory. `paths`/`exclude` on the policy
entry match the directory path (`paths = ["cmd/**"]`).

Because the file list always covers the whole directory, `--diff` runs do not
report a package as untested just because its `_test.go` was outside the diff.

### Example: project-local layout rules

Builtin rules stay language-agnostic, so repo conventions live with the repo:
drop scripts in `.codegraph/rules/` and reference them from the policy.

```rhai
// .codegraph/rules/architecture.entrypoint.main.rhai
const ADVICE = "Each entrypoint directory defines exactly one `main` function.";

fn check_dir(dir, files) {
    let mains = [];
    for f in files {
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

`tests/fixtures/goshop` in `crates/codegraph-lint` is a complete example: four
local rules covering entrypoints, shared packages, package test files, and
test-file contents.

## Scope resolution

Policies resolve per file, following file → directory → repository order:
`[[override]]` blocks whose `paths` globs match a file are shallow-merged over
the base policy (scalars replace; rules/layers are appended). Use this to
relax rules in legacy areas without weakening them repo-wide.

## CLI reference

```
codegraph lint check    [paths...] [--diff <file|->] [--format human|json] [--fail-on info|warning|required|blocking]
                        [--lint|--spec] [--allow-unknown]
codegraph lint coverage [paths...] [--diff <file|->] [--format human|json] [--fail-on ...]
codegraph lint guide    [path]
codegraph lint init     [--pack <name>]
codegraph lint policy
codegraph lint pack     list|add <name>|pull <name>|update
```

`--registry <path|git-url>` (on `codegraph lint`) points at a pack registry.

Policy and pack dirs live under `.codegraph/` (`policy.toml`, `rules/`,
`packs/`). Coverage thresholds can instead live in `.codegraph/config.toml`
(`[lint.coverage]`), so one file configures both the index and the
linter.

- `--format json` emits the full report (`violations[]` with
  `rule/severity/file/line/symbol/message/fix_hint`, plus a `summary`), for
  machine and LLM consumption.
- `--fail-on` sets the severity threshold that makes the process exit `1`
  (default: `required`, i.e. missing tests and boundary violations fail;
  warnings alone do not).
- `--diff` accepts a unified diff (file path or `-` for stdin) and evaluates
  only symbols overlapping the diff hunks — cheap change-aware validation.
- `--lint` / `--spec` narrow `check` to one half. With neither, it runs the
  linter and then the proof contracts from `[proof] theory_files`; the spec half
  is skipped when no theory files are configured, so existing invocations are
  unchanged. `--allow-unknown` keeps a contract that the engine cannot decide
  from failing the build. See [`spec-language-design.md`](spec-language-design.md).
- `--format json` with both halves emits `{ "lint": <report>, "spec": [...] }`;
  with one half it emits that half's usual shape.

Human output is rustc-style:

```
error[architecture.boundary]: `place_order` (controller) calls `save_order` (repository): edge `controller -> repository` is denied
  --> src/controllers/order_controller.rs:6
  hint: route `place_order` through an allowed layer instead of calling `repository` directly
```

## Agent workflow

```text
codegraph lint guide            (read conventions)
  → LLM writes code
  → codegraph lint check --diff -
  → fix violations (sorted blocking → info, each with a fix_hint)
  → re-check until clean
```

### Stop hook (`codegraph hook` Stop event)

`codegraph hook` handles the `Stop`/`SubagentStop` event. When
`[hooks] lint_on_stop = true` is set in `.codegraph/config.toml`, the hook
runs `codegraph lint check --lint --fail-on required --format json` on every
file the agent edited this turn (tracked via `.codegraph/sessions/*.files`)
and prints `{"decision":"block","reason":…}` when any required+ violation is
found. Grok Build and Claude Code both honor the `decision: "block"` output
and keep the turn open for the agent to fix.

The hook is fail-open: a missing/broken policy, a bad rule, or an index error
prints a warning to stderr and allows the turn. Install via
`codegraph init` (writes `PreToolUse`, `PostToolUse`, and `Stop` into
`.claude/settings.local.json`) or opt out of the lint gate by leaving
`lint_on_stop` unset (default `false`).

Proof contracts
---------------

`codegraph lint check` covers two halves:

- `--lint`: convention rules, including `proof.missing_spec` and
  `proof.vacuous_spec`, over a `fn <target> { … }` contract listed under
  `theory_files`.
- `--spec`: proof obligations for each contract, resolved to a function/method
  by target identity.

Both halves run by default; `--lint` / `--spec` narrow to one half. The proof
solver defaults to `z3` (the `codegraph` crate enables `solver-z3` by default).
`unknown` verdicts are reported but do not fail by default, because call
contracts and solver coverage may be incomplete; pass `--strict-spec` to fail
on them, or `--allow-unknown` for an explicit opt-out (refutations always fail).

### Contract targets

A contract names its function with a target path:

```
fn codegraph_sboxes::abi::i64 { requires x >= 0; }
fn codegraph_sboxes::runtime::SandboxModule::run { requires args != 0; }
fn "crates/foo/src/bar.rs"::Type::method { … }
```

The resolver tries module-only first (`path[..-1]` matches `Symbol.module_path`
or the file-derived module path), then module + owner type (`path[-2]` matches
`Symbol.type_name`). A bare `fn name` remains supported for compatibility and
matches every symbol with that name; `--spec` reports those as ambiguous.

C++/Java overloads select by signature:

```
fn ns::Widget::draw as "(int)(void)" { … }
fn ns::Widget::draw as "(conststring&)(void)" { … }
```

`sig_key` is the extractor's `(param_types)(return_type)` string with
whitespace removed. Languages without `sig_key` cannot disambiguate overloads.

### Vacuity checks

`codegraph lint contracts` checks contract text without resolving symbols:

- syntactic: empty, all-`true`, tautology, contradictory preconditions;
- semantic (with `--features solver-z3`): `requires` conjunction satisfiable,
  each clause's negation satisfiable (otherwise it is a tautology).

It prints `✓` / `✗` / `?` per contract and exits non-zero on vacuous contracts.
`--require-solver` turns "solver unavailable" into a failure, so CI with Z3
checks semantics rather than only syntax. Calls (`.len()`, theory functions)
are unsupported by the Z3 backend and report as `?`; the vacuity rules treat
`?` as unchecked, not as proof.

### Enabling the gate

The Stop hook is installed by `codegraph init`, but the lint gate is opt-in:

```
codegraph init --lint-stop     # requires .codegraph/policy.toml
```

This writes `[hooks] lint_on_stop = true`. Leave it unset for tool enrichment
only. `[hooks] protect_lint_config = true` (default) also blocks a Stop when
the agent edits `.codegraph/policy.toml` or `config.toml`, so the gate cannot
be silently weakened.

Start with `proof.missing_spec` at `warning`, add `proof.vacuous_spec` after
the scoped functions have real clauses, then raise both to `required`.

## Relationship with CodeGraph

CodeGraph understands the software (AST, symbols, call graph, flows);
Test-coverage estimate & threshold: see [docs/codegraph-lint-coverage.md](codegraph-lint-coverage.md).

The linter evaluates those facts against the team's engineering conventions.
It builds a fresh in-memory CodeGraph per run — the persistent
`.codegraph` index is not required.

## Not implemented yet (fast-follow)

- Convention discovery (statistics → candidate policies with confidence)
- Policy history / evolution
- Runtime/engineering policies (timeouts, retries via effect classification)
