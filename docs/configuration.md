# Configuration Reference

Complete reference for `.codegraph/config.toml`.

## File Location

```
.codegraph/
  config.toml      # Main configuration
  .gitignore       # Pre-filled (index never committed)
  version          # Codegraph version that created the directory
```

## Full Configuration Example

```toml
# Language toggles (all 14 enabled by default)
[languages]
rust = true
go = true
python = true
typescript = true
javascript = true
java = true
c = true
cpp = true
csharp = true
ruby = true
php = true
scala = true
swift = true
lua = true
svelte = true
astro = true

# C/C++ header handling
# headers = "auto"   # "auto" (default), "c", or "cpp"

# File-source filters (one table per source; the code indexer uses kind = "code")
[source.repo]
kind = "code"
root = "."
include = ["rs", "go"]          # kind=code: extension whitelist (no dots)
exclude = [
  "**/*_test.go",
  "vendor/**",
  "*.min.js"
]
respect_ignore = true           # honor .gitignore / .git/info/exclude
skip_hidden = true              # skip dotfiles/dotdirs
ignore_filename = ".codegraphignore"

# Storage backend
[storage]
type = "sqlite"  # "sqlite" | "lmdb" | "redis" | "memory" | "postgres" | "mysql"
# DSN override (optional; defaults derived from type)
# dsn = "sqlite:///path/to/db.sqlite"
# dsn = "lmdb:///path/to/db.lmdb"
# dsn = "redis://localhost:6379"
# For postgres/mysql: use dsns (shard list) + repo_id — see Storage Backends doc

# Semantic search (vector KNN) — OFF by default
[embedding]
# backend = "fastembed"              # "hashing"/unset = off
# model = "bge-small-en-v1.5"         # 384-dim, default
# cache_dir = "~/.cache/codegraph/embeddings"
# SQLite-only: HNSW ANN via sqlite-vss
# vss_extension = "~/.cache/codegraph/embeddings/vss"
# execution_provider = "coreml"       # macOS hardware acceleration

# Jev rerank cho codegraph_context — OFF by default (dữ liệu rời máy khi bật)
[jev]
# enabled = true
# endpoint = "https://opencode.ai/zen/v1/systemone"
# model = "jev-1.13-free"      # "jev-1.13" = bản trả phí
# api_key_env = "OPENCODE_API_KEY"   # token CHỈ đọc từ env, không lưu trong file này
# timeout_ms = 2000            # quá hạn → fail-open về hành vi cũ
# max_candidates = 40          # số candidate gửi cho Jev
# min_probability = 0.25       # xác suất tối thiểu của symbol hạng 1
# repo = ""                    # tên repo trong `state`; rỗng → basename workspace root
# doc_include_values = false   # đưa value của doc node vào mô tả option (tốn token)
# doc_value_chars = 120        # cắt value còn bao nhiêu ký tự khi bật cờ trên

# Document graph — ingest structured docs (yaml/json/toml/hcl/nginx/markdown)
[docgraph]
# enabled = true          # default: on when `paths` is non-empty
# paths = ["infra/*.tf", "config/**/*.yaml"]   # globs from project root; "path:format" overrides detection
# doc_base = 1000000000   # doc node id base (default 1e9)
# pattern_base = 3000000000  # mined-pattern id base (default 3e9)
# bloom_cap = 64
# aliases = [["instances", "replicas"]]

# Binary graph — symbols extracted from ELF/PE/Mach-O binaries
[bingraph]
# enabled = true
# bin_base = 2000000000   # binary symbol id base (default 2e9)
# [bingraph.storage]      # sqlite only; other backends fall back to memory
# type = "sqlite"

# Binary analysis with radare2
[binary]
# enabled = true       # on by default; skipped with a warning if r2 is not on PATH
# depth = "aaa"        # "aaa" (full) | "fast" (af + aar + aac)
# cfg_markers = true   # build IF/LOOP/SWITCH markers from each function's CFG (pdfj)
# cache = true         # cache analysis by (path, mtime, size)
```

