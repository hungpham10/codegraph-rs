# Tool-enrichment hooks

CodeGraph can enrich the output of the search commands an agent already uses.
The real command **still runs**; CodeGraph only adds call-graph context to its
result. Nothing is substituted or fabricated, and any failure leaves the
original output untouched.

```
grep/rg output ──► codegraph hook (PostToolUse)
                     ├─ parse path:line:content
                     ├─ symbol_at(path, line) → enclosing function
                     ├─ callers / callees / flow
                     └─ append "-- codegraph enrichment --" block
```

## Install

```bash
codegraph init
```

`init` indexes the project, writes `.codegraph/index.stamp`, and installs native
hook configs for every detected agent (project or home config directory):

| Agent | File | Events | Hook output |
|---|---|---|---|
| Claude Code | `.claude/settings.local.json` | PascalCase | `updatedInput`, `updatedToolOutput` / `additionalContext` |
| Grok Build TUI | `.grok/hooks/codegraph.json` | PascalCase | same as Claude (Read uses `additionalContext`) |
| Grok Agents Window / Cursor | `.cursor/hooks.json` | camelCase | `permission`/`updated_input`, `additional_context`, `followup_message` |
| Codex CLI | `.codex/hooks.json` | PascalCase | `permissionDecision: "allow"`, `additionalContext` |
| Antigravity | `.agents/hooks.json` (named `codegraph` entry) | PascalCase | `overwrite.CommandLine`, `overwriteResult`, `decision: "continue"` |

`codegraph install --target <agent>` writes the same hook config alongside the
MCP registration; `--global` targets the user's home (`~/.claude/settings.json`,
`~/.grok/hooks/codegraph.json`, `~/.cursor/hooks.json`, `~/.codex/hooks.json`,
`~/.gemini/config/hooks.json`). `codegraph uninstall` removes only CodeGraph's
entries.

Because Grok also reads Claude's settings and `.cursor/hooks.json`, one event can
arrive from several sources. Shared configs (Claude, Grok, Cursor) invoke
`codegraph hook --agent auto`, which picks the response dialect from the
payload's event casing: PascalCase → Claude/Grok envelope, camelCase →
Cursor/Agents Window envelope. `codegraph hook` also deduplicates by
`session_id + tool_call_id + event` (Stop: session) under
`.codegraph/hooks/inflight/`, so a second delivery exits silently.

No wrapper file or `.codegraph/hooks/codegraph-route.sh` is generated. Pass
`--no-hooks` to skip hook installation. Agent folders must be trusted
(`/hooks-trust` or `--trust` for Grok; `/hooks` for Codex) before the harness
runs project hooks.

## What gets enriched

| Command | Behavior |
|---|---|
| `grep` / `egrep` / `fgrep` | Missing `-n`, `-H`, `--color=never` are added, then matches are enriched |
| `rg` | Missing `--line-number`, `--with-filename`, `--no-heading`, `--color=never` are added, then matches are enriched |
| native `Grep` tool | Forces content mode + line numbers when the schema accepts them; result is enriched |
| `find` | Path list is preserved; a capped per-file symbol summary is appended (no `-exec`/`-delete`) |
| `sed` | Read-only line ranges (`sed -n '40,44p' file`) are enriched; `-i`/write scripts pass through |
| `git grep`, arbitrary scripts | Pass through untouched |

Only commands that can emit `file:line:content` are normalized. `-l`, `-c`,
`-q`, `-h`, `-o`, context flags (`-A/-B/-C`), pipes, redirects, substitutions,
and non-search commands are left alone.

## Output

The original output is preserved verbatim, followed by:

```
-- codegraph enrichment --
src/order.rs:42-78  process_order  [function]
  callers (1): src/api.rs:80  handle_request
  callees (2): src/db.rs:12  save; src/log.rs:5  info
  flow: process_order → CALL_ENTER → save → CALL_EXIT
```

The header is the definition range, so a hit deep inside a long function still
names where the symbol starts; `match:83` follows it when the matched line is
not the first line of the symbol.

Multiple grep matches inside one function produce one block. Limits are
configurable; truncation is noted, never silent.

## Configuration

Tool modules live in `.codegraph/config.toml` under
`[modules.<id>] kind = "tool"`. Settings merge over the shipped defaults
key-by-key.

