---
name: codegraph-lint-rules
description: Author codegraph lint rules in Rhai — pick a hook, use the symbol/call/flow/directory facts, wire params and paths in policy.toml, and verify violations. Use when adding a team convention, fixing a false positive, or reviewing a project-local rule under .codegraph/rules/.
---

# Write `codegraph lint` rules

`codegraph lint` is a team-convention linter, and every rule is a Rhai script.
The engine injects facts CodeGraph already extracted and reads back pass or a
violation. Encode workspace conventions here instead of repeating them in prompts.

Full references: [`docs/rhai-rules.md`](../../docs/rhai-rules.md) (API and
examples), [`docs/codegraph-lint.md`](../../docs/codegraph-lint.md) (policy and
rules), [Rhai book](https://rhai.rs/book/).

## When to write a rule

| Signal | Rule |
|---|---|
| The team keeps restating a convention in review | encode it once |
| A convention is language- or stack-specific (Go `cmd/`, package tests) | project-local rule |
| The same mistake appeared twice in generated code | `check` or `check_dir` rule |
| A builtin rule is close but the threshold differs | enable the builtin with different `params` |

Check what already exists before writing anything:

```bash
codegraph lint policy          # effective policy, including packs
codegraph lint guide           # one line per enabled rule
```

Builtins: `style.function.max_lines`, `style.function.max_parameters`,
`style.function.max_nesting`, `style.function.max_complexity`, `style.naming`,
`architecture.boundary`, `testing.missing_test`, `proof.missing_spec`,
`security.deny_call`, `security.deny_symbol`, `modules.no_public`.

## Workflow

1. **Pick the hook.** Use the narrowest facts that answer the question.

   | Need | Hook | Runs for |
   |---|---|---|
   | One symbol: naming, size, visibility, signature | `check(sym)` | function, method, class, interface, enum, module, variable, constant, field |
   | Who a function calls / who calls it | `check_calls(sym, callees, callers)` | function, method |
   | Control-flow shape (`loop`, `throw`, `go`, …) | `check_flow(sym, markers)` | function, method |
   | Package layout, required files, one-entrypoint rule | `check_dir(dir, files)` | once per in-scope directory |

2. **Write the script** in `.codegraph/rules/<id>.rhai`. Start from the hook
   skeleton below, give it `ADVICE`, and take every threshold from `params`.
3. **Enable it** in `.codegraph/policy.toml` with `use`, `params`, `paths`,
   `exclude`, and `severity`.
4. **Verify** on a small path: `codegraph lint check src/services`. Confirm the
   expected violation appears and that clean code stays clean.
5. **Check the false-positive edge**: test files, generated code, test helpers,
   mocks. Narrow with `exclude` or a `type_file` guard instead of naming
   heuristics.

## Script contract

```rhai
const ADVICE = "One line shown by `codegraph lint guide`.";

// Optional; receives the policy entry's params map.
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

Return one of:

| Return | Effect |
|---|---|
| `false` / `()` | pass |
| string | violation with that message, generated hint |
| map | full violation (below) |

```rhai
#{
    message: "…",              // required-looking; generic if empty
    hint: "…",                 // how to fix it, shown to the agent
    severity: "warning",       // info | warning | required | blocking
    file: sym.file,            // optional location override
    line: sym.line,            // optional
    symbol: sym.name           // optional blamed symbol
}
```

An invalid `severity` string is ignored and the policy/default applies. Output
labels are `note`/`warning`/`error`; `--fail-on` controls the exit code.

## Facts

### `sym` (all hooks except `check_dir`)

Paths are repo-relative with `/`.

| Field | Notes |
|---|---|
| `name`, `kind`, `scope` | `scope` is `global`, `object_field`, `local`, `parameter` |
| `file`, `line`, `end_line` | 1-based; `end_line` inclusive |
| `signature`, `doc`, `language` | `""` when absent |
| `exported` | heuristic: name starts uppercase |
| `type_name` | receiver/owner type for methods |
| `annotations` | array of `{ name, line }` |
| `type_file` | **methods only**: file declaring the receiver type; `""` if unknown |
| `has_spec` | **functions/methods only**, and only when `[proof] theory_files` is configured |

Read conditional fields defensively: `(sym.type_file ?? "")`,
`(sym.has_spec ?? false)`.

### Calls, flow, directory

- `callees`, `callers`: arrays of `{ name, file }`; callers at depth 1, resolved
  edges only.
- `markers`: ordered lowercase names, e.g.
  `["loop", "if_true", "call_enter", "call_exit", "loop_back"]`. Also `throw`,
  `go`, `defer`, `recursive_call`, `switch_case`, `try_start`, `catch_start`,
  `finally_end`, `break`, `continue`, `return`.
- `check_dir(dir, files)`: `dir` is `""` at the repo root; `files` covers the
  **whole** directory even under `--diff`, each `{ path, language, symbols }`.
  Return one violation, using `file`/`line`/`symbol` to point at the offender.

## Policy wiring

```toml
[[rhai.rule]]
use = "team.max_lines"                 # script id or builtin id
id = "acme.max_lines"                  # optional display id
params = { max = 60, skip = ["migrations/**"] }
paths = ["src/**"]                     # symbol file (check) or directory (check_dir)
exclude = ["**/generated/**"]          # wins over paths
severity = "warning"
```

- `params` becomes the script's `params` map; one script can serve several
  entries with different thresholds.
- `paths`/`exclude` are repo-relative globs.
- Rule dirs default to `.codegraph/rules`; change with `[rhai] rule_dirs`.
- A local script with the same id as a builtin **overrides** it.

## Functions

| Function | Use |
|---|---|
| `glob(pattern, text)` | repo-relative glob (`*`, `**`, `?`, `[abc]`) |
| `regex_match(pattern, text)` | cached regex; invalid pattern → `false` |

Everything else is Rhai: `s.contains(x)`, `s.starts_with(x)`, `s.to_lower()`,
`arr.push(x)`, `params.x ?? default`, map literals `#{ … }`, conditionals.
There is no file, network or process access.