---

## Section Reference

### `[languages]`

Enable/disable individual language extractors. All 14 are enabled by default.

| Key | Language | Tree-sitter Grammar |
|-----|----------|---------------------|
| `rust` | Rust | tree-sitter-rust |
| `go` | Go | tree-sitter-go |
| `python` | Python | tree-sitter-python |
| `typescript` | TypeScript | tree-sitter-typescript |
| `javascript` | JavaScript | tree-sitter-javascript |
| `java` | Java | tree-sitter-java |
| `c` | C | tree-sitter-c |
| `cpp` | C++ | tree-sitter-cpp |
| `csharp` | C# | tree-sitter-c-sharp |
| `ruby` | Ruby | tree-sitter-ruby |
| `php` | PHP | tree-sitter-php |
| `scala` | Scala | tree-sitter-scala |
| `swift` | Swift | tree-sitter-swift |
| `lua` | Lua | tree-sitter-lua |
| `svelte` | Svelte | tree-sitter-svelte-next (script re-parse JS/TS) |
| `astro` | Astro | tree-sitter-astro-next (frontmatter/script re-parse JS/TS) |

**Headers**: The `headers` key controls `.h` file parsing:
- `"auto"` (default): Detect from project — C++ if `.cpp`/`.hpp` present, C if `.c` present, inspect each `.h` for C++ syntax in mixed projects
- `"c"`: Force all `.h` as C
- `"cpp"`: Force all `.h` as C++

### `[source.<name>]`

Controls which files the indexer walks. One table per source; the code indexer
uses the section whose `kind` is `"code"` (`kind` defaults to `code`). If several
sections declare `kind = "code"`, the first one by table name wins and a warning
is logged.

| Key | Type | Description |
|-----|------|-------------|
| `kind` | String | `"code"` (default), `"document"`, or `"binary"`. Only `code` affects the code index today |
| `root` | String | Directory to scan, relative to the project root (default `"."`). `.codegraphignore` is looked up from this root |
| `include` | `Vec<String>` | `kind = "code"`: extension whitelist without dots (default `[]` = every known extension) |
| `exclude` | `Vec<String>` | `glob` patterns matched against the path relative to `root` (empty = no excludes) |
| `respect_ignore` | bool | Honor `.gitignore` / `.git/info/exclude` (default `true`) |
| `skip_hidden` | bool | Skip dotfiles and dot-directories (default `true`) |
| `ignore_filename` | String | Custom ignore filename, gitignore syntax (default `.codegraphignore`) |

`include` and `exclude` apply *before* language detection: excluded files are
never parsed. `.codegraphignore` is still honored independently and is the right
place for per-developer exclusions. Invalid `exclude` globs are ignored. Omitting
`root` uses the project root without a warning. A configured `root` that is not
an existing directory logs a warning and falls back to the project root while
keeping `include`, `exclude`, and the other overrides; the filters do not reset.
An unknown `kind` logs a warning and falls back to the defaults.

> The old `[walker]` table documented in earlier versions was never read by the
> indexer. Use `[source.<name>]`.

### Config layout: V1 and V2 (modules)

Two layouts are accepted. Without `version`, the flat layout documented on this
page is read. `version = 2` groups settings by graph and binds one module per
role:

```toml
version = 2

# Declare an implementation. Built-ins need no entry; `path` makes it a dynlib.
[modules.acme-pg]
kind = "storage"          # storage | extractor | flow | solver | tool
path = "/opt/acme/libacme_codegraph_storage.so"
abi = 1
[modules.acme-pg.settings]
dsn = "postgres://db1/codegraph"
schema = "acme"

[codegraph.storage]
module = "acme-pg"
[codegraph.extractor]
module = "tree-sitter"
[codegraph.flow]
module = "symbolic"
solver = "z3"             # z3 requires a build with `--features solver-z3`
[codegraph.flow.settings]
timeout_ms = 5000

[docgraph]
paths = ["infra/**/*.tf"]
[docgraph.storage]
module = "sqlite"         # docs dataset; defaults to the code index module
[docgraph.extractor]
module = "docs"

[bingraph.extractor]
module = "binary"
```

