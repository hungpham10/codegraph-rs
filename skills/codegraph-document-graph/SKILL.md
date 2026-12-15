---
name: codegraph-document-graph
description: Query structured config and design documents with CodeGraph's document graph — use when the answer lives in YAML/JSON/TOML/HCL/nginx/Markdown files (Kubernetes manifests, Terraform, app config, exported Figma JSON) rather than source code.
---

# The Document Graph

The document graph is a **separate dataset** from the code index. It parses structured files into a tree of typed nodes (`MAP`, `ARRAY`, `FIELD`, `INDEX`, `STRING`, `NUMBER`, `BOOL`, `NULL`, `ROOT`) and lets you search by key path, value, or shape instead of grepping and reading whole files.

The `codegraph_graphdoc_*` tool family never sees source code, and `codegraph_search_symbol` never sees documents. Do not cross the two.

## Configuration — `.codegraph/config.toml`

```toml
[docgraph]
enabled = true                      # default: on when `paths` is non-empty
paths = ["infra/*.tf", "config/**/*.yaml"]   # globs from project root
# storage = { type = "sqlite", dsn = ".codegraph/docs.sqlite" }  # defaults from [storage]
doc_base = 1000000000               # doc node id base
pattern_base = 3000000000           # mined-pattern id base
bloom_cap = 64
aliases = [["instances", "replicas"]]   # key normalization aliases
```

| Key | Type | Default | Use |
|---|---|---|---|
| `enabled` | bool | on when `paths` non-empty | Turn doc ingest on/off. |
| `paths` | string[] | `[]` | Globs from project root. Add `:format` to override detection, e.g. `"deploy/README:hcl"`. |
| `storage` | table | derived from `[storage]` | `{ type, dsn }`; sqlite default is `.codegraph/docs.sqlite`. |
| `doc_base` | u64 | `1e9` | Node id base, kept clear of code (`0`) and binary (`2e9`) ids. |
| `pattern_base` | u64 | `3e9` | Mined-pattern id base. |
| `bloom_cap` | usize | `64` | Bloom-filter cap. |
| `aliases` | [string,string][] | `[]` | Normalize key names before search (`instances` as `replicas`). |

`paths` are ingested during `codegraph init`/`codegraph_index`. Files outside `paths`, or one-off files, are ingested on demand (below).

## Ingest

```
codegraph_graphdoc_ingest {"path": "deploy/"}                    # directory: recursive, all matching files
codegraph_graphdoc_ingest {"path": "k8s/app.yaml"}               # single file, format auto-detected
codegraph_graphdoc_ingest {"path": "weird.conf", "format": "hcl"} # force a parser
codegraph_graphdoc_list {}                                        # doc id, path, format, root node, node count
```

- Formats: `hcl` (Terraform), `yaml` (Kubernetes), `json`, `toml`, `nginx`, `markdown`. Detection is by extension: `.tf`/`.hcl`, `.yaml`/`.yml`, `.json`, `.toml`, `.conf`/`.nginx`, `.md`/`.markdown`.
- A directory walks recursively; `limit` caps files (default `500`). `format` is ignored for directories.
- Node ids are **per ingest**. Re-ingesting or removing invalidates old node ids.

## Query

| Question | Tool | Key args |
|---|---|---|
| Find a setting by dotted key path | `codegraph_graphdoc_search` | `pattern` (`spec.replicas`), `depth` (default 1) |
| Find a value (image, host, port, URL, env) | `codegraph_graphdoc_search_value` | `query`, `limit` (default 20) |
| Find by structural shape | `codegraph_graphdoc_search_struct` | `pattern` (`MAP,FIELD,NUMBER`), `depth`, `limit` |
| Read one node and its subtree | `codegraph_graphdoc_hydrate` | `node_id`, `max_depth` (omit = unlimited) |
| Discover rare/recurring structures | `codegraph_graphdoc_patterns` | `refresh: true` to mine, then `refresh: false` to list |
| List / delete documents | `codegraph_graphdoc_list`, `codegraph_graphdoc_remove` | `doc_id` |

- `codegraph_graphdoc_search` matches the **last segments** of a dotted path at increasing `depth`, so `replicas` finds `spec.replicas` and `spec.template.spec.replicas`.
- `codegraph_graphdoc_hydrate` is the only tool that returns values. Keep `max_depth` at 1–3 to bound payloads on large documents.
- `codegraph_graphdoc_patterns {"refresh": true}` mines patterns first; rare shapes often expose scaffolding, background shapes rank last. Then list with `refresh: false`.

## Worked example: find a Kubernetes setting

```json
codegraph_graphdoc_ingest {"path": "deploy/"}
codegraph_graphdoc_search {"pattern": "spec.replicas"}
codegraph_graphdoc_search_value {"query": "nginx", "limit": 10}
codegraph_graphdoc_hydrate {"node_id": 1000000123, "max_depth": 2}
codegraph_graphdoc_remove {"doc_id": 7}   // after re-export / removal
```

## Optional rerank with Jev

`graphdoc_search`, `graphdoc_search_value`, and `graphdoc_search_struct` accept `rerank: "jev"`. It is opt-in and fail-open:

```toml
[jev]
enabled = true
doc_include_values = true    # include node values in the ranking text; better picks, more tokens
doc_value_chars = 120
```

With `rerank: "jev"` the response becomes `{results, no_match, rerank}` and adds `match_score.probability`. It sends candidate text off-machine only when enabled and `api_key_env` is set.

## Gotchas

- The document graph does **not** replace reading a file when you need prose, comments, ordering, or exact whitespace. It gives you keys, values, and shape.
- Search is over parsed structure. An invalid YAML file fails ingest; fix the file rather than force a format.
- Values returned by `hydrate` are strings as written, not resolved references (a `${VAR}` stays a literal).
- Re-indexing code does not re-ingest documents, and vice versa. They are independent datasets.

## Compose with pstack principles

| pstack skill | Composition |
|---|---|
| `principle-query-the-graph-first` | For "what is this config set to", `codegraph_graphdoc_search` + `codegraph_graphdoc_hydrate` before opening files. |
| `blast-radius` | Before changing a shared manifest, `codegraph_graphdoc_search_value` for every file that uses the value; the document graph shows configuration duplication the code index cannot. |
| `principle-prove-it-works` | The document graph proves what the file says, not what the running system loads. Verify rendered/effective config in the real environment. |
| `principle-experience-first` | Use `hydrate` values as the source of truth for exported design/config data; do not approximate from a screenshot. |
| `principle-encode-lessons-in-structure` | Add recurring files to `[docgraph].paths` so the next query is one call, not a directory walk. |
