# Writing `codegraph lint` rules in Rhai

Every `codegraph lint` rule is a [Rhai](https://rhai.rs/book/) script. The
engine hands the script facts CodeGraph already extracted — symbols, kinds,
spans, call edges, flow markers — and reads back either "pass" or a violation.
There is no separate rule DSL to learn.

| Reference | URL |
|---|---|
| Rhai book (start here) | <https://rhai.rs/book/> |
| Language reference | <https://rhai.rs/book/language/> |
| Standard library | <https://rhai.rs/book/language/> |
| Rust API (`rhai` crate) | <https://docs.rs/rhai/latest/rhai/> |

The linter embeds Rhai 1.x (`rhai = { version = "1", features = ["sync"] }`).
Anything the Rhai book documents for expressions, strings, arrays and maps
works inside a rule.

## 1. Where a rule lives

| Source | Rule id | Notes |
|---|---|---|
| Built in | the id listed in the Rules table | compiled into the binary |
| `.codegraph/rules/<name>.rhai` | file stem (`name`) | overrides a builtin with the same id |
| Policy pack | the entry's `use` | `.codegraph/packs/*.policy.toml`, installed by `codegraph lint pack add` |

Scripts in rule directories are discovered relative to the repository root.
Change the directories with:

```toml
[rhai]
rule_dirs = [".codegraph/rules", "tools/lint"]
```

A script does **nothing** until the policy references it:

```toml
[[rhai.rule]]
use = "team.max_lines"                 # script id or builtin id
id = "acme.max_lines"                  # optional display id in output
params = { max = 60, skip = ["migrations/**"] }
paths = ["src/**"]                     # only symbols/files whose path matches
exclude = ["**/generated/**"]          # wins over `paths`
severity = "warning"                   # overrides the violation's severity
```

| Field | Type | Meaning |
|---|---|---|
| `use` | string | Script id: builtin name or `.rhai` file stem. Required. |
| `id` | string | Rule id printed in violations. Defaults to `use`. |
| `params` | table | Injected into the script as the `params` map. Use `params.key ?? default`. |
| `paths` | string[] | Repo-relative globs. `check` filters by the symbol's file; `check_dir` filters by directory. |
| `exclude` | string[] | Same globs, checked first. |
| `severity` | `info` \| `warning` \| `required` \| `blocking` | Overrides what the script returns. |

## 2. Script contract

### Constants and optional hooks

```rhai
// One line shown by `codegraph lint guide` when there is no describe().
const ADVICE = "Keep functions short and focused.";

// Optional; receives the policy entry's params map.
fn describe(params) {
    "Functions stay below " + (params.max ?? 60).to_string() + " lines."
}
```

`codegraph lint guide` prints, per enabled rule, `describe(params)` if defined,
else `ADVICE`, else a generic line.

### Hooks

A script may define any subset of these. The engine only calls the hooks the
script defines, and only for the fact types the hook accepts.

| Hook | Called for | Arguments |
|---|---|---|
| `check(sym)` | function, method, class, interface, enum, module, variable, constant, field | `sym` map |
| `check_calls(sym, callees, callers)` | function, method | `sym`; arrays of `{ name, file }` (direct callees / callers at depth 1) |
| `check_flow(sym, markers)` | function, method | `sym`; ordered lowercase flow markers |
| `check_dir(dir, files)` | once per directory that contains in-scope files | `dir` string (`""` at the repo root); `files` array of file maps |

`describe(params)` is not a check hook.

### Return value

| Return | Effect |
|---|---|
| `false` or `()` | pass |
| string | violation with that message and a generated hint |
| map | full violation (below) |

```rhai
#{
    message: "function `" + sym.name + "` calls `eval`",
    hint: "parse the input instead of executing it",
    severity: "blocking",     // info | warning | required | blocking
    file: sym.file,           // optional: point elsewhere
    line: sym.line,           // optional
    symbol: sym.name          // optional: blamed symbol
}
```

Missing `message` becomes a generic line; missing `hint` becomes
`adjust `<symbol>` to satisfy rule `<id>``. An invalid `severity` string is
ignored, and the policy entry or default severity applies. Severity labels in
output are `note` (info), `warning`, and `error` (required/blocking); `--fail-on`
controls the exit code.

A runtime error inside a rule — a missing key, a type mismatch, a panic — is
reported to stderr as `codegraph lint: warning: rule `<id>` failed on `<symbol>``
and treated as **pass**, so a broken rule cannot block a repository.

## 3. Facts passed to rules

### `sym` (all `check*` hooks)

Paths are repo-relative and always use `/`.

| Field | Type | Notes |
|---|---|---|
| `name` | string | |
| `kind` | string | `function`, `method`, `class`, `interface`, `enum`, `variable`, `constant`, `field` |
| `scope` | string | `global`, `object_field`, `local`, `parameter` |
| `file` | string | repo-relative |
| `line` | int | 1-based declaration line |
| `end_line` | int | inclusive |
| `signature` | string | declaration line without the body; `""` when unknown |
| `doc` | string | leading doc comment; `""` when absent |
| `language` | string | extractor language id (`rust`, `go`, …) |
| `exported` | bool | heuristic: name starts with an uppercase letter |
| `type_name` | string | receiver/owner type for methods; `""` otherwise |
| `annotations` | array of `{ name, line }` | decorators/attributes |
| `type_file` | string | **methods only**: file declaring the receiver type, `""` when unknown or ambiguous |
| `has_spec` | bool | **function/method only**, and only when `[proof] theory_files` is configured; absent otherwise |

`type_file` and `has_spec` are only present when they can be answered. Read
them as `sym.type_file ?? ""` and `sym.has_spec ?? false`.

### `callees` / `callers`

Arrays of maps with `name` (string) and `file` (repo-relative). Edges come from
the resolved call graph, so an unresolved dynamic call has no entry.

### `markers`

Ordered lowercase marker names for the function's flow chain, for example
`["loop", "if_true", "call_enter", "call_exit", "loop_back"]`. Common values:
`loop`, `loop_back`, `if_true`, `if_false`, `branch_end`, `return`, `break`,
`continue`, `switch_case`, `switch_end`, `try_start`, `try_end`, `catch_start`,
`finally_start`, `finally_end`, `throw`, `go`, `defer`, `recursive_call`.

### `check_dir(dir, files)`

`files` covers the whole directory, regardless of `--diff`, so package rules do
not report a directory as untested because its test file was outside the diff.

| Field | Type |
|---|---|
| `path` | string, repo-relative |
| `language` | string |
| `symbols` | array of `sym` maps for that file, sorted by line |

`check_dir` is evaluated once per directory that has at least one file in scope.
Return one violation (not an array). Use `file`/`line`/`symbol` to point at the
offending symbol; the violation can still be attributed to the directory by
leaving them empty.

## 4. Functions available to scripts

Two host functions are registered; everything else is Rhai's standard library.

| Function | Signature | Behaviour |
|---|---|---|
| `glob` | `glob(pattern, text) -> bool` | Repo-relative glob match using globset syntax (`*`, `**`, `?`, `[abc]`). Used for `sym.file` and param globs. |
| `regex_match` | `regex_match(pattern, text) -> bool` | Cached regex search; an invalid pattern returns `false`. |

Frequently used Rhai built-ins:

| Need | Rhai |
|---|---|
| Default for a missing param | `params.max ?? 60` |
| String contains / prefix / suffix | `s.contains(x)`, `s.starts_with(x)`, `s.ends_with(x)` |
| Case | `s.to_lower()`, `s.to_upper()` |
| Length | `s.len()`, `arr.len()` |
| Add to array | `arr.push(x)` |
| Split / join | `s.split("-")`, `arr` with string concatenation |
| Map literal | `#{ message: "…", hint: "…" }` |
| Conditional | `if cond { … } else { … }`, `cond ? a : b` |
| Concatenation | `"a" + sym.name` |
| Interpolation | `` `rule ${sym.name}` `` |

There is no filesystem, network, clock or process access. A rule sees only the
facts above, `params`, and the two functions.

## 5. Examples

### Per-symbol check with params

```rhai
const ADVICE = "Functions normally stay below 60 lines.";

fn describe(params) {
    "Functions stay below " + (params.max ?? 60).to_string() + " lines."
}

fn check(sym) {
    if sym.kind != "function" && sym.kind != "method" { return false; }
    let max = params.max ?? 60;
    let loc = sym.end_line - sym.line + 1;
    if loc <= max { return false; }
    return #{
        message: "function `" + sym.name + "` is " + loc.to_string() + " lines (max " + max.to_string() + ")",
        hint: "split `" + sym.name + "` into smaller functions"
    };
}
```

### Call-graph check

```rhai
const ADVICE = "Do not call dynamic-code-execution helpers.";

fn check_calls(sym, callees, callers) {
    let denied = params.deny ?? ["eval", "exec", "system"];
    for callee in callees {
        for name in denied {
            if glob(name, callee.name) {
                return #{
                    message: "`" + sym.name + "` calls `" + callee.name + "`",
                    hint: "replace the call or validate the input explicitly",
                    severity: "blocking"
                };
            }
        }
    }
    false
}
```

### Flow check

```rhai
const ADVICE = "Library code must not spawn goroutines; return and let the caller decide.";

fn check_flow(sym, markers) {
    if !(sym.file.starts_with("src/lib/")) { return false; }
    if markers.contains("go") {
        return "library function `" + sym.name + "` spawns a goroutine";
    }
    false
}
```

### Directory check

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
    return #{
        message: "entrypoint `" + dir + "` defines " + mains.len().to_string() + " `main` functions",
        hint: "give each program its own directory",
        file: mains[1].file,
        line: mains[1].line,
        symbol: "main"
    };
}
```

### Method receiver declared in a test file

```rhai
fn check(sym) {
    if sym.kind != "method" { return false; }
    if (sym.type_file ?? "").ends_with("_test.go") { return false; }
    if sym.name.starts_with("Test") {
        return "production method `" + sym.name + "` looks like a test helper";
    }
    false
}
```

## 6. Running and debugging

```bash
codegraph lint policy                  # what the loader actually resolved
codegraph lint guide                   # ADVICE/describe for enabled rules
codegraph lint check                   # whole repository
codegraph lint check src/services      # subtree
git diff | codegraph lint check --diff -   # changed symbols only
codegraph lint check --format json     # machine-readable violations
```

- An `[[rhai.rule]]` entry whose `use` matches no script is skipped with a
  warning; fix the id or add the `.rhai` file.
- A script that fails to compile **aborts the run** with
  `failed to compile rule script(s)` and the script path. A silently inactive
  rule is treated as a security hole, not a warning.
- A runtime failure prints `codegraph lint: warning: rule … failed on …` and
  the rule passes for that symbol.
- `check_dir` rules are easy to test: `crates/codegraph-lint/tests/fixtures/`
  has four local rules (entrypoints, shared packages, package tests, test
  contents) and their policies.
- Unit and integration tests: `cargo test -p codegraph-lint`.

## 7. Rhai language links

| Topic | Rhai book |
|---|---|
| Variables and constants | <https://rhai.rs/book/language/variables.html> |
| Strings and characters | <https://rhai.rs/book/language/strings-chars.html> |
| Arrays | <https://rhai.rs/book/language/arrays.html> |
| Object maps (`#{ … }`) | <https://rhai.rs/book/language/object-maps.html> |
| Functions | <https://rhai.rs/book/language/functions.html> |
| Statements and expressions | <https://rhai.rs/book/language/statements.html> |
| Operators (including `??`) | <https://rhai.rs/book/language/operators.html> |
| Logic and conditionals | <https://rhai.rs/book/language/logic.html> |
| Full book index | <https://rhai.rs/book/> |

## 8. Limits and safety

Rules are trusted code: they run in-process inside `codegraph lint`, with no
sandbox. Only enable scripts that live in the repository, exactly as you would
review a CI script. The engine raises Rhai's expression nesting limit for rule
bodies (long concatenations and nested `if` are fine) and keeps Rhai's default
operation and call-depth limits.