Built-in ids:

| Role | ids |
|---|---|
| storage | `sqlite`, `lmdb`, `redis`, `postgres`, `mysql`, `memory` |
| extractor | `tree-sitter` (code), `docs`, `binary` |
| flow | `symbolic` |
| solver | `none`, `z3` |
| tool | `grep`, `rg`, `find`, `sed`, `native-grep`, `read` |

Tool modules (`kind = "tool"`) route agent search commands to the enrichment
hook. They own no graph role; `[codegraph.*]` bindings are unnecessary. Tool
modules are declared in the V2 layout; V1 configs use the shipped code defaults.
A fresh `codegraph init` appends the defaults:

```toml
[modules.grep]
kind = "tool"
enabled = true
[modules.grep.settings]
programs = ["grep", "egrep", "fgrep"]
normalize = true
action = "enrich"
include_symbol = true
callers_depth = 1
include_callees = true
include_flow = true
flow = "chain"            # chain | explore | off
format = "block"          # block | json | off
max_matches = 200

[hooks]
enabled = true
freshness = "strict"
```

Settings merge key-by-key over the shipped defaults. `include_symbol = false`
keeps the `path:line-range` header without the function name. See
[hooks.md](hooks.md) for the full module surface and output contract.

`docgraph` and `bingraph` inherit the code index's storage module when they do
not name one, so `[codegraph.storage] module = "lmdb"` also moves the docs and
binary datasets to LMDB. A graph only binds roles it uses; binding `flow` under
`docgraph` or `bingraph` is a config error.

`codegraph init` rewrites a flat config as `version = 2` in place, keeping
values and table comments, and warns about bindings that do not resolve. Running
it again leaves a V2 file untouched. `codegraph init --no-index` performs the
same migration without rebuilding the index.

### `[attributes]`

Shared, opaque values handed to every module when it opens. This is the intended
home for enterprise license keys, internal endpoints and deployment hints:

```toml
[attributes]
license_key = "$CODEGRAPH_LICENSE"
api_base    = "https://internal.example/api"
region      = "eu-west"
```

- `$VAR` and `${VAR}` are substituted from the process environment; `$$` is a
  literal `$`.
- A missing variable is an error in strict parsing (`init`, tests). The lenient
  load path used by running commands warns and drops that attribute.
- Values are never logged, never returned by an MCP tool and never written to
  the index.
- Built-in modules ignore attributes; an extension module reads the ones it
  needs at open.

Repository identity is not configured here. A storage module owns its tenant
mapping; the host passes the repository it is opening and reads the tenant back
from the handle.

### `[storage]`

Selects the storage backend for the semantic graph.

| `type` | Description | Default DSN | Notes |
|--------|-------------|-------------|-------|
| `sqlite` | SQLite WAL mode, single file | `sqlite://<root>/.codegraph/db.sqlite` | Default, recommended for most uses |
| `lmdb` | Memory-mapped KV, directory | `lmdb://<root>/.codegraph/db.lmdb` | Mmap-friendly for large indexes |
| `redis` | Redis backend | **Required** — no sensible default | Needs running Redis server |
| `memory` | Ephemeral in-process | N/A | Nothing persisted; for testing |
| `postgres` | PostgreSQL, sharded by `repo_id` | **Required** via `dsns` | Multi-tenant; see below |
| `mysql` | MySQL, sharded by `repo_id` | **Required** via `dsns` | Multi-tenant; see below |

**DSN override**: Set `dsn` to override the default for any backend.

