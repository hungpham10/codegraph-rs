# CodeGraph

[![CI](https://github.com/hungpham10/codegraph-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/hungpham10/codegraph-rs/actions/workflows/ci.yml)
[![CodSpeed Badge](https://img.shields.io/endpoint?url=https://app.codspeed.io//badge.json)](https://app.codspeed.io//hungpham10/codegraph-rs?utm_source=badge)
[![codecov](https://codecov.io/gh/hungpham10/codegraph-rs/graph/badge.svg?token=PUSMFF0CM8)](https://codecov.io/gh/hungpham10/codegraph-rs)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/E1E11KPR01)

> **Local-first semantic code graph for AI agents** — tree-sitter parsing, global symbol IDs, call chains with control-flow markers, served over MCP. Single **~58 MB** static binary.

CodeGraph parses your codebase with tree-sitter, builds a **semantic graph** where every symbol gets a global ID and every function has a **call chain** (markers + callee IDs), stores everything under `.codegraph/` (SQLite by default), and exposes the graph to AI agents — Claude Code, Cursor, Codex CLI, opencode, Hermes, Antigravity — over the Model Context Protocol (MCP).

Agents that consult the semantic graph instead of grepping the filesystem make **fewer tool calls**, **explore faster**, and **stay within context**.

## Why CodeGraph?

- **Fewer tool calls** — agents navigate call chains (`codegraph_flow`), not grep
- **Grep stays useful** — `codegraph init` installs hooks that append callers, callees, and flow to real `grep`/`rg`/`find`/`sed` output ([docs/hooks.md](docs/hooks.md))
- **Local & fast** — full re-index 139 files in ~190 ms, nothing leaves your machine
- **Works everywhere** — 17 languages, 6 storage backends, ~38 MCP tools, one binary
- **Semantic, not syntactic** — symbols have global IDs; edges derived from call chains with markers (`LOOP`, `IF_TRUE`, `RETURN`, …)
- **Binary analysis** — builds call graphs directly from ELF/PE/Mach-O binaries via [radare2](docs/binary-analysis.md), no source needed

## ⚡ Quick Start

```bash
# 1. Initialize and index your project
cd ~/code/my-project
codegraph init

# 2. Serve to your agent over MCP (stdio)
codegraph serve --mcp

# ... or over Streamable HTTP (for remote/Docker)
codegraph serve --mcp --http --addr 0.0.0.0:8123
```

Reset generated index data without losing `config.toml` with `codegraph clean` (or remove the whole `.codegraph/` with `codegraph deinit`).

`codegraph init` also installs tool-enrichment hooks for Claude Code and Grok
Build when those agent folders exist: the agent's real `grep`/`rg`/`find`/`sed`
output is preserved and followed by enclosing-function, callers, callees, and
flow context. Pass `--no-hooks` to skip. See [docs/hooks.md](docs/hooks.md).

The agent binds the workspace with `codegraph_init {"path": ...}` and gets tools like `codegraph_search_symbol`, `codegraph_flow`, `codegraph_callers`, `codegraph_impact`, `codegraph_context` — all querying over MCP.

## 🤖 One prompt to install, set up, and try it

Paste this into your coding agent (Claude Code, Codex CLI, Cursor, opencode, …).
It installs the CLI, indexes the repo, registers the MCP server, and proves the
graph answers a real question:

```text
Install CodeGraph and set it up for this repository, then prove it works.

1. Install the CLI:
   curl -fsSL https://raw.githubusercontent.com/hungpham10/codegraph-rs/main/scripts/install.sh | sh
   (Windows: irm https://raw.githubusercontent.com/hungpham10/codegraph-rs/main/scripts/install.ps1 | iex;
   other installers are in the README). Verify with `codegraph --version`.
2. From the repo root run `codegraph init`. It indexes the workspace and, for
   Claude Code / Grok Build, installs the grep/read enrichment hooks. Show me
   the index summary.
3. Register the MCP server for me: `codegraph install --target <your-client>`
   (claude, codex, cursor, opencode, hermes, antigravity, or zcode; use `all`
   if unsure). Tell me if the client must be restarted.
4. Run `codegraph doctor`. If the CodeGraph MCP tools are already in your tool
   list, call `codegraph_status` and, if the session is not bound,
   `codegraph_init {"path": "<repo root>"}`. If they are not there yet, ask me
   to restart the client and stop.
5. Try the graph on a real question about this repo: pick one symbol with
   `codegraph_context` or `codegraph_search_symbol`, then run
   `codegraph_callers` on it. Tell me what it returned and what plain grep
   would have taken instead.
6. Report: what was installed, which hook files were written, the index stats,
   and the one query you ran. Do not edit source files.
```

After the first setup, use the graph through MCP (`codegraph_search_symbol`,
`codegraph_context`, `codegraph_callers`, `codegraph_impact`, `codegraph_flow`)
or through the enriched shell output described in [docs/hooks.md](docs/hooks.md).

## 📊 Comparison — Why Not X?

| Tool | Type | Local-First | Semantic Graph | MCP Native | Multi-Storage | Binary Size |
|------|------|-------------|----------------|------------|---------------|-------------|
| **CodeGraph** | Code graph + MCP | ✅ | ✅ (tree-sitter semgraph) | ✅ Built-in | ✅ 6 backends | ~58 MB |
| Aider RepoMap | Repo map generator | ✅ | ❌ (ctags-based) | ❌ | ❌ | N/A |
| Sourcegraph Cody | Cloud code search | ❌ (self-host) | ✅ (CodeQL) | Via extension | ❌ | N/A |
| Bloop | Code indexer | ✅ | ❌ (search only) | ❌ | ❌ | ~30 MB |
| CodeQL | Semantic analysis | ✅/Cloud | ✅ (QL queries) | ❌ | ❌ | Heavy |
| Kythe | Code graph | ✅ | ✅ | ❌ | ❌ | Complex setup |
| LSP servers | Per-language IDE | ✅ | Per-lang only | ❌ | ❌ | Per-lang |
| ast-grep | Structural search | ✅ | ❌ (pattern match) | ❌ | ❌ | ~10 MB |
| context7 | Docs MCP | ❌ | N/A | ✅ | ❌ | N/A |

→ [Full comparison with decision matrix](docs/comparison.md)

## 🧹 `codegraph lint` — convention linter for LLM agents

`codegraph lint` is a team-convention linter built on CodeGraph facts. LLM
agents read the conventions pack before writing code and fix every reported
violation afterwards — each violation carries a `fix_hint`, so the agent
repairs code instead of guessing:

```bash
codegraph lint init                        # write .codegraph/policy.toml
codegraph lint guide                       # conventions pack for the LLM / team
codegraph lint check                       # lint the repo (style, architecture, testing)
git diff | codegraph lint check --diff -   # change-aware validation
codegraph lint coverage                    # test-coverage estimate + threshold
```

Policies cover function size/parameter/nesting limits, naming conventions
(`*Service`, `Async` suffix), layer boundaries (`controller !-> repository`,
severity `blocking`), and required unit tests for changed business logic
(severity `required`), with per-area `[[override]]` scopes. Everything lives
under `.codegraph/` (`policy.toml`, `rules/`, `packs/`); coverage thresholds can
also live in `[lint.coverage]` in `.codegraph/config.toml`. See
[docs/codegraph-lint.md](docs/codegraph-lint.md) for the full policy schema.

## 📄 Supported Formats

CodeGraph supports parsing both **source code** (via tree-sitter) and **configuration/document** files:

### Source Code Languages
17 languages: TypeScript · TSX · JavaScript · Python · Go · Rust · Java · C · C++ · C# · Ruby · PHP · Scala · Swift · Lua · Svelte · Astro

### Configuration/Document Formats

| Format | Extension | Parser | Access |
|--------|-----------|--------|--------|
| YAML | `.yaml`, `.yml` | YamlParser | MCP |
| JSON | `.json` | JsonParser | MCP |
| TOML | `.toml` | TomlParser | MCP |
| **HCL** (HashiCorp) | `.hcl`, `.tf` | HclParser | MCP |

Document files can be ingested into a **document graph** and queried via:
- **MCP**: `codegraph_graphdoc_ingest`, `codegraph_graphdoc_search`, `codegraph_graphdoc_hydrate`, `codegraph_graphdoc_list`, `codegraph_graphdoc_stats`
- **GraphQL**: `docList`, `docSearch`, `docStats` queries and `docIngest`, `docSearch`, `docStats` mutations

## 🎯 Key Features

- **~38 MCP tools** — `search_symbol`, `flow`, `callers`, `callees`, `impact`, `search_flow`, `context`, `references`, `diff`, `sandbox`, `mermaid`, `explore_flow`, `status`, `graphdoc_ingest`, `graphdoc_search`, `graphdoc_patterns`, `graphbin_list`, and more
- **14 languages** — TypeScript · TSX · JavaScript · Python · Go · Rust · Java · C · C++ · C# · Ruby · PHP · Scala · Swift · Lua
- **6 storage backends** — SQLite (default), LMDB, Redis, Postgres, MySQL, Memory
- **Semantic search** — opt-in fastembed (BGE-small) for hybrid KNN + keyword search
- **Behavior sandbox** — JIT compile function groups + run against Rhai mocks
- **Binary analysis via radare2** — extracts functions, imports, strings and call chains (with IF/LOOP/RETURN/THROW markers) from ELF, PE and Mach-O binaries; requires `radare2` on `PATH` (skipped with a warning if missing, check `codegraph doctor`)
- **Full re-index always** — watcher debounces changes, re-indexes completely (simpler, no stale state)

## 📦 Install

Read the [server instructions](docs/codegraph.md) that ship with the binary — they tell your agent when to reach for which tool.

**Automatic (recommended)**

```bash
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/hungpham10/codegraph-rs/main/scripts/install.sh | sh

# Windows (PowerShell)
irm https://raw.githubusercontent.com/hungpham10/codegraph-rs/main/scripts/install.ps1 | iex
```

**Other options**: [Homebrew](https://github.com/hungpham10/homebrew-codegraph) • [AUR](https://aur.archlinux.org/packages/codegraph-rs-bin) • [.deb/.rpm](https://github.com/hungpham10/codegraph-rs/releases/latest) • `cargo install --git https://github.com/hungpham10/codegraph-rs codegraph`

[Full install guide →](docs/specs/08-installer.md)

## 🔧 Configuration (Essentials)

```toml
# .codegraph/config.toml
[storage]
type = "sqlite"  # or lmdb, redis, postgres, mysql, memory

[embedding]
# backend = "fastembed"  # enable semantic/hybrid search

[binary]
# enabled = true         # analyze binaries with radare2 (requires r2 on PATH)
# depth = "aaa"          # "aaa" (full) | "fast" (af + aar + aac)
```

[Full config reference →](docs/configuration.md) | [Storage backends →](docs/storage-backends.md) | [Semantic search →](docs/semantic-search.md) | [Binary analysis →](docs/binary-analysis.md)

## 🏗️ Architecture

```
files → tree-sitter (rayon) ──┐
                              ├→ semgraph (global IDs + chains)
binaries → radare2 (r2pipe) ──┘
  → GraphIndex (2 engines + pluggable storage)
  → MCP server (24 tools) → AI Agent
```

[Architecture deep-dive →](docs/architecture.md)

## 📚 Documentation Map

| Topic | File |
|-------|------|
| Architecture & Pipeline | `docs/architecture.md` |
| Extraction & Languages | `docs/specs/04-extraction.md` |
| Storage & GraphIndex | `docs/specs/03-db-layer.md` |
| MCP Server & Tools | `docs/specs/07-mcp-server.md` |
| CLI & Watcher | `docs/specs/09-cli-watcher.md` |
| Tool-Enrichment Hooks | `docs/hooks.md` |
| Semgraph Model | `docs/specs/02-core-types.md` |
| Installer Details | `docs/specs/08-installer.md` |
| **Full Comparison** | `docs/comparison.md` |
| Configuration Reference | `docs/configuration.md` |
| Storage Backends | `docs/storage-backends.md` |
| Semantic Search | `docs/semantic-search.md` |
| Binary Analysis (radare2) | `docs/binary-analysis.md` |
| Linter | `docs/codegraph-lint.md` |
| Linter Coverage | `docs/codegraph-lint-coverage.md` |
| Lint rule API (Rhai) | `docs/rhai-rules.md` |
| Spec Language (contracts) | `docs/spec-language-design.md` |
| Why Rust (Rewrite Story) | `docs/why-rust.md` |
| Development Guide | `docs/development.md` |

## 🤝 Contributing

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

See [Development Guide](docs/development.md) for feature flags, per-crate tests, and release process.

## Sponsors

You can buy me a coffee by sending me money by MOMO
<p align="center">
  <a href="https://www.momo.vn/">
    <img src="assets/sponsor/MOMO.JPG" alt="MoMo Sponsor" width="200" />
  </a>
</p>

## License

MIT. See [LICENSE](LICENSE).

## Acknowledgments

- Original TypeScript implementation by [@colbymchenry](https://github.com/colbymchenry)
- `tree-sitter` and all language grammar authors
- `rusqlite`, `notify`, `clap`, `tokio`, `rayon`, `ignore`, `dashmap`, `parking_lot`