## Worked examples

### Call-graph rule

```rhai
const ADVICE = "Do not call dynamic-code-execution helpers.";

fn check_calls(sym, callees, callers) {
    let denied = params.deny ?? ["eval", "exec", "system"];
    for callee in callees {
        for name in denied {
            if glob(name, callee.name) {
                return #{ message: "`" + sym.name + "` calls `" + callee.name + "`",
                          hint: "replace the call; validate input explicitly",
                          severity: "blocking" };
            }
        }
    }
    false
}
```

### Directory rule

```rhai
const ADVICE = "Each entrypoint directory defines exactly one `main` function.";

fn check_dir(dir, files) {
    if !glob("cmd/*", dir) && !glob("cmd/**", dir) { return false; }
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
    #{ message: "entrypoint `" + dir + "` defines " + mains.len().to_string() + " `main` functions",
       hint: "give each program its own directory",
       file: mains[1].file, line: mains[1].line }
}
```

### Test-helper guard

```rhai
fn check(sym) {
    if sym.kind != "method" { return false; }
    // A receiver declared in a test file is a mock/fake, not production surface.
    if (sym.type_file ?? "").ends_with("_test.go") { return false; }
    if sym.name.starts_with("Test") {
        return "production method `" + sym.name + "` looks like a test helper";
    }
    false
}
```

Naming heuristics (`fake*`, `mock*`) miss helpers named `prepareConn`; the
declaring file is the reliable signal.

## Pitfalls

- **Compile errors abort the run.** A broken script fails `codegraph lint` with
  `failed to compile rule script(s)` and the path; it is not skipped.
- **Unknown `use` is skipped with a warning.** A typo silently disables the
  rule, so check `codegraph lint policy` after editing.
- **Runtime errors pass.** A missing key or type error prints
  `warning: rule … failed on …` and the symbol passes. Read stderr on the first
  run; use `params.x ?? default` for optional params.
- **`check_dir` is per directory, not per file.** Return one violation.
- **Only function/method get `check_calls`, `check_flow`, `type_file`,
  `has_spec`.** Guard with `sym.kind` when a rule targets several kinds.
- **Rules are trusted code**, in-process, with no sandbox. Review them like CI
  scripts.
- **Keep the policy in version control.** `codegraph init`'s `.gitignore` tracks
  `config.toml`, `policy.toml`, `rules/`, `packs/`.

## Verify

```bash
codegraph lint check src/services      # scoped run
git diff | codegraph lint check --diff -   # changed symbols only
codegraph lint check --format json     # machine-readable
codegraph lint guide                   # what agents will read
```

A complete worked example with four local rules lives in
`crates/codegraph-lint/tests/fixtures/goshop`;
`cargo test -p codegraph-lint` covers the engine.
