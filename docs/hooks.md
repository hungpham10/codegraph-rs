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

`init` indexes the project, writes `.codegraph/index.stamp`, and installs hooks
for detected Claude Code / Grok Build projects:

- `.claude/settings.local.json` — `PreToolUse`/`PostToolUse` entries that run
  `codegraph hook --agent claude` directly
- `.grok/hooks/codegraph.json` — same for Grok

No wrapper file or `.codegraph/hooks/` folder is generated. Pass `--no-hooks`
to skip hook installation. Agent folders must be trusted (`/hooks-trust` or
`--trust`) before the harness runs project hooks.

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
```

Set `include_symbol = false` to keep the location header (`path:line-range`)
without the function name. `enabled = false` on a module disables it;
`[hooks] enabled = false` disables the hook entirely. The `programs` setting for
`grep` / `rg` sets which shell programs route to the module (defaults:
`grep`, `egrep`, `fgrep` and `rg`).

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
```

`find` and `sed` have their own flags:

```toml
[modules.find.settings]
include_file_symbols = true
max_file_symbols = 5
max_files = 50

[modules.sed.settings]
enrich_ranges = true
```

## Freshness

Enrichment is skipped when the index is stale. `.codegraph/index.stamp` records
every indexed file's mtime/size; if any recorded file changed, the hook falls
back to the real command output. Re-index after editing:

```bash
codegraph init
# or, via MCP:
codegraph_index {}
```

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