**LMDB map size** (`type = "lmdb"`): map mặc định **8 GiB** trên 64-bit (1 GiB
trên 32-bit). LMDB chỉ reserve *address space* — `data.mdb` là file sparse, chỉ
tốn đĩa cho trang thực ghi. Khi dữ liệu chạm **25%** map, CodeGraph tự nhân đôi
map trước write txn kế tiếp, nên `MDB_MAP_FULL` không còn chặn ingest. Muốn đặt
mức khởi đầu khác (ví dụ container giới hạn address space):
```bash
export CODEGRAPH_LMDB_MAP_SIZE_MB=2048
```

**Postgres/MySQL (multi-tenant, sharded)**:
```toml
[storage]
type = "postgres"  # or "mysql"
dsns = [
  "postgres://user:pass@db1:5432/codegraph",
  "postgres://user:pass@db2:5432/codegraph",
]
# repo_id is auto-generated by `codegraph init` and written here
# repo_id = 14028493579208694412
```

- Sharding: `shard = repo_id % len(dsns)`
- Schema **not auto-applied** — run SQL files from `sql/postgres/` or `sql/mysql/` manually before indexing
- See `sql/README.md` for full schema and sharding design

### `[jev]`

Bật rerank ngữ nghĩa bằng **Jev** (TypeSafe SystemOne — một *decision model*,
không phải chat model) cho `codegraph_context`, `codegraph_search_symbol` và ba
tool document search (`codegraph_graphdoc_search`,
`codegraph_graphdoc_search_value`, `codegraph_graphdoc_search_struct`).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | `bool` | `false` | Opt-in: khi bật, query + tên symbol + đường dẫn file được gửi tới `endpoint` |
| `endpoint` | `String` | `https://opencode.ai/zen/v1/systemone` | URL đầy đủ của SystemOne endpoint |
| `model` | `String` | `"jev-1.13-free"` | Model id. `jev-1.13` là bản trả phí (phải tự khai báo) |
| `api_key_env` | `String` | `"OPENCODE_API_KEY"` | Tên biến môi trường chứa token — **không** đọc key từ config |
| `timeout_ms` | `u64` | `2000` | Timeout request; quá hạn → fail-open |
| `max_candidates` | `usize` | `40` | Số candidate tối đa gửi Jev (Choice nhận tối đa 255 options) |
| `min_probability` | `f32` | `0.25` | Xác suất tối thiểu của symbol **hạng 1** để coi là khớp |
| `repo` | `String` | unset | Tên repo trong `state`; rỗng → basename của workspace root |
| `doc_include_values` | `bool` | `false` | Khi rerank doc: đưa **value** của node vào mô tả option. Key một mình thường không phân biệt được (`spec.replicas` ở nhiều file); giá trị giúp Jev chọn đúng nhưng tốn token theo số candidate |
| `doc_value_chars` | `usize` | `120` | Cắt value còn bao nhiêu ký tự khi `doc_include_values = true` |

**Behavior**:
- **Off by default.** Chỉ chạy khi `enabled = true` **và** env `api_key_env` có giá trị.
- Bật `rerank = "jev"` ở MCP arg của `codegraph_context`, `codegraph_search_symbol`
  và 3 tool document search. Response có `match_score.probability` cho từng hit và
  `no_match` khi không candidate nào đủ liên quan.
- `codegraph_search_symbol` chỉ rerank **trang đầu**: `offset > 0` hoặc có `resume`
  → lỗi rõ ràng (rerank phá tính ổn định của phân trang). Pool = `limit × 4`
  (cap `max_candidates`), binary rows giữ nguyên thứ tự.
- Doc tool trả **object** `{results, no_match, rerank}` khi `rerank = "jev"` (mặc
  định vẫn là array như cũ). Pool rộng hơn `limit` để model có lựa chọn.
- `doc_include_values` mặc định **tắt**: bật khi các node trùng key ở nhiều file và
  bạn cần Jev phân biệt bằng giá trị.
- Candidate pool = query gốc + từng token của query (`Contains`), lọc kind code
  (function/method/class/interface/enum/module/file) và **loại test/bench**.