```toml
[modules.grep.settings]
include_symbol = true          # show the function name header
include_callers = true
callers_depth = 1              # 1 = direct callers
include_callees = true
include_flow = true
flow = "chain"                 # chain | explore | off
format = "block"               # block | json | off
max_matches = 200
max_symbols = 20
max_callers = 10
max_callees = 10
max_flow_steps = 20
bypass_function = true         # run `command grep`, past shell functions
```

`bypass_function` rewrites `grep` to `command grep`. A shell function or alias
named `grep` shadows the binary — a wrapper that adds ugrep flags turns BRE
alternation (`a\|b`) into a pattern that matches nothing, so the agent sees an
empty result and re-runs the search by hand. `command` runs the program itself.
Set it to `false` only where the wrapper is the intended behavior.

Set `include_symbol = false` to keep the location header (`path:line-range`)
without the function name. `enabled = false` on a module disables it;
`[hooks] enabled = false` disables the hook entirely. The `programs` setting for
`grep` / `rg` sets which shell programs route to the module (defaults:
`grep`, `egrep`, `fgrep` and `rg`).

### Per-module `action`: append or replace

Each module's `action` decides what happens to the model-facing output:

| `action` | Behavior |
|---|---|
| `enrich` (default) | Append the call-graph block after the real output. |
| `hijack` | Replace the output with a compact CodeGraph summary. The real command still runs; the scrollback and transcript keep its output. |
| `off` | Nothing. |

`hijack` is enabled per module, e.g.:

```toml
[modules.rg.settings]
action = "hijack"
```

It only replaces when **all** of these hold: the module is grep / rg /
native-grep, the output is at least `[hooks] hijack_min_bytes`, every matched
line resolves to a symbol (no unresolved or ambiguous hit), the replacement fits
`hijack_max_bytes`, and it is less than half the original. Otherwise the hook
falls back to `enrich`, so no match disappears silently.

```toml
[hooks]
hijack_action = "module"    # module (default) | off | hijack
hijack_min_bytes = 4000
hijack_max_bytes = 2000
hijack_max_symbols = 12     # symbols listed in the replacement
hijack_excerpt_lines = 10
max_block_bytes = 0         # 0 = unlimited; caps an enrich block, not the output
```

Hits the graph cannot place (an import, a comment, a line outside any symbol)
are **kept verbatim** under `Unmapped matches` in the replacement, so a summary
never drops a match the command found. If more than 50 such lines exist the
replacement is refused (`shadow_no_coverage`) because inlining them would cost
as much as the original.

`hijack_action` overrides the per-module switch: `"off"` disables hijack
everywhere, `"hijack"` forces it for the grep family, `"module"` defers.

With the default (`enrich`), the hook still measures every candidate and writes
a shadow event (`policy.arm` = `shadow_would_hijack`, `shadow_no_symbol`,
`shadow_no_saving`, `shadow_block_too_big`) with `shadow_orig_bytes` /
`shadow_emitted_bytes`. Use that to pick thresholds before turning hijack on.

`read_file` / `Read` blocks are pointer-only by default (`pointer_only = true`):
one line per symbol with caller/callee **counts** instead of names. A read block
rides on content the agent asked for, so names rarely match the requested window
and cost input tokens without answering the read.

`read_file` / `Read` reads are enriched too: a whole-file read has no line
anchors, so the block lists the symbols defined in the file with their callers
and callees. Flow stays off by default to keep a read cheap.

```toml
[modules.read.settings]
tools = ["read_file", "Read"]
include_flow = false           # expensive on a whole-file read
max_symbols = 12
max_callers = 5
max_callees = 5
pointer_only = true            # counts only; false restores caller/callee names
```

A windowed read (`offset` / `limit`) only summarizes the symbols that intersect
the window. Repeating the head of a file the agent chose to skip is what sends
it back to read that head anyway.

`find` and `sed` have their own flags:

```toml
[modules.find.settings]
include_file_symbols = true
max_file_symbols = 5
max_files = 50

[modules.sed.settings]
enrich_ranges = true
```

## Adaptive mode

`[hooks] mode = "adaptive"` (the default) lets the router choose per result
instead of always emitting. It skips the block (L0) for a short shell `grep`/`rg` — three matches
or fewer inside a single symbol, with no ambiguity, mock/fixture hit, failing
test, or unresolved path. Those results answer themselves: the enclosing line
is already in the output, so the block goes unused. A `sed` line range keeps its
block, since the summary lists the file's symbols rather than repeating the
printed lines.

```toml
[hooks]
mode = "adaptive"        # off | minimal | full | adaptive | shadow
budget_bytes = 600       # cap one block; 0 = unlimited
```

