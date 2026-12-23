# Spec 09 — CLI + file watcher

**Status**: ✅ done — implemented in `crates/codegraph` (`src/main.rs`).
The file-watcher section below is historical: the current tree relies on
explicit re-indexing (`codegraph init` / `codegraph_index`) plus
`.codegraph/index.stamp` for hook freshness.

## Goal

A deliberately minimal binary: workspace lifecycle + serving. All reading
and querying goes through MCP tools. The one exception is `codegraph hook`,
which must answer inside an agent hook process without an MCP session.

## Subcommands

| Command | What it does |
|---|---|
| `codegraph init [--no-index] [--no-hooks]` | Create `.codegraph/` (idempotent; preserves an existing `config.toml`), self-heal `repo_id` for RDBMS backends, full re-index unless `--no-index`, write `.codegraph/index.stamp`, install Claude Code / Grok Build hooks unless `--no-hooks`. Live progress bar by default |
| `codegraph deinit` | Remove `.codegraph/` |
| `codegraph embed [--model <m>] [--cache-dir <dir>]` | Pre-download the embedding model into the global cache (needs `fastembed` feature; default `bge-small-en-v1.5`) |
| `codegraph serve --mcp [--http …]` | Run the MCP server — stdio, or Streamable HTTP with `--addr` / `--allow-host` / `--allow-any-host` / `--api-key` / `--enable-observability` / `--format` (spec 07, [docs/mcp.md](../mcp.md)) |
| `codegraph hook [--agent auto\|claude\|grok] [--explain]` | Hidden agent-hook handler. Reads one PreToolUse/PostToolUse payload from stdin, normalizes `grep`/`rg` flags or appends call-graph context. Always exits 0 and falls back to the real output |
| `codegraph install` | Multi-agent client installer (spec 08) |

Global `--path <dir>` overrides the workspace root (default cwd).

## Tool-enrichment hook

- `init` merges hook entries that invoke `codegraph hook` directly into
  `.claude/settings.local.json` and `.grok/hooks/codegraph.json` when those
  agent folders exist. `--no-hooks` skips this. No `.codegraph/hooks/` wrapper
  folder is generated.
- `hook` normalizes grep/rg output flags in `PreToolUse` and appends
  `symbol_at` + callers/callees/flow context in `PostToolUse`. The real command
  output is preserved; failures and stale indexes pass through unchanged.
- `init` writes `.codegraph/index.stamp` (root, binary version, per-file
  mtime/size). The hook refuses to enrich when any stamped file changed.
- Config lives under `[modules.<id>] kind = "tool"` plus `[hooks]`; see
  [hooks.md](../hooks.md).

## File watcher

- Spawned by `serve` when the startup root is initialized **and** the
  backend has a local DSN (sqlite/lmdb/redis). `memory` and Postgres/MySQL
  get no watcher.
- `notify` + `notify-debouncer-full`, 500 ms debounce, recursive on the root.
- Ignores events under `.codegraph/`, `.git/`, and paths matched by the
  repo's `.gitignore` (note: it does not consult `.codegraphignore`).
- Any relevant event triggers a **full re-index** (`GraphIndex::open(dsn)` →
  `ingest`) — there is no incremental mode by design; simplicity over stale
  state. `SharedGraphIndex::ensure_fresh()` picks the new version up on the
  next query.

## Deviations from the original spec

- `sync`, `status`, `query`, `files`, `context`, `affected`, `watch`
  subcommands were cut — the MCP tools cover all of them, and `status` lives
  at `codegraph_status`.
- `init -i` became the inverse: indexing is the default, `--no-index` opts
  out.
- `hook` is the deliberate exception to “no query subcommands”: it must answer
  inside a hook process and never opens an MCP session.
- `init` also installs tool-enrichment hooks (and the freshness stamp) for
  Claude Code / Grok Build; `--no-hooks` restores lifecycle-only init.
- No per-event create/modify/delete handling — debounce then full re-index.