- Pool < 3 candidate → không gọi API (trả thứ tự cũ / `no_match` tuỳ tool).
- **Fail-open** toàn bộ: timeout, 4xx, JSON lỗi, thiếu token → giữ thứ tự cũ, kèm
  `rerank.used = false` và `reason`.
- Quyết định "không khớp" dựa trên option `none_of_the_above` thắng xác suất candidate
  hạng 1 (hoặc hạng 1 dưới `min_probability`). Câu hỏi Noul chỉ để chẩn đoán.

```toml
[jev]
enabled = true
```

```bash
export OPENCODE_API_KEY="..."
```

### `[embedding]`

Enables optional semantic search (vector KNN over symbol embeddings).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `backend` | `String` | unset (off) | `"fastembed"` to enable; `"hashing"` for deterministic fallback |
| `model` | `String` | `"bge-small-en-v1.5"` | ONNX model name (384-dim) |
| `cache_dir` | `String` | `"~/.cache/codegraph/embeddings"` | Global model cache directory |
| `vss_extension` | `String` | unset | SQLite-only: path to sqlite-vss extension for HNSW ANN |
| `execution_provider` | `String` | unset | `"coreml"` for macOS Apple Neural Engine/GPU |

**Behavior**:
- **Off by default** — no embedding model runs unless `backend = "fastembed"`
- Release binary bundles fastembed (ONNX runtime) — no rebuild needed
- With embeddings enabled, `codegraph_search_symbol` gains `match` modes: `"semantic"` (vector KNN) and `"hybrid"` (RRF merge of substring + semantic)
- Vectors persisted with index — restarts reuse without re-embedding
- **Error on load failure** — if model fails to load, opening index errors out (no silent fallback)

**Pre-download model** (for offline indexing):
```bash
codegraph embed --model bge-small-en-v1.5
```
Requires binary built with `--features fastembed`.

### `[docgraph]`

Configures ingest of structured documents into the document graph at `codegraph init`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | `bool` | on when `paths` non-empty | Turn doc ingest on/off |
| `paths` | `Vec<String>` | `[]` | Globs from project root (`config/**/*.yaml`); a `:format` suffix (`"deploy/README:hcl"`) overrides extension detection |
| `storage` | table | derived from `[storage]` | `{ type, dsn }` override; default dataset is `.codegraph/docs.sqlite` for sqlite |
| `doc_base` | `u64` | `1e9` | ID base for doc nodes |
| `pattern_base` | `u64` | `3e9` | ID base for mined structural patterns |
| `bloom_cap` | `usize` | `64` | Bloom-filter cap |
| `aliases` | `Vec<(String, String)>` | `[]` | Key normalization aliases, e.g. `["instances", "replicas"]` |

### `[bingraph]`

Binary graph dataset — binary symbols live separately from the code index so search/list query the SQL index lazily without rebuilding RAM.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | `bool` | `true` | Toggle binary graph |
| `storage` | table | — | `{ type, dsn }`; **sqlite only** — other backends fall back to in-memory with a warning |
| `bin_base` | `u64` | `2e9` | ID base for binary symbols (kept clear of docs 1e9/3e9 and code IDs) |

### `[binary]`

Controls radare2 analysis of binaries found in the repo (requires `radare2` on `PATH`; skipped with a warning if missing — see `codegraph doctor`).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | `bool` | `true` | Analyze binaries during index |
| `depth` | `"aaa"` \| `"fast"` | `"aaa"` | `"aaa"` full analysis; `"fast"` runs `af` + `aar` + `aac` (better for large binaries) |
| `cfg_markers` | `bool` | `true` | Build IF/LOOP/SWITCH markers from each function's CFG (`pdfj`) |
| `cache` | `bool` | `true` | Cache analysis by `(path, mtime, size)` to avoid re-running `aaa` |

### `[proof]`

Selects the solver used by `codegraph_proof` for specification obligations. The default is `z3` (the `codegraph` crate enables `solver-z3` by default). A binary built without the feature reports every obligation `unknown` with `solver_unavailable`; it never falls back to another backend.