`shadow` computes the decision and records it, then emits as `full`, so a policy
can be measured before it changes what the agent sees.

`full` appends the whole block (call-graph context per symbol); `adaptive` caps
it at the compact L1 pointer or at `budget_bytes` for L2 evidence. On a large
Rust workspace the measured append was ~4.3 KB per session in `full` versus
0.4–0.9 KB in `adaptive`, and the smaller blocks also kept the agent from
re-reading files to interpret them. Use `full` to inspect what a block contains,
`adaptive` for normal sessions.

### No ripgrep

Where `rg` is not installed (some CI images and eval sandboxes), set:

```toml
[hooks]
rewrite_rg = true
```

A plain `rg` invocation is then rewritten at `PreToolUse` to
`command grep -r -H -n -F ...` before it runs: `command` bypasses a shell
function or alias named `grep`, `-F` does fixed-string matching so the literal
pattern means the same thing as in `rg`, and `-H` keeps `path:line:content` so
enrichment still maps hits. `--exclude-dir` keeps grep from scanning `target/`
and `node_modules/` the way ripgrep skips them via `.gitignore`.

Only **literal** patterns are rewritten. Anything with regex metacharacters
(`|`, `(`, `)`, `+`, `?`, `[`, `]`, `{`, `}`, `^`, `$`, `*`, `.`, `\d`, `(?i)`,
…) is left untouched: ripgrep uses Rust regex, while grep defaults to BRE, and
even `grep -E` is not equivalent (`\d`, `\p{…}` have no grep equivalent).
Returning `None` makes the shell report `command not found` clearly instead of
silently returning zero lines and fooling the agent into thinking there are no
matches. Common non-regex flags translate (`-i`, `-w`, `-v`, `-l`, `-c`, `-q`,
`-o`, `-A/-B/-C`, `-e`, `-g/--glob`); rg-only flags (`--type`, `--json`,
`--files`, unknown ones) leave the command alone.

## A missing search binary

When a shell command fails because `rg`, `fd` or `ag` is not installed, the hook
answers once with a note naming `codegraph_search_symbol` / `codegraph_context`
and `grep -rn` (which the hook normalizes), instead of leaving the agent to try
`ls`, `wc` and `sed`. The note fires on the shells' own wording (`command not
found: rg`, `rg: not found`) and never on a path that merely contains "not
found".

## Freshness

`.codegraph/index.stamp` records every indexed file's mtime/size. The hook reads
it per call and works from a **per-file** view:

- A file edited after indexing is stale: its hits are left unenriched (line
  numbers may have moved), and a `Read` of that file gets no block.
- Every other file keeps its block, so editing one file no longer disables the
  hook for the rest of the session.
- If the stamp itself is unusable (missing, written by another binary version, a
  different root, or too slow to verify within 2 s), nothing is enriched.
- Hijack is suppressed while any hit was filtered as stale: a replacement would
  drop those matches.

Re-index to bring edited files back:

```bash
codegraph init
# or, via MCP:
codegraph_index {}
```

A full skip still records a telemetry decision (`reasons: ["stale_index"]`), and so
does an empty search result (`reasons: ["empty_result"]`). The second matters
for measurement: a search that should have matched and came back empty points at
the environment — a shell function shadowing `grep` — rather than at the hook's
cost, and those runs have to be separated before comparing configurations.

## Debugging

```bash
codegraph hook --explain < payload.json   # decision/enrichment trace
codegraph doctor                          # index stats
CODEGRAPH_HOOKS=off                       # emergency pass-through
```

Direct invocation (useful in tests):

```bash
echo '{"hook_event_name":"PreToolUse","tool_name":"run_terminal_command",
       "cwd":"'$PWD'","tool_input":{"command":"grep foo src/"}}' \
  | codegraph hook --explain
```

## Limitations

- `find` is a file-name query; its summary covers indexed source files only.
- `sed` enrichment handles numeric line ranges; regex addresses and write
  scripts pass through.
- Native tool result shapes vary between harnesses; when a shape cannot be
  echoed safely, CodeGraph uses `additionalContext`. On Grok, `read_file` /
  `Read` results are objects whose schema Grok validates against, so the
  enrichment block is always sent as `additionalContext` rather than
  `updatedToolOutput`.
- Hook installation targets Linux/macOS only; Windows users should rely on
  the MCP server and skills.

A/B measurements (cost, turns, correctness per scenario) and the harness
rules are in [benchmarks/hook-ab.md](benchmarks/hook-ab.md).