This is the **V1 flat layout**. In **V2** (`version = 2` in `.codegraph/config.toml`), proof settings live under `[codegraph.flow.settings]` instead — `proof_from_flow` maps `flow.settings` into `ProofConfig`, so `theory_files`, `solver`, `solver_timeout_ms`, `solver_rlimit`, `theories`, `theory_defs`, and `replay_mode` all go in that settings table. A flat `[proof]` table at the top level of a V2 file is an unknown section and is ignored.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `solver` | `"none"` \| `"z3"` | `"z3"` | Backend selection. `"z3"` requires a binary built with the `solver-z3` feature (enabled by default in the `codegraph` crate); without it the result stays `unknown` |
| `solver_timeout_ms` | `u64` | `30000` | Per-query timeout; must be greater than 0 |
| `solver_rlimit` | `u64` | `10000000` | Z3 resource limit; must be greater than 0 |
| `theories` | array of strings | `["math", "physics"]` | Built-in theory sets available to spec expressions: `math` (`abs`, `min`, `max`, `dist2`) and `physics` (`kinetic_energy`, `momentum`, `photon_energy`, `hamiltonian`). An unknown set name is a configuration error |
| `theory_defs` | array of tables | `[]` | User-authored definitions available to spec expressions. Each entry is `{ name, params = [{ name, sort }], body = <expr> }`; `<expr>` uses the spec expression shape `{ kind, args }`. A spec references a definition with `{ kind = "call", args = { name = "…", args = [ … ] } }`. Definitions are macro-expanded before validation; wrong arity or unknown names become unsupported obligations, never silent passes |
| `theory_files` | array of strings | `[]` | `.theory` files parsed for definitions, relative to the project root. A missing file or a parse error is a configuration error. Definitions from files override built-ins and `theory_defs` of the same name; spec-level `defs` override both |
| `replay_mode` | `"off"` \| `"policy"` \| `"guided"` \| `"auto"` | `"auto"` | Sandbox replay of refuted spec obligations (Phase 7b). `"auto"` = policy first, guided only on mixed polarity; `"off"` keeps structural-only replay; `"policy"` runs the compiled entry under a uniform branch policy with configured mocks only; `"guided"` forces each recorded branch arm and synthesizes zero mocks for missing callees. `validated` carries `evidence: "unsteered"` or `"guided"` — guided only establishes lowered-CFG realizability, not runtime reachability. Loops/switch/try paths are never validated. Each replay costs one JIT compile (~tens of ms). Mocks for `policy` come from `[sandbox] mock_dirs` (default `sandbox/mocks/`, `*.rhai` files declaring `fn <name>(args) { ... }`); a `validated` verdict is relative to mock semantics — a wrong mock yields a wrong verdict. Also settable per call via the `replay_mode` argument of `codegraph_proof`, which takes precedence over this key |

#### `[hooks]`

Global CodeGraph hook settings, read by `codegraph hook`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | `bool` | `true` | Master switch for tool-enrichment hooks |
| `freshness` | `string` | `"strict"` | Per-file index check: hits in a file edited after indexing are left unenriched; unchanged files keep their blocks |
| `max_matches` | `u64` | `200` | Max matches per enriched grep/find |
| `mode` | `off` / `minimal` / `full` / `adaptive` / `shadow` | `"adaptive"` | Hook enrichment mode. `"adaptive"` (default) picks skip/pointer/evidence per result (`budget_bytes` caps L2); `"full"` always emits the whole block; `"minimal"` emits only the Level 1 pointer; `"shadow"` computes the adaptive decision and emits as `full`; `"off"` disables enrichment |
| `shadow` | `bool` | `true` | With `adaptive`, log the decision while still emitting `full` |
| `budget_bytes` | `usize` | `0` | Byte cap for a single emitted enrichment block. `0` = no limit. Applied to the rendered L2 block; over-cap blocks degrade to the L1 pointer |
| `max_per_session` | `usize` | `0` | Max enriched blocks per session; `0` = no limit |
| `skip_trivial_shell` | `bool` | `true` | Skip enrichment for a short shell `grep`/`rg` (≤3 matches, one file, not a test/mock path) before loading the index |
| `lint_on_stop` | `bool` | `false` | Run `codegraph lint check --lint --fail-on required` on files edited this turn when the `Stop` hook fires. Opt-in; fail-open on infrastructure errors |
| `protect_lint_config` | `bool` | `true` | Block a `Stop` when `.codegraph/policy.toml` or `config.toml` changed this turn, so the agent cannot silently weaken the lint gate |
| `hijack_action` | `module` / `off` / `hijack` | `"module"` | Override the per-module `action`: `"module"` defers to each module, `"off"` disables hijack, `"hijack"` forces it for grep/rg/native-grep |
| `hijack_min_bytes` | `usize` | `4000` | Minimum result size before hijack is considered |
| `hijack_max_bytes` | `usize` | `2000` | Cap on the replacement text; it must also be under half the original output |
| `hijack_max_symbols` | `usize` | `12` | Symbols listed in a hijack replacement |
| `hijack_excerpt_lines` | `usize` | `10` | Excerpt lines kept from the original output |
| `max_block_bytes` | `usize` | `0` | Hard cap on an `enrich` block (bytes); `0` = unlimited. Cut at a line boundary with a pointer to the query tools |
| `rewrite_rg` | `bool` | `false` | Rewrite a literal `rg` call to `command grep -r -H -n -F` **only when no `rg` is on PATH**. Patterns with regex metachar are left alone |

#### `[intel]`

P2 learning engine settings. Without a trained champion at `.codegraph/intel/champion.json`, the hook falls back to the rule table and these keys have no effect on routing.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `epsilon` | `f64` | `0.05` | Epsilon-greedy exploration probability |
| `epsilon_cap_per_session` | `usize` | `2` | Max explorations per session |
| `explore_window` | `"adjacent"` | `"adjacent"` | Adjacent actions only (L0↔L1↔L2) |
| `p_min` | `f64` | `0.9` | Minimum P(success) to accept an action |
| `state_model` | `"fsm"` | `"fsm"` | Phase model: `"fsm"` or `"hmm"` |

An unknown solver name, an unknown theory set, or a zero limit is a configuration error. Runtime selection only chooses among backends compiled into the binary; it never substitutes a different solver.

```toml
[proof]
solver = "z3"
solver_timeout_ms = 30000
solver_rlimit = 10000000
theories = ["math", "physics"]
theory_files = ["theories/geometry.theory"]

# A definition the spec can reference by name, in structured form.
[[proof.theory_defs]]
name = "double"
params = [{ name = "n", sort = { sort = "int", width = 32 } }]
body = { kind = "add", args = [{ kind = "var", args = "n" }, { kind = "var", args = "n" }] }
```

**`.theory` files.** Definitions are declarative data, loaded at runtime:

```text
# theories/geometry.theory
def abs(x) = ite(x < 0, -x, x)
def dist2(x1, y1, x2, y2) = (x1 - x2)^2 + (y1 - y2)^2
def slope_of_square(x) = derivative(x^2, x)
```

The grammar is `def name(params) = expression`, with `#` comments. Operators, lowest to highest precedence:

| Operators | Meaning |
|---|---|
| `=>` | implication (right-associative) |
| `\|\|`, `&&` | boolean or, and |
| `==`, `!=`, `<`, `<=`, `>`, `>=` | comparisons |
| `+`, `-` | additive |
| `*`, `/`, `%` | multiplicative, integer division, modulo |
| `-`, `!` | unary minus, negation |
| `^` | integer power (right-associative) |
| `ite(c, a, b)`, `name(args...)` | conditional, definition call |

Expressions use mathematical integers. `derivative(f, x)` expands the exact polynomial derivative (`derivative(x^2 + 3*x, x)` → `2*x + 3`); division and modulo are rejected because they are not polynomial operations. `integral(f, x)` returns an antiderivative only when every coefficient divides evenly (`integral(2*x, x)` → `x^2`); fractional coefficients are reported as unsupported. Both operators are compile-time rewrites — no calculus is trusted at solve time.

The built-in `math` and `physics` sets ship as `.theory` files inside the binary. Disable them with `theories = []`.

Sequence predicates such as `sorted` need quantifiers over array indices; quantifiers and arrays are outside the supported fragment (`unsupported_quantifier`), so those conditions stay `unknown` by design. Theories cover formulas expressible in Boolean and integer arithmetic.

For how a `codegraph_proof` call references these definitions (`pre`, `post`, `asserts`, branch conditions, loop invariants), see [Theories in a spec](codegraph.md#theories-in-a-spec).

**Release builds include Z3.** Official release archives, `.deb`/`.rpm`, AUR, and the Homebrew formula are built with `solver-z3`, which links a prebuilt libz3 statically — no system Z3 is needed on the build or user machine. Local builds keep Z3 out unless you pass the feature:

- Local release: `cargo build --release --features solver-z3`.
- cargo-dist: `features = ["solver-z3"]` under `[dist]` in `dist-workspace.toml` (already set). The musl target is excluded because the prebuilt Z3 archive is glibc-only.
- With any build, `[proof] solver = "z3"` is still required at runtime; a compiled backend is never selected implicitly.

---

## `[[effect_rules]]`

Declares per-call semantic behavior (effect) and/or control-flow role (marker).
One table only — `[[flow_rules]]` (the old flow-only table) is ignored with a warning
on load; its rules are merged into `[[effect_rules]]`.

```toml
[[effect_rules]]
call   = { exact = "PG_TRY" }
marker = "try_start"

[[effect_rules]]
call   = { contains = "ereport" }
effect = "panic"
marker = "throw"
label  = "Error"

[[effect_rules]]
call   = { prefix = "db." }
effect = "sql_query"
```

Each rule needs **at least one** of `effect` or `marker`:

| Key | Values | Notes |
|-----|--------|-------|
| `call` | `{ exact = "…" }`, `{ prefix = "…" }`, `{ contains = "…" }` | Matcher schema, shared with effect classification. First match wins in declaration order. |
| `effect` | `sql_query`, `sql_write`, `cache_read`, `cache_write`, `http_call`, `event_emit`, `file_read`, `file_write`, `log`, `panic` | External side effect. `effect = "none"` shadows a built-in default. Omitted = rule is marker-only. |
| `marker` | `try_start`, `try_end`, `catch_start`, `throw`, `if_true`, `if_false`, `branch_end`, `loop`, `loop_back`, `break`, `continue`, `return` | Control-flow marker whitelist. `CALL_ENTER`/`CALL_EXIT` are not allowed (would break the call graph). |
| `label` | string | Exception type / branch label. Valid only with `throw` | `catch_start` | `if_true`. |
| `keep_call` | boolean | Default `true` for `throw` (keeps `CallRecord`), `false` for other markers (macro emits marker only). |

Rules in `[[effect_rules]]` are applied **before** built-in effect defaults
(first match wins), so config can override the default table.

---

## Environment Variable Overrides

| Variable | Effect |
|----------|--------|
| `CODEGRAPH_INSTALL_DIR` | Install script target directory (default: `~/.local/bin`) |
| `CODEGRAPH_PROFILE` / `CODEGRAPH_PROFILE_FILE` | Enable internal profiling: `off`/`0`/`false` disables, `stderr` or a file path selects the sink |
| `CODEGRAPH_BENCH_REPOS_LIST` | File listing repos for criterion benches (codegraph-bench only) |

---

## Related Docs

- [Storage Backends](storage-backends.md) — Deep dive on each backend
- [Semantic Search](semantic-search.md) — Embedding setup, models, sqlite-vss, CoreML
- [Architecture](architecture.md) — How config maps to pipeline
- [README](../README.md) — Quick start

