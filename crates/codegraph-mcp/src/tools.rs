use crate::session::{DetailLevel, OutputStyle};
use camino::Utf8Path;
use codegraph_api::{GraphApi, Pagination};
use codegraph_context::{Candidate, ContextRequest, Format, RankOutcome, Rerank};
use codegraph_core::{Error, Result, Symbol, SymbolKind, SymbolMatch};
use codegraph_docs::tokenize::DocToken;
use codegraph_graph::ExplorationBudget;
use rmcp::model::Tool;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// Định nghĩa một MCP tool — single source of truth cho `tools/list`.
///
/// Quy ước đặt tên theo dataset: `codegraph_graphcode_*` (code index),
/// `codegraph_graphdoc_*` (document graph), `codegraph_graphbin_*` (binary
/// graph). Tool dùng chung nhiều dataset hoặc thao tác trên session giữ tên
/// riêng: `codegraph_symbol`, `codegraph_search_symbol` (search gộp code +
/// binary), `codegraph_callers/callees/impact/flow` (route cả binary qua
/// `bin_base`), `codegraph_context`, `codegraph_search_flow`,
/// `codegraph_references`, `codegraph_mermaid`, `codegraph_status` (stats gộp
/// cả 3 dataset), `codegraph_init/deinit/index`, `codegraph_query_usage_report`.
#[cfg(test)]
#[path = "callers_tests.rs"]
mod callers_tests;

#[cfg(test)]
#[path = "rerank_tests.rs"]
mod rerank_tests;

#[cfg(test)]
#[path = "proof_tests.rs"]
mod proof_tests;

pub struct ToolDef {
    pub name: &'static str,
    desc: &'static str,
    schema: Value,
}

fn tool(name: &'static str, desc: &'static str, mut schema: Value) -> ToolDef {
    let props = schema["properties"]
        .as_object_mut()
        .expect("tool properties");
    props.entry("detail").or_insert_with(|| {
        json!({
            "type": "string", "enum": ["minimal", "medium", "verbose"],
            "description": "Symbol detail; overrides the session default in either output format."
        })
    });
    let format_key = if name == "codegraph_graphdoc_ingest" {
        "output_format"
    } else {
        "format"
    };
    let format = props.entry(format_key).or_insert_with(|| {
        json!({
            "type": "string", "enum": ["minimal", "medium"]
        })
    });
    format["description"] = json!("Response format; overrides session default. minimal = compact JSON with detail-aware symbol arrays and repeated records as {columns,rows}; medium = keyed JSON. See server instructions for array layouts.");
    if name != "codegraph_init" {
        format.as_object_mut().unwrap().remove("default");
    }
    ToolDef { name, desc, schema }
}

/// `tools/list` payload — chuyển mọi định nghĩa ở trên qua `rmcp::model::Tool`.
/// Chỉ trả về tool không hidden (visible tools).
pub fn rmcp_tools() -> Vec<Tool> {
    tool_defs()
        .into_iter()
        .map(|d| Tool::new(d.name, d.desc, Arc::new(rmcp::model::object(d.schema))))
        .collect()
}

/// Tool name có tồn tại trong danh sách không — phân biệt protocol error
/// (unknown tool → `method_not_found`) với tool error (client-visible).
pub fn is_known_tool(name: &str) -> bool {
    tool_defs().iter().any(|d| d.name == name)
}

/// Lấy tên canonical cho telemetry (alias trả về canonical của nó).
/// Assumes `name` is a known tool (checked by `is_known_tool` before calling).
pub fn canonical_name(name: &str) -> &'static str {
    // tool_defs() returns static string references; canonical names are also static.
    // Simple linear search is fine (44 tools, called per invocation).
    for d in tool_defs() {
        if d.name == name {
            return d.name;
        }
    }
    // Should not happen if called after is_known_tool check.
    // Return name as fallback (leaked to static if needed, but this path is unreachable in practice).
    Box::leak(name.to_string().into_boxed_str())
}

pub fn tool_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "codegraph_symbol",
            "Get symbol definition: look up one function, method, class or variable by id or exact name (go to definition). Duplicate names return ambiguous with all matches; retry with the id.",
            json!({ "type": "object", "properties": {
                "id": { "type": "integer" },
                "name": { "type": "string" },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol as a fixed-order positional array (default), medium = full object with default-valued fields omitted." }
            } }),
        ),
        tool(
            "codegraph_callers",
            "Find callers: who calls this function, direct or transitive (upstream call hierarchy, incoming calls, find usages). Code-index queries support timeout_ms and resume (retry with the same node and depth); binary queries do not.",
            json!({ "type": "object", "properties": {
                "resume": { "type": "string", "description": "Resume id returned by a timed-out code-index callers query." },
                "timeout_ms": { "type": "integer", "minimum": 0, "default": 20000 },
                "node": { "type": "integer" },
                "depth": { "type": "integer", "default": 1 },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            }, "required": ["node"] }),
        ),
        tool(
            "codegraph_callees",
            "Find callees: what this function calls directly (downstream outgoing calls, invoked functions).",
            json!({ "type": "object", "properties": {
                "node": { "type": "integer" },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            }, "required": ["node"] }),
        ),
        tool(
            "codegraph_impact",
            "Change impact analysis (blast radius): what breaks or is affected if I modify, rename or delete this symbol. Lists transitive dependents.",
            json!({ "type": "object", "properties": {
                "node": { "type": "integer" },
                "max_depth": { "type": "integer", "default": 3 },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            }, "required": ["node"] }),
        ),
        tool(
            "codegraph_flow",
            "Show the control flow inside one function: ordered calls with line, guard condition and effect, plus if/else branch and loop markers.",
            json!({ "type": "object", "properties": {
                "node": { "type": "integer" },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Detail for the embedded symbol (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            }, "required": ["node"] }),
        ),
        tool(
            "codegraph_explore_flow",
            "Trace interprocedural execution flow with one path model. Forward: pass entry_id to explore what that function can reach across calls, returns, branches, loops and exceptions. Backward: pass target_id to trace how execution reaches it from its callers. Exactly one of entry_id/target_id. Returns an array of paths, richest first; every path carries completeness (limits + caps hit), so a capped result is never presented as complete.",
            json!({ "type": "object", "properties": {
                "entry_id": { "type": "integer", "description": "Forward exploration: symbol ID of the entry function" },
                "target_id": { "type": "integer", "description": "Backward trace: symbol ID of the target function" },
                "max_states": { "type": "integer", "default": 20000, "description": "Maximum states to explore" },
                "max_steps": { "type": "integer", "default": 50000, "description": "Maximum transitions to process" },
                "max_depth": { "type": "integer", "default": 32, "description": "Maximum call stack depth (forward); caller hops for backward" },
                "max_loop_iter": { "type": "integer", "default": 2, "description": "Maximum iterations per loop" },
                "max_paths": { "type": "integer", "default": 1, "minimum": 1, "description": "Maximum number of distinct paths to return, richest first" }
            } }),
        ),
        tool(
            "codegraph_proof",
            "Check a graph-property claim against the indexed flow graph, optionally with a functional specification. Returns proved/refuted/unknown with evidence, counterexample and a completeness report; a spec result is reported separately and stays unknown until the solver phase. Claims use {kind, data}: GuardedReachability{entry_id,target_id,guard_ids}, NoUnauthorizedReach{entry_id,sensitive_ids,authorized_guard_ids}, Reachable{entry_id,target_id}, Unreachable{entry_id,target_id}, CallOrder{entry_id,target_id,required_order}, Spec{entry_id}. Optional replay_mode (off|policy|guided|auto) overrides the configured sandbox replay mode for this call only.",
            json!({ "type": "object", "properties": {
                "claim": {
                    "type": "object",
                    "oneOf": [
                        { "type": "object", "properties": { "kind": { "const": "GuardedReachability" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" }, "target_id": { "type": "integer" }, "guard_ids": { "type": "array", "items": { "type": "integer" } } }, "required": ["entry_id", "target_id", "guard_ids"] } }, "required": ["kind", "data"] },
                        { "type": "object", "properties": { "kind": { "const": "NoUnauthorizedReach" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" }, "sensitive_ids": { "type": "array", "items": { "type": "integer" } }, "authorized_guard_ids": { "type": "array", "items": { "type": "integer" } } }, "required": ["entry_id", "sensitive_ids", "authorized_guard_ids"] } }, "required": ["kind", "data"] },
                        { "type": "object", "properties": { "kind": { "const": "Reachable" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" }, "target_id": { "type": "integer" } }, "required": ["entry_id", "target_id"] } }, "required": ["kind", "data"] },
                        { "type": "object", "properties": { "kind": { "const": "Unreachable" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" }, "target_id": { "type": "integer" } }, "required": ["entry_id", "target_id"] } }, "required": ["kind", "data"] },
                        { "type": "object", "properties": { "kind": { "const": "CallOrder" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" }, "target_id": { "type": "integer" }, "required_order": { "type": "array", "items": { "type": "integer" } } }, "required": ["entry_id", "target_id", "required_order"] } }, "required": ["kind", "data"] },
                        { "type": "object", "properties": { "kind": { "const": "Spec" }, "data": { "type": "object", "properties": { "entry_id": { "type": "integer" } }, "required": ["entry_id"] } }, "required": ["kind", "data"] }
                    ]
                },
                "spec": {
                    "type": "object",
                    "description": "Optional functional specification: {params:[{name,sort}], pre:[expr], post:[expr], asserts:[{at,expr}], branch_conditions:[{at,expr}] (one per IF_TRUE and SWITCH_CASE chain position), loop_conditions:[{at,expr}] (one per LOOP with a matching LOOP_BACK), loops:[{at,invariant,decreases?,modified?,updates?}] (one per LOOP), calls:{name:{params,pre,post,effects,modifies,may_throw,throws}}, theories:[math|physics], defs:[{name,params,body}]}. Expressions use {kind,args}. A spec result carries coverage: one entry per required control-flow position with satisfied flag. [proof] theories/theory_defs in .codegraph/config.toml supply defaults; theory calls (kind=call with name and args) are macro-expanded before validation; [proof] theory_files adds .theory files with `def name(params) = expression` notation. Spec results are reported separately from the graph claim; without a solver they stay unknown."
                },
                "budget": { "type": "object", "properties": {
                    "max_states": { "type": "integer" },
                    "max_steps": { "type": "integer" },
                    "max_depth": { "type": "integer" },
                    "max_loop_iter": { "type": "integer" }
                }},
                "file": { "type": "string", "description": "File label used in evidence paths" },
                "replay_mode": {
                    "type": "string",
                    "enum": ["off", "policy", "guided", "auto"],
                    "description": "Sandbox replay mode for refuted spec outcomes (Phase 7b). Overrides [proof] replay_mode from .codegraph/config.toml for this call only. policy requires configured Rhai mocks ([sandbox] mock_dirs); guided synthesizes zero mocks for missing callees; auto = policy first, guided on mixed polarity. Absent = config value (default off = structural_only)."
                },
                "environment_models": {
                    "type": "array",
                    "description": "Abstract models for unresolved/external calls. Models are untrusted assumptions: a claim that depends on one returns unknown with the assumption listed.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "callee": { "type": "string", "description": "Callee name to match against unresolved call sites" },
                            "returns": { "type": "string", "description": "Opaque return predicate, e.g. result > 0 (not interpreted yet)" },
                            "may_throw": { "type": "boolean", "default": false },
                            "effects": { "type": "array", "items": { "type": "string" } },
                            "allowed_order": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["callee"]
                    }
                }
            }, "required": ["claim"] }),
        ),
        tool(
            "codegraph_mermaid",
            "Draw a Mermaid diagram (visualize flowchart or call graph) for a symbol. kind: flow (control flow), callers, callees or impact; depth applies to all but flow. Requires server flag --mermaid.",
            json!({ "type": "object", "properties": {
                "node": { "type": "integer", "description": "Symbol id to render." },
                "kind": { "type": "string", "enum": ["flow", "callers", "callees", "impact"], "default": "flow" },
                "depth": { "type": "integer", "default": 1, "description": "BFS hops for callers/callees/impact (ignored for flow)." }
            }, "required": ["node"] }),
        ),
        tool(
            "codegraph_search_flow",
            "Search functions by control-flow pattern, e.g. calls inside a loop (N+1 query) or throw handling. Pattern = comma-separated symbol ids, symbol names or markers: LOOP, IF_TRUE, IF_FALSE, BRANCH_END, RETURN, LOOP_BACK, SWITCH_CASE, SWITCH_END, BREAK, CONTINUE, THROW. Supports timeout_ms and resume.",
            json!({ "type": "object", "properties": {
                "pattern": { "type": "string" },
                "limit": { "type": "integer", "default": 20 },
                "offset": { "type": "integer", "default": 0 },
                "timeout_ms": { "type": "integer", "default": 20000, "description": "Soft time budget in ms; 0 = no limit. On timeout the tool errors with a resume id." },
                "resume": { "type": "string", "description": "Resume id from a previous timeout — retry the same call with this to continue where it stopped." }
            }, "required": ["pattern"] }),
        ),
        tool(
            "codegraph_context",
            "Gather context to understand a symbol, feature or topic in one call: search, callers, callees and optional source code. Natural starting point for explaining how something works. rerank=jev picks the closest symbol with probabilities, or no_match (opt-in config and token).",
            json!({ "type": "object", "properties": {
                "query": { "type": "string" },
                "depth": { "type": "integer", "default": 1 },
                "include_source": { "type": "boolean", "default": false },
                "limit": { "type": "integer", "default": 5 },
                "rerank": { "type": "string", "enum": ["none", "jev"], "default": "none", "description": "\"jev\" = semantic rerank via TypeSafe SystemOne (opt-in, fail-open)." }
            }, "required": ["query"] }),
        ),
        tool(
            "codegraph_references",
            "Find usages of a library or external API call by name substring: which functions use it, including unresolved third-party calls. Supports timeout_ms and resume.",
            json!({ "type": "object", "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer", "default": 10 },
                "offset": { "type": "integer", "default": 0 },
                "timeout_ms": { "type": "integer", "default": 20000, "description": "Soft time budget in ms; 0 = no limit. On timeout the tool errors with a resume id." },
                "resume": { "type": "string", "description": "Resume id from a previous timeout — retry the same call with this to continue where it stopped." }
            }, "required": ["query"] }),
        ),
        tool(
            "codegraph_graphcode_files",
            "List indexed source files and directory structure under a path prefix.",
            json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        ),
        tool(
            "codegraph_file_symbols",
            "Symbol map for one indexed file: every function/method/class with its line range, kind and signature. Use it instead of reading a whole file, then read only the symbol you need.",
            json!({ "type": "object", "properties": {
                "file": { "type": "string", "description": "Project-relative path, or an unambiguous suffix such as `search.rs`." },
                "limit": { "type": "integer", "default": 200, "description": "Max symbols to return (1-2000)." }
            }, "required": ["file"] }),
        ),
        tool(
            "codegraph_status",
            "Health overview: statistics for code, document and binary graphs, and which datasets exist (is the workspace indexed?). Includes code: {symbols, chains, edges, files, next_id}, doc: {documents, nodes}, binary: full BinStats.",
            json!({ "type": "object", "properties": {} }),
        ),
        // ── Admin tools (init / deinit / index) — thao tác trên session slot ──
        tool(
            "codegraph_init",
            "Initialize setup: bind this session to a workspace root (open project or repository), creating .codegraph/. Run first, before any query. Idempotent; a new path re-points the session. Quick by default (index=false).",
            json!({ "type": "object", "properties": {
                "path": { "type": "string", "description": "Absolute path of the workspace root to bind this session to." },
                "index": { "type": "boolean", "default": false },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "default": "medium", "description": "Default symbol detail for list-tool responses: minimal = id/name/kind/file/line (fewest tokens), medium = + signature, verbose = full Symbol (doc, annotations, ...). Per-call detail overrides this." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "default": "minimal", "description": "Output format for every response: minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted. Per-call format overrides this." }
            }, "required": ["path"] }),
        ),
        tool(
            "codegraph_deinit",
            "Close or unbind the current workspace session. Index files stay on disk. Queries are refused until initialized again.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "codegraph_index",
            "Build or refresh the code index (full re-index, rebuild stale data after code changes). Requires an initialized workspace.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "codegraph_config_effects",
            "Configure custom effect rules in .codegraph/config.toml [[effect_rules]]: classify what a call or macro does (effect: sql_query, http_call, panic) and/or which control-flow marker it acts as (try_start, catch_start, try_end, throw, if_true, if_false, branch_end, loop, break, return). op: list, add, remove (by index). add needs effect or marker; matcher exact|prefix|contains, first match wins; prefer exact or prefix. label only for throw, catch_start (omit = catch all), if_true. keep_call defaults true for throw, else false. Example: exact PG_TRY -> try_start. Applies to the current thread immediately, elsewhere after re-index.",
            json!({ "type": "object", "properties": {
                "op": { "type": "string", "enum": ["list", "add", "remove"] },
                "matcher": { "type": "string", "enum": ["contains", "prefix", "exact"] },
                "text": { "type": "string" },
                "effect": { "type": "string" },
                "marker": { "type": "string", "enum": ["try_start", "try_end", "catch_start", "throw", "if_true", "if_false", "branch_end", "break", "continue", "loop", "loop_back", "return"] },
                "label": { "type": "string", "description": "Exception type / branch label — only for marker = throw | catch_start | if_true." },
                "keep_call": { "type": "boolean", "description": "Keep the CallRecord (default true for throw, false for other markers)." },
                "index": { "type": "integer" }
            }, "required": ["op"] }),
        ),
        // ── Shared symbol search (code + binary datasets gộp trong một call) ──
        tool(
            "codegraph_search_symbol",
            "Search symbols by name: find a function, method, class, interface, enum, variable or file in the source code index and binary graph. match: contains (default), prefix, suffix, exact, semantic (fuzzy, approximate or forgotten spelling, vector embeddings), hybrid (contains + semantic). Filter by kind and source; paginate with offset/total or resume.",
            json!({ "type": "object", "properties": {
                "query": { "type": "string" },
                "source": { "type": "string", "enum": ["all", "code", "binary"], "default": "all", "description": "Which dataset(s) to search: 'all' = code index + binary graph, 'code' = code index only, 'binary' = binary graph only." },
                "kind": { "type": "string", "enum": ["function", "method", "class", "interface", "enum", "variable", "constant", "parameter", "field", "module", "file"] },
                "match": { "type": "string", "enum": ["contains", "prefix", "suffix", "exact", "semantic", "hybrid"], "default": "contains" },
                "limit": { "type": "integer", "default": 20 },
                "offset": { "type": "integer", "default": 0 },
                "resume": { "type": "string", "description": "Resume id from a previous timeout (or from a previous response with more pages) — retry the same call with this to continue where it stopped." },
                "timeout_ms": { "type": "integer", "default": 20000, "description": "Soft time budget in ms; 0 = no limit. On timeout the tool errors with a resume id." },
                "rerank": { "type": "string", "enum": ["none", "jev"], "default": "none", "description": "\"jev\" = rerank the top candidates with TypeSafe SystemOne and attach `match_score.probability` per hit plus `no_match`/`rerank` in the response. Opt-in (`[jev] enabled = true` + token env), fail-open. First page only (offset=0, no resume); binary rows keep their order." },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            }, "required": ["query"] }),
        ),
        // ── Class queries (codegraph_graphcode_class / codegraph_graphcode_list_types) ──
        tool(
            "codegraph_graphcode_class",
            "Inspect a class, interface or enum: its fields (properties, members) and methods.",
            json!({ "type": "object", "properties": {
                "class_name": { "type": "string" },
                "id": { "type": "integer" },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = embedded class symbol as a fixed-order positional array (default), medium = objects with default-valued fields omitted." }
            } }),
        ),
        tool(
            "codegraph_graphcode_list_types",
            "List all classes, interfaces or enums in the codebase (type inventory, data models). Paginated; supports timeout_ms and resume.",
            json!({ "type": "object", "properties": {
                "kind": { "type": "string", "enum": ["class", "interface", "enum"], "default": "class", "description": "Which type symbols to list: class, interface, or enum." },
                "limit": { "type": "integer", "default": 20 },
                "offset": { "type": "integer", "default": 0 },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." },
                "timeout_ms": { "type": "integer", "default": 20000, "description": "Soft time budget in ms; 0 = no limit. On timeout the tool errors with a resume id." },
                "resume": { "type": "string", "description": "Resume id from a previous timeout — retry the same call with this to continue where it stopped." }
            } }),
        ),
        tool(
            "codegraph_graphcode_function_scope",
            "Get a function's parameters (arguments) and local variables. For duplicate names pass id alone.",
            json!({ "type": "object", "properties": {
                "func_name": { "type": "string" },
                "id": { "type": "integer" },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = function/params/locals as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." }
            } }),
        ),
        // ── Annotation / call / dependency queries ──
        tool(
            "codegraph_graphcode_search_by_annotation",
            "Find symbols by annotation or decorator, e.g. @RestController, @GetMapping (REST API endpoints, routes), @Autowired (dependency injection), @Override. Case-insensitive substring. Supports timeout_ms and resume.",
            json!({ "type": "object", "properties": {
                "annotation": { "type": "string" },
                "kind": { "type": "string", "enum": ["function", "method", "class", "interface", "enum", "variable", "constant", "parameter", "field", "module", "file"] },
                "limit": { "type": "integer", "default": 20 },
                "offset": { "type": "integer", "default": 0 },
                "detail": { "type": "string", "enum": ["minimal", "medium", "verbose"], "description": "Symbol detail for this call (overrides session default): minimal = id/name/kind/file/line, medium = + signature, verbose = full Symbol." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "description": "Output format for this call (overrides session default): minimal = symbol items as fixed-order positional arrays (default), medium = objects with default-valued fields omitted." },
                "timeout_ms": { "type": "integer", "default": 20000, "description": "Soft time budget in ms; 0 = no limit. On timeout the tool errors with a resume id." },
                "resume": { "type": "string", "description": "Resume id from a previous timeout — retry the same call with this to continue where it stopped." }
            }, "required": ["annotation"] }),
        ),
        tool(
            "codegraph_graphcode_dependencies",
            "List project dependencies: internal modules and external libraries, packages and imports derived from call names, sorted by call-site count.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "codegraph_query_usage_report",
            "MCP tool usage telemetry: call counts, errors, answer bytes and estimated source reading avoided (token savings). reset=true clears.",
            json!({ "type": "object", "properties": {
                "limit": { "type": "integer", "default": 0 },
                "reset": { "type": "boolean", "default": false }
            } }),
        ),
        // ── Behavior sandbox (compile a flow to machine code + run with mocks) ──
        tool(
            "codegraph_graphcode_sandbox",
            "Run or test a function in a sandbox without real dependencies: JIT-compiles its flow and executes with Rhai mocks (stubs). Every mock-dispatched callee needs a mock (file or mocks), otherwise it fails with link failed. Returns return value, mock call order, branch decisions and missing_mocks.",
            json!({ "type": "object", "properties": {
                "node": { "type": "integer", "description": "Entry function symbol id (from codegraph_search_symbol / codegraph_flow)." },
                "name": { "type": "string", "description": "Entry function name (substring → first function match); used when node is omitted." },
                "args": { "type": "array", "items": { "type": "integer" }, "description": "Abstract i64 arguments passed to the entry function." },
                "mocks": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Callee name → Rhai mock body or full `fn` source." },
                "branch_policy": { "type": "string", "enum": ["if_true", "if_false"], "description": "Override config branch_policy (default from config.toml)." },
                "loop_cap": { "type": "integer", "description": "Override config loop_cap — max loop iterations, guarantees termination." }
            } }),
        ),
        // ── Diff draft (unified diff → graph impact, read-only) ──
        tool(
            "codegraph_graphcode_diff",
            "Review a unified diff, patch, git diff, pull request or merge request: which symbols and call sites are touched, surrounding control flow, and affected callers. Read-only dry run.",
            json!({ "type": "object", "properties": {
                "diff": { "type": "string", "description": "Unified diff text: `git diff` output, a .patch file content, or the diff from an MR. Supports multi-file diffs, added/removed/renamed files, and `\\ No newline at end of file`." }
            }, "required": ["diff"] }),
        ),
        tool(
            "codegraph_graphcode_diff_simulate",
            "Compare runtime behavior before and after a given diff or patch (regression check for a PR/MR): runs the sandbox on base_ref (default HEAD) and the current index, then compares mock calls and branch decisions. Needs a git repo. Models flow structure only, not arithmetic or guard text. Read-only.",
            json!({ "type": "object", "properties": {
                "diff": { "type": "string", "description": "Unified diff text (MR / patch / git diff)." },
                "entry": { "type": "string", "description": "Optional entry function name (substring). Default: first function affected by the diff." },
                "base_ref": { "type": "string", "description": "Git ref for the BEFORE state (default HEAD)." },
                "args": { "type": "array", "items": { "type": "integer" }, "description": "Abstract i64 arguments passed to the entry function." },
                "mocks": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Callee name → Rhai mock body/fn." },
                "branch_policy": { "type": "string", "enum": ["if_true", "if_false"], "description": "Override config branch_policy." },
                "loop_cap": { "type": "integer", "description": "Override config loop_cap." }
            }, "required": ["diff"] }),
        ),
        tool(
            "codegraph_graphcode_origin_simulate",
            "Check whether local uncommitted changes alter behavior: compare an entry function between a git ref or branch (default HEAD, e.g. origin/main) and the working tree in the sandbox. No diff needed. Entry is resolved by name. Models flow structure only, not arithmetic or guard text. Read-only.",
            json!({ "type": "object", "properties": {
                "entry": { "type": "string", "description": "Entry function name (substring → first function match in each index)." },
                "ref": { "type": "string", "description": "Git ref for the ORIGIN state (default HEAD). Example: origin/main." },
                "args": { "type": "array", "items": { "type": "integer" }, "description": "Abstract i64 arguments passed to the entry function." },
                "mocks": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Callee name → Rhai mock body/fn." },
                "branch_policy": { "type": "string", "enum": ["if_true", "if_false"], "description": "Override config branch_policy." },
                "loop_cap": { "type": "integer", "description": "Override config loop_cap." }
            }, "required": ["entry"] }),
        ),
        // ── Document tools (codegraph_graphdoc_*) ──
        tool(
            "codegraph_graphdoc_ingest",
            "Import a config/document file OR a directory of config files into the document graph. Supported formats: Terraform/HCL, YAML (Kubernetes), JSON, TOML, nginx, Markdown. For a directory, walks recursively and ingests all matching files; limit caps file count (default 500). format is ignored for directories.",
            json!({ "type": "object", "properties": {
                "path": { "type": "string", "description": "Path to the document file or directory." },
                "format": { "type": "string", "enum": ["hcl", "yaml", "json", "toml", "nginx", "markdown"], "description": "Override auto-detected format. Only used when path is a file. If omitted, format is inferred from file extension (.tf/.hcl → hcl, .yaml/.yml → yaml, .json → json, .toml → toml, .conf/.nginx → nginx, .md/.markdown → markdown)." },
                "limit": { "type": "integer", "default": 500, "description": "Max files to ingest when path is a directory. Ignored for a single file." }
            }, "required": ["path"] }),
        ),
        tool(
            "codegraph_graphdoc_search",
            "Search config documents by dotted key path (YAML/JSON/TOML field or setting name), e.g. spec.replicas. Returns node id, path, key, value.",
            json!({ "type": "object", "properties": {
                "pattern": { "type": "string", "description": "Dotted key path, e.g. `spec.replicas`. Only the last segments need to match at increasing depth." },
                "depth": { "type": "integer", "default": 1, "description": "Search depth (extra levels below the pattern where the chain may still match)." },
                "rerank": { "type": "string", "enum": ["none", "jev"], "default": "none", "description": "\"jev\" = rerank matches with TypeSafe SystemOne (KeyRegistry routing) and attach `match_score.probability`; response becomes `{results, no_match, rerank}`. Opt-in (`[jev] enabled = true` + token env), fail-open. Set `[jev] doc_include_values = true` to include node values in the option text (better picks, more tokens)." }
            }, "required": ["pattern"] }),
        ),
        tool(
            "codegraph_graphdoc_search_value",
            "Search config documents by value substring, case-insensitive: find an image, host, port, URL or env setting in Kubernetes or Terraform files.",
            json!({ "type": "object", "properties": {
                "query": { "type": "string", "description": "Value substring to search, e.g. `nginx`." },
                "limit": { "type": "integer", "default": 20, "description": "Max results." },
                "rerank": { "type": "string", "enum": ["none", "jev"], "default": "none", "description": "\"jev\" = rerank matches with TypeSafe SystemOne (KeyRegistry routing) and attach `match_score.probability`; response becomes `{results, no_match, rerank}`. Opt-in (`[jev] enabled = true` + token env), fail-open. Set `[jev] doc_include_values = true` to include node values in the option text (better picks, more tokens)." }
            }, "required": ["query"] }),
        ),
        tool(
            "codegraph_graphdoc_hydrate",
            "Read a document node's content by node_id: path, kind, key, value and children subtree. Limit with max_depth.",
            json!({ "type": "object", "properties": {
                "node_id": { "type": "integer", "description": "Node id to hydrate." },
                "max_depth": { "type": "integer", "description": "Max child levels to include (omit = unlimited). Use a small value (1-3) to keep payloads small on large documents." }
            }, "required": ["node_id"] }),
        ),
        tool(
            "codegraph_graphdoc_list",
            "List ingested documents: doc id, path, format, root node and node count.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "codegraph_graphdoc_remove",
            "Delete an ingested document and its nodes by doc_id.",
            json!({ "type": "object", "properties": {
                "doc_id": { "type": "integer", "description": "Doc id returned by codegraph_graphdoc_ingest / codegraph_graphdoc_list." }
            }, "required": ["doc_id"] }),
        ),
        tool(
            "codegraph_graphdoc_patterns",
            "Mine or list structural patterns across config documents. When refresh=true, discovers new patterns (mine); when refresh=false, lists existing patterns. Returns pattern entries with id, node count, document count, frequency, and kind chain.",
            json!({ "type": "object", "properties": {
                "refresh": { "type": "boolean", "default": false, "description": "If true, re-mine patterns; if false, list existing patterns." },
                "top_k": { "type": "integer", "default": 20, "description": "Max patterns to keep (used when refresh=true)." },
                "min_count": { "type": "integer", "default": 3, "description": "Min node occurrences for a pattern to be kept (used when refresh=true)." },
                "max_depth": { "type": "integer", "default": 4, "description": "Max kind-chain window length ending at the leaf (used when refresh=true)." }
            } }),
        ),
        tool(
            "codegraph_graphdoc_search_struct",
            "Search config documents by structural shape (kind chain), e.g. MAP, FIELD, NUMBER. Rare structures rank first (IDF).",
            json!({ "type": "object", "properties": {
                "pattern": { "type": "string", "description": "Comma-separated kind labels: MAP, ARRAY, FIELD, INDEX, STRING, NUMBER, BOOL, NULL, ROOT." },
                "depth": { "type": "integer", "default": 1, "description": "Search depth." },
                "limit": { "type": "integer", "default": 20, "description": "Max results." },
                "rerank": { "type": "string", "enum": ["none", "jev"], "default": "none", "description": "\"jev\" = rerank matches with TypeSafe SystemOne (KeyRegistry routing) and attach `match_score.probability`; response becomes `{results, no_match, rerank}`. Opt-in (`[jev] enabled = true` + token env), fail-open. Set `[jev] doc_include_values = true` to include node values in the option text (better picks, more tokens)." }
            }, "required": ["pattern"] }),
        ),
        // ── Binary tools (dataset riêng .codegraph/binary.sqlite — lazy SQL).
        // Search binary đã gộp vào codegraph_search_symbol (`source: "binary"`). ──
        tool(
            "codegraph_graphbin_list",
            "List binary symbols for reverse engineering compiled files (executable, ELF/PE, .so, DLL): entrypoints, exports, imports, JNI functions. Starting point for binary analysis.",
            json!({ "type": "object", "properties": {
                "flag": { "type": "string", "enum": ["entrypoint", "export", "import", "jni"], "description": "Filter by flag. Omit to list all symbols." },
                "kind": { "type": "string", "description": "Filter by symbol kind (Function, Method, Class, Module, Enum, Constant)." },
                "path": { "type": "string", "description": "Filter by binary file path." },
                "order": { "type": "string", "enum": ["name", "addr", "id"], "default": "name" },
                "offset": { "type": "integer", "default": 0 },
                "limit": { "type": "integer", "default": 50, "description": "Max rows per page." },
                "format": { "type": "string", "enum": ["minimal", "medium"], "default": "minimal", "description": "Output format: minimal = rows as fixed-order positional arrays [id, name, kind, addr, end_addr, path, flag, lib, signature] (default), medium = objects with default-valued fields omitted." }
            } }),
        ),
        tool(
            "codegraph_graphbin_addr",
            "Look up a binary symbol at a virtual memory address (disassembly, crash address), or list entrypoints when addr is omitted.",
            json!({ "type": "object", "properties": {
                "addr": { "type": "integer", "description": "Virtual address to look up (omit to list entrypoints)." },
                "path": { "type": "string", "description": "Binary path for entrypoint listing." },
                "limit": { "type": "integer", "default": 20 },
                "format": { "type": "string", "enum": ["minimal", "medium"], "default": "minimal", "description": "Output format: minimal = rows as fixed-order positional arrays [id, name, kind, addr, end_addr, path, flag, lib, signature] (default), medium = objects with default-valued fields omitted." }
            } }),
        ),
    ]
}

pub async fn dispatch_with_api(
    api: &GraphApi,
    root: &Utf8Path,
    session_detail: DetailLevel,
    session_format: OutputStyle,
    mermaid: bool,
    name: &str,
    args: Value,
) -> Result<String> {
    match name {
        "codegraph_mermaid" => {
            if !mermaid {
                return Err(Error::Invalid(
                    "Mermaid output is disabled. Start the MCP server with --mermaid to enable diagram rendering.".into(),
                ));
            }
            let node = args.get("node").and_then(|v| v.as_u64()).ok_or_else(|| {
                Error::Invalid("codegraph_mermaid requires `node` (symbol id)".into())
            })?;
            let kind_str = args.get("kind").and_then(|v| v.as_str()).unwrap_or("flow");
            let depth = args
                .get("depth")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as u32;
            let diagram = match kind_str {
                "callers" => codegraph_api::mermaid::callers_mermaid(api, node, depth).await,
                "callees" => codegraph_api::mermaid::callees_mermaid(api, node, depth).await,
                "impact" => codegraph_api::mermaid::impact_mermaid(api, node, depth).await,
                _ => {
                    let flow = api
                        .flow(node)
                        .await
                        .map_err(|e| Error::Invalid(e.to_string()))?;
                    Ok(codegraph_api::mermaid::control_flow(&flow))
                }
            }
            .map_err(|e| Error::Invalid(e.to_string()))?;
            emit_value(
                root.as_str(),
                json!({ "node": node, "kind": kind_str, "mermaid": diagram }),
            )
        }
        "codegraph_symbol" => {
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            if let Some(id) = args.get("id").and_then(|v| v.as_u64()) {
                let s = api.symbol_by_id(id).await;
                return match s {
                    Some(s) => emit_value(
                        root.as_str(),
                        symbol_json(root.as_str(), &s, detail, format),
                    ),
                    None => emit_value(root.as_str(), Value::Null),
                };
            }
            if let Some(name) = args.get("name").and_then(|v| v.as_str()) {
                let r = api.resolve(name, 0).await?;
                if r.ambiguous {
                    // Trùng tên — trả matches để LLM retry với symbol_id.
                    let matches: Vec<Value> = r
                        .matches
                        .iter()
                        .map(|s| symbol_json(root.as_str(), s, detail, format))
                        .collect();
                    return emit_value(
                        root.as_str(),
                        json!({
                            "ambiguous": true, "matches": matches, "hint": "Retry with id alone."
                        }),
                    );
                }
                return match r.symbol {
                    Some(s) => emit_value(
                        root.as_str(),
                        symbol_json(root.as_str(), &s, detail, format),
                    ),
                    None => emit_value(root.as_str(), Value::Null),
                };
            }
            Err(Error::Invalid("provide id or name".into()))
        }
        "codegraph_callers" => {
            let id = arg_u64(&args, "node")?;
            if let Some(out) =
                dispatch_binary_graph(root, name, &args, id, session_detail, session_format).await?
            {
                return Ok(out);
            }
            let depth = u32::try_from(args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1))
                .map_err(|_| Error::Invalid("depth exceeds u32 range".into()))?;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let out = api.callers_resumable(id, depth, resume, timeout_ms).await?;
            if out.timed_out {
                return Err(Error::Other(format!(
                    "codegraph_callers timed out after {}ms (collected {} callers). Retry with the same node/depth plus \"resume\": \"{}\" to continue.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            let hits = out.page;
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let out: Vec<Value> = hits
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(root.as_str(), Value::Array(out))
        }
        "codegraph_callees" => {
            let id = arg_u64(&args, "node")?;
            if let Some(out) =
                dispatch_binary_graph(root, name, &args, id, session_detail, session_format).await?
            {
                return Ok(out);
            }
            let hits = api.callees(id).await?;
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let out: Vec<Value> = hits
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(root.as_str(), Value::Array(out))
        }
        "codegraph_impact" => {
            let id = arg_u64(&args, "node")?;
            if let Some(out) =
                dispatch_binary_graph(root, name, &args, id, session_detail, session_format).await?
            {
                return Ok(out);
            }
            let depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(3) as u32;
            let hits = api.impact(id, depth).await?;
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let out: Vec<Value> = hits
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(root.as_str(), Value::Array(out))
        }
        "codegraph_flow" => {
            let id = arg_u64(&args, "node")?;
            if let Some(out) =
                dispatch_binary_graph(root, name, &args, id, session_detail, session_format).await?
            {
                return Ok(out);
            }
            let flow = api.flow(id).await?;
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            emit_value(
                root.as_str(),
                json!({
                    "symbol": symbol_json(root.as_str(), &flow.symbol, detail, format),
                    "chain": flow.chain,
                    "chain_desc": flow.chain_desc,
                    "calls": flow.calls,
                }),
            )
        }
        "codegraph_explore_flow" => {
            let entry_id = args.get("entry_id").and_then(|v| v.as_u64());
            let target_id = args.get("target_id").and_then(|v| v.as_u64());
            let backward = match (entry_id, target_id) {
                (Some(_), Some(_)) => {
                    return Err(Error::Invalid(
                        "codegraph_explore_flow takes either entry_id (forward) or target_id (backward), not both".into(),
                    ));
                }
                (None, None) => {
                    return Err(Error::Invalid(
                        "codegraph_explore_flow requires entry_id (forward) or target_id (backward)".into(),
                    ));
                }
                (Some(_), None) => false,
                (None, Some(_)) => true,
            };
            let max_states = args
                .get("max_states")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000) as usize;
            let max_steps = args
                .get("max_steps")
                .and_then(|v| v.as_u64())
                .unwrap_or(50000) as usize;
            let budget = ExplorationBudget {
                max_states,
                max_steps,
                max_depth: args
                    .get("max_depth")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(if backward { 5 } else { 32 }) as usize,
                max_loop_iter: args
                    .get("max_loop_iter")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(if backward { 1 } else { 2 })
                    as usize,
            };
            let max_paths = args
                .get("max_paths")
                .and_then(|v| v.as_u64())
                .unwrap_or(if backward { 50 } else { 1 }) as usize;
            let paths = if backward {
                api.explore_flow_to(target_id.expect("target id"), Some(budget), Some(max_paths))
                    .await?
            } else {
                api.explore_flow(entry_id.expect("entry id"), Some(budget), Some(max_paths))
                    .await?
            };
            emit_value(
                root.as_str(),
                json!({
                    "direction": if backward { "backward" } else { "forward" },
                    "paths": serde_json::to_value(&paths).unwrap_or(Value::Null),
                }),
            )
        }
        "codegraph_proof" => {
            let mut args = args.clone();
            // Provenance is assigned by the tool: MCP models are always LLM-inferred,
            // never caller-declared graph facts or user contracts.
            if let Some(models) = args
                .get_mut("environment_models")
                .and_then(|v| v.as_array_mut())
            {
                for model in models {
                    if let Some(obj) = model.as_object_mut() {
                        obj.insert("source".into(), Value::String("llmInferredModel".into()));
                    }
                }
            }
            // A spec supplied through the tool is model-authored, never a user
            // contract; force the provenance so Phase 6 can never `Proved` from it.
            if let Some(spec) = args.get_mut("spec").and_then(|v| v.as_object_mut()) {
                spec.insert("source".into(), Value::String("llmInferredModel".into()));
                if let Some(calls) = spec.get_mut("calls").and_then(|v| v.as_object_mut()) {
                    for summary in calls.values_mut() {
                        if let Some(obj) = summary.as_object_mut() {
                            obj.insert("source".into(), Value::String("llmInferredModel".into()));
                        }
                    }
                }
            }
            let settings = codegraph_extract::ExtractConfig::load(root)
                .proof_settings()
                .map_err(Error::Invalid)?;
            // `[proof] theories` only selects built-in sets; reject a name
            // that cannot resolve instead of silently ignoring it when the
            // call supplies its own `spec.theories`.
            let available: Vec<&str> = codegraph_proof::theory::builtin_sources()
                .iter()
                .map(|(name, _)| *name)
                .collect();
            if let Some(unknown) = settings
                .theories
                .iter()
                .find(|theory| !available.contains(&theory.as_str()))
            {
                return Err(Error::Invalid(format!(
                    "unknown theory {unknown:?} in [proof] theories; available built-in sets: {}",
                    available.join(", ")
                )));
            }
            // Per-call replay_mode overrides the configured [proof] mode for
            // this call only; absent means the config value applies.
            let replay_mode = match args.get("replay_mode") {
                None => settings.replay_mode,
                Some(value) => {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| Error::Invalid("replay_mode must be a string".into()))?;
                    codegraph_extract::ReplayMode::parse(raw).map_err(Error::Invalid)?
                }
            };
            let mut input: codegraph_proof::ProofInput = serde_json::from_value(args)
                .map_err(|e| Error::Invalid(format!("invalid proof input: {e}")))?;
            // Config supplies the default theory sets and user-authored
            // definitions; a spec may still override them per call.
            if let Some(spec) = input.spec.as_mut() {
                if spec.theories.is_empty() {
                    spec.theories = settings.theories.clone();
                }
                let mut defs = Vec::with_capacity(
                    settings.theory_defs.len() + settings.theory_files.len() + spec.defs.len(),
                );
                for value in &settings.theory_defs {
                    let definition: codegraph_proof::Definition = value
                        .clone()
                        .try_into()
                        .map_err(|e| Error::Invalid(format!("invalid [proof] theory_defs: {e}")))?;
                    defs.push(definition);
                }
                for path in &settings.theory_files {
                    let full = root.join(path);
                    let source = std::fs::read_to_string(full.as_std_path()).map_err(|e| {
                        Error::Invalid(format!("cannot read theory file {path}: {e}"))
                    })?;
                    let parsed = codegraph_proof::theory::parse_theory(&source).map_err(|e| {
                        Error::Invalid(format!("invalid theory file {path}: {}", e.message))
                    })?;
                    defs.extend(parsed);
                }
                defs.extend(spec.defs.iter().cloned());
                spec.defs = defs;
            }
            let selection = match settings.solver {
                codegraph_extract::ProofSolver::None => codegraph_proof::SolverSelection::None,
                codegraph_extract::ProofSolver::Z3 => codegraph_proof::SolverSelection::Z3,
            };
            let solver_config = codegraph_proof::SolverConfig {
                timeout_ms: Some(settings.timeout_ms),
                rlimit: Some(settings.rlimit),
            };
            let flow = api.flow(input.claim.entry_id()).await?;
            let mut output = codegraph_proof::ProofChecker::with_solver(selection, solver_config)
                .check_with_flow(&input, &flow)
                .map_err(|e| Error::Invalid(e.to_string()))?;
            // Phase 7b: sandbox-backed replay of refuted spec outcomes.
            if !replay_mode.is_off() {
                let file = input.file.clone().unwrap_or_default();
                let entry_id = input.claim.entry_id();
                let index = api.index().await;
                crate::proof_replay::apply_sandbox_replay(
                    &mut output,
                    &index,
                    root,
                    entry_id,
                    replay_mode,
                    &file,
                )
                .await;
            }
            emit_value(
                root.as_str(),
                serde_json::to_value(&output).unwrap_or(Value::Null),
            )
        }
        "codegraph_search_flow" => {
            let pattern = arg_str(&args, "pattern")?;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as u32;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let out = api
                .search_flow_pattern_resumable(
                    pattern,
                    Pagination { limit, offset },
                    resume,
                    timeout_ms,
                )
                .await?;
            if out.timed_out {
                return Err(Error::Other(format!(
                    "codegraph_search_flow timed out after {}ms (collected {} results so far). \
                     Retry the same call with the same arguments plus \"resume\": \"{}\" \
                     to continue the search from where it stopped.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            emit(root.as_str(), &out.page)
        }
        "codegraph_context" => {
            let req = ContextRequest {
                query: arg_str(&args, "query")?.to_string(),
                depth: args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1) as u32,
                include_source: args
                    .get("include_source")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                limit: args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5) as u32,
                format: Format::Json,
                strip_prefix: Some(root.as_str().to_string()),
                rerank: rerank_from_args(&args),
            };
            // `include_source` đọc qua `Source` trait (đường query), root lấy
            // từ session — không còn `std::fs` rải rác trong context builder.
            let src = codegraph_source::DiskSource::for_query(root.to_path_buf());
            Ok(api
                .context_markdown(&req, Some(&src as &dyn codegraph_source::Source))
                .await?)
        }
        "codegraph_references" => {
            let q = arg_str(&args, "query")?;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as u32;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let out = api
                .references_resumable(q, Pagination { limit, offset }, resume, timeout_ms)
                .await?;
            if out.timed_out {
                return Err(Error::Other(format!(
                    "codegraph_references timed out after {}ms (collected {} results so far). \
                     Retry the same call with the same arguments plus \"resume\": \"{}\" \
                     to continue the search from where it stopped.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            emit(root.as_str(), &out.page)
        }
        "codegraph_file_symbols" => {
            let file = arg_str(&args, "file")?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .clamp(1, 2000) as usize;
            let info = api.file_at(file).await;
            let mut syms = api.symbols_in_file(file, limit + 1).await;
            let truncated = syms.len() > limit;
            syms.truncate(limit);
            if info.is_none() && syms.is_empty() {
                return Err(Error::Other(format!(
                    "file not indexed: {file}. Use codegraph_graphcode_files to list indexed paths."
                )));
            }
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let symbols: Vec<Value> = syms
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(
                root.as_str(),
                json!({
                    "file": info.as_ref().map(|f| f.path.clone()).unwrap_or_else(|| file.to_string()),
                    "language": info.as_ref().map(|f| f.language.clone()),
                    "lines": info.as_ref().map(|f| f.lines),
                    "bytes": info.as_ref().map(|f| f.bytes),
                    "count": symbols.len(),
                    "truncated": truncated,
                    "symbols": symbols,
                }),
            )
        }
        "codegraph_graphcode_files" => {
            let prefix = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            // Index lưu path absolute; output relativize theo root. Filter khớp
            // CẢ prefix absolute (path gốc) lẫn prefix tương đối (path hiển thị).
            let files = api.files("").await;
            let files: Vec<_> = if prefix.is_empty() {
                files
            } else {
                files
                    .into_iter()
                    .filter(|f| {
                        f.path.starts_with(prefix)
                            || strip_root_prefix(&f.path, root.as_str()).starts_with(prefix)
                    })
                    .collect()
            };
            emit(root.as_str(), &files)
        }
        "codegraph_search_symbol" => {
            let q = arg_str(&args, "query")?;
            let source = args.get("source").and_then(|v| v.as_str()).unwrap_or("all");
            if !matches!(source, "all" | "code" | "binary") {
                return Err(Error::Invalid(format!(
                    "unknown source: {source:?} (expected all|code|binary)"
                )));
            }
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .and_then(SymbolKind::parse);
            let mode = args
                .get("match")
                .and_then(|v| v.as_str())
                .and_then(SymbolMatch::parse)
                .unwrap_or(SymbolMatch::Contains);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as u32;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let rerank = rerank_from_args(&args);
            if rerank == codegraph_context::Rerank::Jev && (offset > 0 || resume.is_some()) {
                return Err(Error::Invalid(
                    "codegraph_search_symbol: rerank=jev chỉ hỗ trợ trang đầu (offset=0, không `resume`). \
                     Bỏ `rerank` để lấy page tiếp, hoặc tăng `limit` để lấy đủ trong một lần."
                        .into(),
                ));
            }
            let code_out = if source == "binary" {
                // Chỉ binary — bỏ qua code index (tránh scan không cần).
                None
            } else {
                Some(
                    api.search_symbol_paged_resumable(
                        q,
                        kind,
                        mode,
                        Pagination { limit, offset },
                        resume.clone(),
                        timeout_ms,
                    )
                    .await?,
                )
            };
            if code_out.as_ref().is_some_and(|out| out.timed_out) {
                let out = code_out.as_ref().expect("checked above");
                return Err(Error::Other(format!(
                    "codegraph_search_symbol timed out after {}ms (collected {} symbols so far). \
                     Retry the same call with the same arguments plus \"resume\": \"{}\" \
                     to continue the search from where it stopped.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let mut no_match = false;
            let mut rerank_info: Option<Value> = None;
            let (results, total, code_resume, has_more): (Vec<Value>, usize, Option<String>, bool) =
                if rerank == codegraph_context::Rerank::Jev && source != "binary" {
                    // Rerank chỉ trên code index: thứ tự binary rows không đổi.
                    let out = api
                        .search_symbol_reranked(q, kind, mode, limit, timeout_ms, None)
                        .await?;
                    let mut rows = Vec::with_capacity(out.symbols.len());
                    for (sym, probability) in out.symbols {
                        let mut row = symbol_json(root.as_str(), &sym, detail, format);
                        if let (Some(p), Some(map)) = (probability, row.as_object_mut()) {
                            map.insert("match_score".into(), json!({ "probability": p }));
                        }
                        rows.push(row);
                    }
                    no_match = out.no_match;
                    rerank_info = out
                        .rerank
                        .map(|r| json!({ "used": r.used, "reason": r.reason }));
                    (rows, out.total, None, false)
                } else {
                    let total = code_out.as_ref().map_or(0, |out| out.total);
                    let code_resume = code_out.as_ref().and_then(|out| out.resume.clone());
                    let has_more = code_out
                        .as_ref()
                        .is_some_and(|out| offset as usize + out.page.len() < out.total);
                    let rows: Vec<Value> = code_out
                        .map(|out| {
                            out.page
                                .into_iter()
                                .map(|s| symbol_json(root.as_str(), &s, detail, format))
                                .collect()
                        })
                        .unwrap_or_default();
                    (rows, total, code_resume, has_more)
                };
            // Nhánh binary: `source: "all"|"binary"` — mở BinaryGraph lazy,
            // open fail (chưa có dataset) → bỏ phần binary khỏi response.
            // semantic/hybrid chỉ tồn tại ở code index — binary fallback contains.
            let binary = if source != "code" {
                let bin_mode = match mode {
                    SymbolMatch::Exact => codegraph_extract::NameMatch::Exact,
                    SymbolMatch::Prefix => codegraph_extract::NameMatch::Prefix,
                    SymbolMatch::Suffix => codegraph_extract::NameMatch::Suffix,
                    _ => codegraph_extract::NameMatch::Contains,
                };
                match codegraph_extract::BinaryGraph::open_from_config(root).await {
                    Ok(bin) => match bin
                        .search_name(q, bin_mode, kind, None, offset as u64, limit as u64)
                        .await
                    {
                        Ok(page) => {
                            let rows: Vec<Value> = page
                                .rows
                                .iter()
                                .map(|r| bin_row_json(root.as_str(), r, format))
                                .collect();
                            Some(json!({ "total": page.total, "rows": rows }))
                        }
                        Err(_) => None,
                    },
                    Err(_) => None,
                }
            } else {
                None
            };
            emit_value(
                root.as_str(),
                json!({
                    "results": results,
                    "total": total,
                    "limit": limit,
                    "offset": offset,
                    "has_more": has_more,
                    "resume": code_resume,
                    "binary": binary,
                    "no_match": no_match,
                    "rerank": rerank_info,
                }),
            )
        }
        "codegraph_graphcode_class" => {
            let target = resolve_target(
                api,
                &args,
                "id",
                "class_name",
                &[SymbolKind::Class, SymbolKind::Interface, SymbolKind::Enum],
            )
            .await?;
            match target {
                Target::Ambiguous(v) => emit_value(root.as_str(), v),
                Target::Symbol(sym) => match api.class_info(sym.id).await {
                    Some(info) => {
                        let detail = detail_from_args(&args, session_detail);
                        let format = format_from_args(&args, session_format);
                        emit_value(
                            root.as_str(),
                            json!({
                                "class": symbol_json(root.as_str(), &info.class, detail, format),
                                "fields": info.fields,
                                "methods": info.methods,
                            }),
                        )
                    }
                    None => Err(Error::Invalid(format!(
                        "symbol {:?} (id {}) is not a class/interface/enum",
                        sym.name, sym.id
                    ))),
                },
            }
        }
        "codegraph_graphcode_list_types" => {
            let kind_str = args.get("kind").and_then(|v| v.as_str()).unwrap_or("class");
            let kind = SymbolKind::parse(kind_str).ok_or_else(|| {
                Error::Invalid(format!(
                    "unknown kind: {kind_str:?} (expected class|interface|enum)"
                ))
            })?;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as u32;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let out = api
                .list_by_kind_resumable(kind, Pagination { limit, offset }, resume, timeout_ms)
                .await?;
            if out.timed_out {
                return Err(Error::Other(format!(
                    "codegraph_graphcode_list_types timed out after {}ms (collected {} symbols so far). \
                     Retry the same call with the same arguments plus \"resume\": \"{}\" \
                     to continue from where it stopped.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let results: Vec<Value> = out
                .page
                .into_iter()
                .map(|s| symbol_json(root.as_str(), &s, detail, format))
                .collect();
            emit_value(
                root.as_str(),
                json!({
                    "kind": kind_str,
                    "results": results,
                    "total": out.total,
                    "limit": limit,
                    "offset": offset,
                    "resume": out.resume,
                }),
            )
        }
        "codegraph_graphcode_function_scope" => {
            let target = resolve_target(api, &args, "id", "func_name", &[]).await?;
            match target {
                Target::Ambiguous(v) => emit_value(root.as_str(), v),
                Target::Symbol(sym) => match api.function_scope(sym.id).await {
                    Some(scope) => {
                        let detail = detail_from_args(&args, session_detail);
                        let format = format_from_args(&args, session_format);
                        let parameters: Vec<Value> = scope
                            .parameters
                            .iter()
                            .map(|s| symbol_json(root.as_str(), s, detail, format))
                            .collect();
                        let locals: Vec<Value> = scope
                            .locals
                            .iter()
                            .map(|s| symbol_json(root.as_str(), s, detail, format))
                            .collect();
                        emit_value(
                            root.as_str(),
                            json!({
                                "function": symbol_json(root.as_str(), &scope.function, detail, format),
                                "parameters": parameters,
                                "locals": locals,
                            }),
                        )
                    }
                    None => emit_value(
                        root.as_str(),
                        json!({
                            "function": sym.name,
                            "parameters": [],
                            "locals": [],
                            "total": 0,
                        }),
                    ),
                },
            }
        }
        "codegraph_graphcode_search_by_annotation" => {
            let annotation = arg_str(&args, "annotation")?;
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .and_then(SymbolKind::parse);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as u32;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let resume = args
                .get("resume")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(20000);
            let out = api
                .search_by_annotation_resumable(
                    annotation,
                    kind,
                    Pagination { limit, offset },
                    resume,
                    timeout_ms,
                )
                .await?;
            if out.timed_out {
                return Err(Error::Other(format!(
                    "codegraph_graphcode_search_by_annotation timed out after {}ms (collected {} symbols so far). \
                     Retry the same call with the same arguments plus \"resume\": \"{}\" \
                     to continue the search from where it stopped.",
                    timeout_ms,
                    out.progress,
                    out.resume.as_deref().unwrap_or("")
                )));
            }
            let detail = detail_from_args(&args, session_detail);
            let format = format_from_args(&args, session_format);
            let results: Vec<Value> = out
                .page
                .into_iter()
                .map(|s| symbol_json(root.as_str(), &s, detail, format))
                .collect();
            emit_value(
                root.as_str(),
                json!({
                    "annotation": annotation,
                    "kind": kind.map(|k| k.as_str()),
                    "results": results,
                    "total": out.total,
                    "offset": offset,
                    "resume": out.resume,
                }),
            )
        }
        "codegraph_graphcode_dependencies" => {
            let report = api.dependencies().await;
            emit(root.as_str(), &report)
        }
        _ => Err(Error::Invalid(format!("unknown tool: {name}"))),
    }
}

/// Kết quả resolve symbol theo `id` hoặc `name` cho các tool lấy target.
enum Target {
    /// Symbol khớp duy nhất.
    Symbol(Box<Symbol>),
    /// Trùng tên — payload JSON cho LLM retry với `id`.
    Ambiguous(Value),
}

/// Resolve target của tool: ưu tiên `id_key`, fallback `name_key`. Trùng tên →
/// `Target::Ambiguous` với toàn bộ matches (giống `codegraph_symbol`).
///
/// `prefer_kinds` khác rỗng: nếu trong matches có symbol thuộc các kind này
/// (VD: class tool muốn Class/Interface/Enum, không quan tâm constructor/field
/// trùng tên) thì chỉ xét riêng nhóm đó — tránh ambiguous giả do Java ctor hoặc
/// field cùng tên với class.
async fn resolve_target(
    api: &GraphApi,
    args: &Value,
    id_key: &str,
    name_key: &str,
    prefer_kinds: &[SymbolKind],
) -> Result<Target> {
    if let Some(id) = args.get(id_key).and_then(|v| v.as_u64()) {
        return match api.symbol_by_id(id).await {
            Some(s) => Ok(Target::Symbol(Box::new(s))),
            None => Err(Error::Invalid(format!("symbol id {id} not found"))),
        };
    }
    let name = args
        .get(name_key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        return Err(Error::Invalid(format!(
            "provide '{name_key}' or '{id_key}'"
        )));
    }
    let r = api.resolve(&name, 0).await?;
    if !prefer_kinds.is_empty() {
        let preferred: Vec<Symbol> = r
            .matches
            .iter()
            .filter(|s| prefer_kinds.contains(&s.kind))
            .cloned()
            .collect();
        if preferred.len() == 1 {
            return Ok(Target::Symbol(Box::new(preferred[0].clone())));
        }
        if preferred.len() > 1 {
            return Ok(Target::Ambiguous(json!({
                "ambiguous": true,
                "name": name,
                "matches": preferred,
                "hint": format!(
                    "Multiple symbols share this name. Retry with '{id_key}' ALONE (e.g. {{\"{id_key}\": <id>}}) to select the exact one."
                ),
            })));
        }
    }
    if r.ambiguous {
        return Ok(Target::Ambiguous(json!({
            "ambiguous": true,
            "name": name,
            "matches": r.matches,
            "hint": format!(
                "Multiple symbols share this name. Retry with '{id_key}' ALONE (e.g. {{\"{id_key}\": <id>}}) to select the exact one."
            ),
        })));
    }
    match r.symbol {
        Some(s) => Ok(Target::Symbol(Box::new(s))),
        None => Err(Error::Invalid(format!("symbol {name:?} not found"))),
    }
}

fn arg_str<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k)
        .and_then(|x| x.as_str())
        .ok_or_else(|| Error::Invalid(format!("missing string arg: {k}")))
}
/// `rerank` arg dùng chung cho context / symbol search / doc search.
pub(crate) fn rerank_from_args(args: &Value) -> codegraph_context::Rerank {
    args.get("rerank")
        .and_then(|v| v.as_str())
        .and_then(codegraph_context::Rerank::parse)
        .unwrap_or(codegraph_context::Rerank::None)
}

fn arg_u64(v: &Value, k: &str) -> Result<u64> {
    v.get(k)
        .and_then(|x| x.as_u64())
        .ok_or_else(|| Error::Invalid(format!("missing int arg: {k}")))
}

// ── Binary graph routing ──
// Symbol binary (id >= `[bingraph] bin_base`, mặc định 2e9) nằm trong dataset
// riêng `binary.sqlite` chứ không phải GraphIndex chính — `callees`/`callers`/
// `flow`/`impact` phải route sang `BinaryGraph`, không thì luôn rỗng.

/// Mở BinaryGraph nếu `id` thuộc dải binary; `None` khi id thường hoặc
/// `[bingraph]` không mở được (fallback query code index như cũ).
async fn binary_graph_for(root: &Utf8Path, id: u64) -> Option<codegraph_extract::BinaryGraph> {
    let bin_base = codegraph_extract::ExtractConfig::load(root).bin_base();
    if id < bin_base {
        return None;
    }
    codegraph_extract::BinaryGraph::open_from_config(root)
        .await
        .ok()
}

/// Xử lý callees/callers/impact/flow cho symbol binary — output shape giống hệt
/// nhánh code index. Trả `None` nếu tool không thuộc nhóm này (caller fallback).
async fn dispatch_binary_graph(
    root: &Utf8Path,
    name: &str,
    args: &Value,
    id: u64,
    session_detail: DetailLevel,
    session_format: OutputStyle,
) -> Result<Option<String>> {
    let Some(graph) = binary_graph_for(root, id).await else {
        return Ok(None);
    };
    if name == "codegraph_callers"
        && (args.get("resume").is_some() || args.get("timeout_ms").is_some())
    {
        return Err(Error::Invalid(
            "binary callers do not support timeout_ms/resume".into(),
        ));
    }
    let detail = detail_from_args(args, session_detail);
    let format = format_from_args(args, session_format);
    let out = match name {
        "codegraph_callees" => {
            let hits = graph.callees(id).await?;
            let arr: Vec<Value> = hits
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(root.as_str(), Value::Array(arr))?
        }
        "codegraph_callers" | "codegraph_impact" => {
            let depth = args
                .get(if name == "codegraph_impact" {
                    "max_depth"
                } else {
                    "depth"
                })
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as u32;
            let hits = graph.callers(id, depth).await?;
            let arr: Vec<Value> = hits
                .iter()
                .map(|s| symbol_json(root.as_str(), s, detail, format))
                .collect();
            emit_value(root.as_str(), Value::Array(arr))?
        }
        "codegraph_flow" => {
            let flow = graph.flow(id).await?;
            emit_value(
                root.as_str(),
                json!({
                    "symbol": symbol_json(root.as_str(), &flow.symbol, detail, format),
                    "chain": flow.chain,
                    "chain_desc": flow.chain_desc,
                    "calls": flow.calls,
                }),
            )?
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

// ── Symbol detail + path relativization ──
// List tools trả symbol theo `DetailLevel` của session (`codegraph_init
// {"detail": ...}`), ghi đè từng call bằng arg `detail`. Mọi response đi qua
// `emit_value`/`emit` để `file`/`path` relativize theo workspace root — LLM
// không cần thấy tiền tố absolute lặp lại trên từng dòng.

/// Detail level cho một tool: arg `detail` ghi đè session default.
pub(crate) fn detail_from_args(args: &Value, session: DetailLevel) -> DetailLevel {
    args.get("detail")
        .and_then(|v| v.as_str())
        .and_then(DetailLevel::parse)
        .unwrap_or(session)
}

/// Output style cho một tool: arg `format` ghi đè session default.
fn format_from_args(args: &Value, session: OutputStyle) -> OutputStyle {
    args.get("format")
        .and_then(|v| v.as_str())
        .and_then(OutputStyle::parse)
        .unwrap_or(session)
}

pub(crate) fn response_format_from_args(
    name: &str,
    args: &Value,
    session: OutputStyle,
) -> OutputStyle {
    if name == "codegraph_graphdoc_ingest" {
        args.get("output_format")
            .and_then(Value::as_str)
            .and_then(OutputStyle::parse)
            .unwrap_or(session)
    } else {
        format_from_args(args, session)
    }
}

/// Chung cho mọi response thành công, kể cả admin và các dataset phụ.
pub(crate) fn format_response(
    root: &str,
    text: &str,
    detail: DetailLevel,
    style: OutputStyle,
) -> Result<String> {
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return Ok(text.to_owned());
    };
    normalize_response(&mut value, root, detail, style);
    match style {
        OutputStyle::Minimal => serde_json::to_string(&value),
        OutputStyle::Medium => serde_json::to_string_pretty(&value),
    }
    .map_err(|e| Error::Invalid(e.to_string()))
}

fn normalize_response(value: &mut Value, root: &str, detail: DetailLevel, style: OutputStyle) {
    match value {
        Value::Object(map) => {
            let symbol_keys = [
                "id",
                "name",
                "kind",
                "scope",
                "scope_id",
                "type_ref",
                "type_name",
                "file",
                "line",
                "end_line",
                "signature",
                "doc",
                "annotations",
                "language",
                "impl_trait",
                "sig_key",
                "module_path",
            ];
            let symbol = ["id", "name", "kind", "file", "line"]
                .iter()
                .all(|key| map.contains_key(*key))
                && map.keys().all(|key| symbol_keys.contains(&key.as_str()));
            let member_keys = ["id", "name", "kind", "line", "signature"];
            if matches!(detail, DetailLevel::Minimal)
                && ["id", "name", "kind", "line"]
                    .iter()
                    .all(|key| map.contains_key(*key))
                && map.keys().all(|key| member_keys.contains(&key.as_str()))
            {
                map.remove("signature");
            }
            if symbol {
                let keys: &[&str] = match detail {
                    DetailLevel::Minimal => &["id", "name", "kind", "file", "line"],
                    DetailLevel::Medium => &["id", "name", "kind", "file", "line", "signature"],
                    DetailLevel::Verbose => &[
                        "id",
                        "name",
                        "kind",
                        "scope",
                        "scope_id",
                        "type_ref",
                        "type_name",
                        "file",
                        "line",
                        "end_line",
                        "signature",
                        "doc",
                        "annotations",
                        "language",
                    ],
                };
                if !matches!(detail, DetailLevel::Verbose) {
                    map.retain(|key, _| keys.contains(&key.as_str()));
                }
                if let Some(Value::String(path)) = map.get_mut("file") {
                    *path = strip_root_prefix(path, root).to_owned();
                }
                if matches!(style, OutputStyle::Minimal) {
                    *value = Value::Array(
                        keys.iter()
                            .map(|key| {
                                map.get(*key)
                                    // Detail medium: 0 nghĩa "absent" — cell null.
                                    .filter(|cell| {
                                        !matches!(detail, DetailLevel::Medium)
                                            || !ZERO_SENTINEL_KEYS.contains(key)
                                            || !cell.is_u64()
                                            || cell.as_u64() != Some(0)
                                    })
                                    .cloned()
                                    .unwrap_or(Value::Null)
                            })
                            .collect(),
                    );
                    return;
                }
            }
            for (key, child) in map.iter_mut() {
                // Giữ nguyên scalar document và annotation args.
                if key == "value" || key == "args" {
                    continue;
                }
                if PATH_KEYS.contains(&key.as_str()) {
                    if let Value::String(path) = child {
                        *path = strip_root_prefix(path, root).to_owned();
                    }
                }
                normalize_response(child, root, detail, style);
            }
            map.retain(|key, child| {
                key == "value" || key == "args" || !is_default_value(key, child)
            });
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                normalize_response(item, root, detail, style);
            }
            if matches!(style, OutputStyle::Minimal)
                && items.len() > 1
                && items.iter().all(Value::is_object)
            {
                let mut columns = std::collections::BTreeSet::new();
                for item in items.iter() {
                    columns.extend(item.as_object().unwrap().keys().cloned());
                }
                let columns: Vec<_> = columns.into_iter().collect();
                let rows: Vec<Vec<Value>> = items
                    .iter()
                    .map(|item| {
                        columns
                            .iter()
                            .map(|key| item.get(key).cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .collect();
                let table = json!({"columns": columns, "rows": rows});
                if serde_json::to_vec(&table).unwrap().len()
                    < serde_json::to_vec(items).unwrap().len()
                {
                    *value = table;
                }
            }
        }
        _ => {}
    }
}

/// Symbol JSON theo `detail` + `style`. `Minimal` (mặc định) → mảng vị trí cố
/// định (order được document trong docs/codegraph.md; file đã relativize
/// theo root — relativize_paths chỉ chạm object key, không chạm phần tử mảng);
/// `Medium` → object giữ key (field default bị lược trong formatter chung).
fn symbol_json(root: &str, s: &Symbol, detail: DetailLevel, style: OutputStyle) -> Value {
    match style {
        OutputStyle::Minimal if matches!(detail, DetailLevel::Minimal) => json!([
            s.id,
            s.name,
            s.kind.as_str(),
            strip_root_prefix(&s.file, root),
            s.line
        ]),
        OutputStyle::Minimal if matches!(detail, DetailLevel::Medium) => json!([
            s.id,
            s.name,
            s.kind.as_str(),
            strip_root_prefix(&s.file, root),
            s.line,
            s.signature
        ]),
        OutputStyle::Minimal => json!([
            s.id,
            s.name,
            s.kind.as_str(),
            s.scope.as_str(),
            s.scope_id,
            s.type_ref,
            s.type_name,
            strip_root_prefix(&s.file, root),
            s.line,
            s.end_line,
            s.signature,
            s.doc,
            s.annotations,
            s.language,
        ]),
        OutputStyle::Medium => match detail {
            DetailLevel::Minimal => json!({
                "id": s.id,
                "name": s.name,
                "kind": s.kind.as_str(),
                "file": s.file,
                "line": s.line,
            }),
            DetailLevel::Medium => json!({
                "id": s.id,
                "name": s.name,
                "kind": s.kind.as_str(),
                "file": s.file,
                "line": s.line,
                "signature": s.signature,
            }),
            DetailLevel::Verbose => serde_json::to_value(s).unwrap_or(Value::Null),
        },
    }
}

/// Binary symbol row JSON theo `style`. `Minimal` → mảng vị trí cố định
/// [id, name, kind, addr, end_addr, path, flag, lib, signature] (path đã
/// relativize); `Medium` → object (field default được lược trong `emit_value`).
fn bin_row_json(root: &str, r: &codegraph_extract::BinSymbolRow, style: OutputStyle) -> Value {
    match style {
        OutputStyle::Minimal => json!([
            r.id,
            r.name,
            r.kind,
            r.addr,
            r.end_addr,
            strip_root_prefix(&r.path, root),
            r.flag,
            r.lib,
            r.signature,
        ]),
        OutputStyle::Medium => json!({
            "id": r.id,
            "name": r.name,
            "kind": r.kind,
            "addr": r.addr,
            "end_addr": r.end_addr,
            "path": strip_root_prefix(&r.path, root),
            "flag": r.flag,
            "lib": r.lib,
            "signature": r.signature,
        }),
    }
}

/// Strip `root/` prefix khỏi một path — chỉ khi root là tiền tố theo boundary
/// (`root` + `/`), tránh cắt nhầm `/root2/...`. Giữ nguyên nếu không khớp.
pub(crate) fn strip_root_prefix<'a>(path: &'a str, root: &str) -> &'a str {
    if root.is_empty() {
        return path;
    }
    if let Some(rest) = path.strip_prefix(root) {
        if let Some(rest) = rest.strip_prefix('/') {
            return rest;
        }
    }
    path
}

/// Keys mang đường dẫn file trong response — relativize theo workspace root.
const PATH_KEYS: [&str; 3] = ["file", "path", "matched_path"];

/// Strip `root/` prefix khỏi mọi đường dẫn file trong cây JSON (in-place).
fn relativize_paths(v: &mut Value, root: &str) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if k == "value" || k == "args" {
                    continue;
                }
                if PATH_KEYS.contains(&k.as_str()) {
                    if let Some(s) = val.as_str() {
                        *val = Value::String(strip_root_prefix(s, root).to_string());
                    }
                }
                relativize_paths(val, root);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                relativize_paths(item, root);
            }
        }
        _ => {}
    }
}

/// Serialize payload JSON kèm relativize path theo root — mọi response tool
/// đi qua đây để `file`/`path` trả về tương đối so với workspace root.
fn emit_value(root: &str, v: Value) -> Result<String> {
    let mut v = v;
    relativize_paths(&mut v, root);
    serde_json::to_string(&v).map_err(|e| Error::Invalid(e.to_string()))
}

/// `emit_value` cho bất kỳ type serializable nào (chuyển qua `to_value`).
fn emit<T: Serialize>(root: &str, v: &T) -> Result<String> {
    let value = serde_json::to_value(v).map_err(|e| Error::Invalid(e.to_string()))?;
    emit_value(root, value)
}

/// Keys có `0` = "absent" (sentinel) — value 0 bị lược như default. Các số khác
/// (counts/totals như `total`, `symbols`, `lines`, ...) giữ nguyên 0 vì ý nghĩa.
const ZERO_SENTINEL_KEYS: [&str; 3] = ["scope_id", "type_ref", "end_line"];

/// Value có phải "default" cần lược không (Binance-style minimal):
/// null / false / "" / [] / {} — và số 0 cho sentinel keys.
fn is_default_value(key: &str, v: &Value) -> bool {
    match v {
        Value::Null => true,
        // `complete: false` is the signal that exploration was capped, so this
        // key stays in the payload in both states. Proof completeness uses
        // `fully_explored` / `budget_exhausted` for the same reason.
        Value::Bool(b) => !*b && !matches!(key, "complete" | "fully_explored" | "budget_exhausted"),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        Value::Number(n) => ZERO_SENTINEL_KEYS.contains(&key) && n.as_f64() == Some(0.0),
    }
}

// ── Document tool dispatch ──

pub async fn dispatch_doc_ingest(
    doc_graph: Arc<crate::SharedDocGraph>,
    path: &str,
    format: Option<String>,
    limit: Option<usize>,
) -> Result<String> {
    let meta = std::fs::metadata(path).map_err(|e| Error::Other(e.to_string()))?;
    if meta.is_file() {
        if format.is_none() {
            // fine, will be auto-detected
        } else if format.as_deref() == Some("nginx") || format.as_deref() == Some("markdown") {
            // these are valid file formats
        }
        let inserted = doc_graph
            .graph()
            .await
            .write()
            .await
            .ingest_file(path, format.as_deref())
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        emit_value("", json!({"path": path, "doc_id": inserted}))
    } else if meta.is_dir() {
        if format.is_some() {
            return Err(Error::Invalid(
                "format parameter is only valid for a single file, not a directory".into(),
            ));
        }
        let limit = limit.unwrap_or(500);
        dispatch_doc_ingest_dir(doc_graph, path, limit).await
    } else {
        Err(Error::Invalid("path is not a file or directory".into()))
    }
}

pub async fn dispatch_doc_search(
    doc_graph: Arc<crate::SharedDocGraph>,
    pattern: &str,
    depth: usize,
    rerank: Rerank,
) -> Result<String> {
    let graph = doc_graph.graph().await;
    let graph = graph.read().await;
    // Pattern "spec.replicas" → [root, FIELD(spec), FIELD(replicas)].
    // Chain radix luôn bắt đầu từ root nên pattern phải là full path;
    // không match → fallback quét key (exact chứa) rồi fuzzy. Segment có
    // tiền tố `~` (vd `spec.~replcas`) bỏ qua full-path, vào fuzzy trực tiếp.
    let mut tokens = vec![DocToken::root()];
    let mut unknown_seg = false;
    let mut fuzzy_seg: Option<String> = None;
    for seg in pattern.split('.') {
        if let Some(fz) = seg.strip_prefix('~') {
            fuzzy_seg = Some(fz.to_string());
            break;
        }
        match graph.intern_id(seg) {
            Some(id) => tokens.push(DocToken::field(id)),
            None => {
                unknown_seg = true;
                break;
            }
        }
    }
    // depth = số tầng thừa BÊN DƯỚI pattern; radix filter theo tổng chiều dài
    // key nên phải cộng với độ dài pattern (depth=1 cho phép 1 segment kế tiếp).
    let ids = if !unknown_seg && fuzzy_seg.is_none() {
        // Trie trả nhanh node đại diện; scan bổ sung ĐỦ node trùng path ở
        // các doc khác (radix leaf chỉ giữ 1 record/chain).
        let mut ids = graph
            .search_path(&tokens, Some(tokens.len() - 1 + depth))
            .await
            .unwrap_or_default();
        ids.extend(graph.search_path_scan(&tokens, 100));
        ids.sort_unstable();
        ids.dedup();
        ids
    } else {
        Vec::new()
    };
    if ids.is_empty() {
        let last = fuzzy_seg
            .clone()
            .unwrap_or_else(|| pattern.rsplit('.').next().unwrap_or(pattern).to_string());
        let exact = graph.search_key_substring(&last, 100);
        if !exact.is_empty() {
            let results: Vec<Value> = exact
                .iter()
                .map(|n| {
                    json!({
                        "id": n.id,
                        "doc": n.doc,
                        "key": n.key,
                        "kind": format!("{:?}", n.kind),
                        "value": n.value,
                    })
                })
                .collect();
            return emit_doc_rows(pattern, results, 100, rerank).await;
        }
        let hits = graph.search_key_fuzzy(&last, 50);
        if hits.is_empty() {
            return Ok(format!(
                "no nodes matched — key `{last}` not seen in any ingested document"
            ));
        }
        let results: Vec<Value> = hits
            .iter()
            .map(|h| {
                json!({
                    "id": h.node.id,
                    "doc": h.node.doc,
                    "key": h.matched_key,
                    "matched_key": h.matched_key,
                    "score": (h.score * 1000.0).round() / 1000.0,
                    "kind": format!("{:?}", h.node.kind),
                    "value": h.node.value,
                })
            })
            .collect();
        return emit_doc_rows(pattern, results, 50, rerank).await;
    }
    let mut results = Vec::new();
    for id in ids.iter().take(100) {
        if let Some(payload) = graph.hydrate_depth(*id, Some(1)).await {
            results.push(json!({
                "id": payload.id,
                "doc": payload.doc,
                "path": payload.path,
                "key": payload.key,
                "index": payload.index,
                "kind": format!("{:?}", payload.kind),
                "value": payload.value,
            }));
        }
    }
    emit_doc_rows(pattern, results, 100, rerank).await
}

/// Search node theo kind chain cấu trúc (vd "MAP, FIELD, NUMBER") — kết quả
/// rank theo IDF: node thuộc cấu trúc hiếm (ít document chứa) lên trước,
/// cấu trúc nền (xuất hiện ở ~mọi document) xuống cuối.
pub async fn dispatch_doc_search_struct(
    doc_graph: Arc<crate::SharedDocGraph>,
    pattern: &str,
    depth: usize,
    limit: usize,
    rerank: Rerank,
) -> Result<String> {
    let graph = doc_graph.graph().await;
    let graph = graph.read().await;
    let tokens: Vec<DocToken> = pattern
        .split(',')
        .filter_map(|s| {
            let s = s.trim();
            (!s.is_empty()).then(|| codegraph_docs::parse_kind_label(s))
        })
        .collect();
    if tokens.is_empty() {
        return Ok("empty pattern — expected kind labels like `MAP, FIELD, NUMBER`".to_string());
    }
    let _ = depth; // search_kind_chain match suffix window — depth không áp dụng
    let ids = graph.search_kind_chain(&tokens, None);
    if ids.is_empty() {
        return Ok("no nodes matched this structural pattern".to_string());
    }
    let total_docs = graph.list_docs().len();
    let mut rows: Vec<(f64, Value)> = Vec::new();
    for id in ids.iter().take(limit * 5) {
        let Some(payload) = graph.hydrate_depth(*id, Some(1)).await else {
            continue;
        };
        let uniq = graph.pattern_uniqueness(*id, total_docs);
        rows.push((
            uniq,
            json!({
                "id": payload.id,
                "doc": payload.doc,
                "path": payload.path,
                "key": payload.key,
                "kind": format!("{:?}", payload.kind),
                "value": payload.value,
                "idf": (uniq * 1000.0).round() / 1000.0,
            }),
        ));
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let results: Vec<Value> = rows.into_iter().map(|(_, v)| v).collect();
    emit_doc_rows(pattern, results, limit, rerank).await
}

/// Mine structural patterns — đếm kind chain trên mọi node lá scalar, cấp
/// pattern id (P#) ổn định, index vào pattern trie. Kết quả sort theo
/// doc_freq tăng dần: pattern đặc trưng (hiếm) lên đầu, nền (~1.0) cuối.
pub async fn dispatch_doc_mine_patterns(
    doc_graph: Arc<crate::SharedDocGraph>,
    top_k: usize,
    min_count: usize,
    max_depth: usize,
) -> Result<String> {
    let mined = doc_graph
        .graph()
        .await
        .write()
        .await
        .mine_patterns(top_k, min_count, max_depth)
        .await
        .map_err(|e| Error::Other(e.to_string()))?;
    emit_value("", serde_json::to_value(&mined).unwrap_or(Value::Null))
}

pub async fn dispatch_doc_list_patterns(doc_graph: Arc<crate::SharedDocGraph>) -> Result<String> {
    let graph = doc_graph.graph().await;
    let graph = graph.read().await;
    let entries = graph.list_patterns();
    emit_value("", serde_json::to_value(&entries).unwrap_or(Value::Null))
}

pub async fn dispatch_doc_search_value(
    doc_graph: Arc<crate::SharedDocGraph>,
    query: &str,
    limit: usize,
    rerank: Rerank,
) -> Result<String> {
    let graph = doc_graph.graph().await;
    let graph = graph.read().await;
    // Rerank cần pool rộng hơn `limit` để model có lựa chọn; cap
    // `[jev] max_candidates` áp sau trong `rerank_doc_rows`.
    let fetch = if rerank == Rerank::Jev {
        limit.saturating_mul(4).max(limit)
    } else {
        limit
    };
    let hits = graph.search_value_substring(query, fetch);
    if hits.is_empty() {
        return Ok(format!("no scalar values matched `{query}`"));
    }
    let results: Vec<Value> = hits
        .iter()
        .map(|n| {
            json!({
                "id": n.id,
                "doc": n.doc,
                "key": n.key,
                "kind": format!("{:?}", n.kind),
                "value": n.value,
            })
        })
        .collect();
    emit_doc_rows(query, results, limit, rerank).await
}

/// Pool tối thiểu để gọi Jev cho doc search — dưới ngưỡng này model không có
/// gì để chọn mà request vẫn tốn token.
const DOC_MIN_POOL: usize = 3;

/// Kết quả rerank một lô doc row.
struct DocRerank {
    rows: Vec<Value>,
    no_match: bool,
    /// Khối `rerank` trả cho client (`used`/`reason`).
    info: Value,
}

/// Rút text từ `value` của doc node — `Scalar` serialize thành
/// `{"String": "..."}` / `{"Number": 3.0}` nên phải bóc lớp ngoài.
fn scalar_text(v: &Value) -> Option<String> {
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Object(m) => match m.iter().next()? {
            (k, inner) if k == "String" => inner.as_str()?.to_string(),
            (k, inner) if k == "Number" || k == "Bool" => inner.to_string(),
            _ => return None,
        },
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// Dựng `Candidate` từ một row JSON của doc search.
fn doc_candidate(row: &Value, cfg: &codegraph_core::JevConfig) -> Option<Candidate> {
    let id = row.get("id")?.as_u64()?;
    let key_path = row
        .get("path")
        .or_else(|| row.get("key"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let doc_path = row.get("doc").and_then(Value::as_str).unwrap_or("");
    let kind = row.get("kind").and_then(Value::as_str).unwrap_or("node");
    let value = row.get("value").and_then(scalar_text);
    Some(Candidate::doc(
        id,
        key_path,
        doc_path,
        kind,
        value.as_deref(),
        cfg,
    ))
}

/// Áp kết quả rerank lên rows: sắp theo xác suất, cắt `limit`, gắn
/// `match_score`. Fail-open khi `outcome.used = false`.
fn apply_doc_outcome(
    outcome: RankOutcome,
    rows: Vec<(Candidate, Value)>,
    limit: usize,
) -> DocRerank {
    let info = serde_json::to_value(outcome.info()).unwrap_or(Value::Null);
    if !outcome.used {
        return DocRerank {
            rows: rows.into_iter().take(limit).map(|(_, v)| v).collect(),
            no_match: false,
            info,
        };
    }
    if outcome.no_match {
        return DocRerank {
            rows: Vec::new(),
            no_match: true,
            info,
        };
    }
    let by_id: std::collections::HashMap<u64, Value> =
        rows.into_iter().map(|(c, v)| (c.id, v)).collect();
    let mut out = Vec::new();
    for (id, p) in &outcome.ranking {
        if out.len() >= limit {
            break;
        }
        let Some(row) = by_id.get(id) else { continue };
        let mut row = row.clone();
        if let Some(map) = row.as_object_mut() {
            map.insert("match_score".into(), json!({ "probability": p }));
        }
        out.push(row);
    }
    DocRerank {
        rows: out,
        no_match: false,
        info,
    }
}

/// Rerank một lô doc row bằng Jev (fail-open).
async fn rerank_doc_rows(query: &str, rows: Vec<Value>, limit: usize) -> DocRerank {
    let cfg = codegraph_core::jev_config();
    let pool: Vec<(Candidate, Value)> = rows
        .into_iter()
        .filter_map(|row| doc_candidate(&row, cfg).map(|c| (c, row)))
        .take(cfg.max_candidates)
        .collect();
    if pool.len() < DOC_MIN_POOL {
        let n = pool.len();
        return DocRerank {
            rows: pool.into_iter().take(limit).map(|(_, v)| v).collect(),
            no_match: false,
            info: json!({
                "used": false,
                "reason": format!("chỉ có {n} candidate (< {DOC_MIN_POOL}) — không gọi Jev"),
            }),
        };
    }
    let candidates: Vec<Candidate> = pool.iter().map(|(c, _)| c.clone()).collect();
    let outcome = codegraph_context::rank(query, cfg.repo.as_deref(), &candidates, cfg, None).await;
    apply_doc_outcome(outcome, pool, limit)
}

/// Emit rows doc search, có rerank khi `rerank = jev`.
///
/// `rerank = none` giữ nguyên shape cũ (JSON array). Bật `jev` thì bọc thành
/// `{"results": [...], "no_match": ..., "rerank": ...}` để client thấy được
/// vì sao thứ tự đổi (hoặc vì sao Jev bị bỏ qua).
async fn emit_doc_rows(
    query: &str,
    rows: Vec<Value>,
    limit: usize,
    rerank: Rerank,
) -> Result<String> {
    if rerank != Rerank::Jev {
        // Giữ đúng shape cũ: array, cắt theo `limit` của tool.
        return emit_value("", Value::Array(rows.into_iter().take(limit).collect()));
    }
    let out = rerank_doc_rows(query, rows, limit).await;
    emit_value(
        "",
        json!({
            "results": out.rows,
            "no_match": out.no_match,
            "rerank": out.info,
        }),
    )
}

pub async fn dispatch_doc_hydrate(
    doc_graph: Arc<crate::SharedDocGraph>,
    node_id: u64,
    max_depth: Option<usize>,
) -> Result<String> {
    let payload = doc_graph
        .graph()
        .await
        .read()
        .await
        .hydrate_depth(node_id, max_depth)
        .await;
    match payload {
        Some(p) => {
            let json = emit_value("", serde_json::to_value(&p).unwrap_or(Value::Null))?;
            Ok(json)
        }
        None => Ok(format!("node {node_id} not found")),
    }
}

pub async fn dispatch_doc_list(doc_graph: Arc<crate::SharedDocGraph>) -> Result<String> {
    let graph = doc_graph.graph().await;
    let graph = graph.read().await;
    let infos = graph.list_docs();
    emit_value("", serde_json::to_value(&infos).unwrap_or(Value::Null))
}

/// Ingest hàng loạt mọi file document (theo extension) trong thư mục
/// `path` (đệ quy). `limit` chặn số file — tránh nghẹn graph khi trỏ vào
/// repo lớn; trả về tổng kết.
const EXTS: [&str; 10] = [
    "yaml", "yml", "json", "toml", "tf", "hcl", "md", "markdown", "conf", "nginx",
];

pub async fn dispatch_doc_ingest_dir(
    doc_graph: Arc<crate::SharedDocGraph>,
    path: &str,
    limit: usize,
) -> Result<String> {
    let mut files = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(path)];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| EXTS.contains(&ext.to_ascii_lowercase().as_str()))
            {
                files.push(p);
            }
        }
    }
    files.sort();
    if files.len() > limit {
        files.truncate(limit);
    }
    let total = files.len();
    let mut ingested = 0usize;
    let mut failed = Vec::new();
    for f in &files {
        let Some(p) = f.to_str() else { continue };
        match doc_graph
            .graph()
            .await
            .write()
            .await
            .ingest_file(p, None)
            .await
        {
            Ok(_) => ingested += 1,
            Err(e) => failed.push(format!("{}: {e}", f.display())),
        }
    }
    let mut summary = json!({ "requested": total, "ingested": ingested, "failed": failed.len() });
    if !failed.is_empty() {
        summary["errors"] = json!(failed.iter().take(10).collect::<Vec<_>>());
    }
    emit_value("", summary)
}

/// codegraph_config_effects: đọc/ghi `[[effect_rules]]` cho root hiện tại.
pub fn dispatch_config_effects(
    root: &camino::Utf8Path,
    args: &serde_json::Value,
) -> codegraph_core::Result<String> {
    use codegraph_extract::config;
    let op = args
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| codegraph_core::Error::Invalid("op is required".into()))?;
    match op {
        "list" => {
            let rules = config::list_effect_rules(root);
            if rules.is_empty() {
                return Ok("No effect rules configured.".into());
            }
            let lines: Vec<String> = rules
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let eff = if r.effect.is_empty() {
                        String::new()
                    } else {
                        format!(" effect={}", r.effect)
                    };
                    let mk = if r.marker.is_empty() {
                        String::new()
                    } else {
                        format!(" marker={}", r.marker)
                    };
                    let label = if r.label.is_empty() {
                        String::new()
                    } else {
                        format!(" label={:?}", r.label)
                    };
                    let keep = if r.keep_call.is_empty() {
                        String::new()
                    } else {
                        format!(" keep_call={}", r.keep_call)
                    };
                    format!(
                        "[{i}] {} {:?} →{}{}{}{}",
                        r.matcher, r.text, eff, mk, label, keep
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        "add" => {
            let matcher = args.get("matcher").and_then(|v| v.as_str()).unwrap_or("");
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let effect = args.get("effect").and_then(|v| v.as_str());
            let marker = args.get("marker").and_then(|v| v.as_str());
            let label = args.get("label").and_then(|v| v.as_str());
            let keep_call = args.get("keep_call").and_then(|v| v.as_bool());
            config::add_effect_rule(
                root,
                config::NewEffectRule {
                    matcher,
                    text,
                    effect,
                    marker,
                    label,
                    keep_call,
                },
            )
            .map_err(codegraph_core::Error::Invalid)?;
            let eff = effect.map_or("".to_string(), |e| format!(" effect={e}"));
            let mk = marker.map_or("".to_string(), |m| format!(" marker={m}"));
            Ok(format!(
                "Added effect rule: {matcher} {text:?}→{}{}. Applies from the next codegraph_index.",
                eff, mk
            ))
        }
        "remove" => {
            let idx =
                args.get("index").and_then(|v| v.as_u64()).ok_or_else(|| {
                    codegraph_core::Error::Invalid("remove requires `index`".into())
                })? as usize;
            match config::remove_effect_rule(root, idx) {
                Ok(true) => Ok(format!("Removed effect rule [{idx}].")),
                Ok(false) => Ok(format!("No rule at index {idx}.")),
                Err(e) => Err(codegraph_core::Error::Invalid(e)),
            }
        }
        other => Err(codegraph_core::Error::Invalid(format!(
            "unknown op {other:?} — list|add|remove"
        ))),
    }
}

pub async fn dispatch_doc_remove(
    doc_graph: Arc<crate::SharedDocGraph>,
    doc_id: u64,
) -> Result<String> {
    doc_graph
        .graph()
        .await
        .write()
        .await
        .remove_document(doc_id)
        .await
        .map_err(|e| Error::Other(e.to_string()))?;
    emit_value("", json!({"removed": doc_id}))
}

// ── Binary tool dispatch ──
// Dataset riêng `.codegraph/binary.sqlite` — query lazy trên SQL index, không
// đụng GraphIndex (code search). Sync rusqlite: open O(1) + query có LIMIT.

fn parse_bin_kind(s: &str) -> Option<SymbolKind> {
    match s.to_ascii_lowercase().as_str() {
        "function" => Some(SymbolKind::Function),
        "method" => Some(SymbolKind::Method),
        "class" => Some(SymbolKind::Class),
        "interface" => Some(SymbolKind::Interface),
        "enum" => Some(SymbolKind::Enum),
        "variable" => Some(SymbolKind::Variable),
        "constant" => Some(SymbolKind::Constant),
        "parameter" => Some(SymbolKind::Parameter),
        "field" => Some(SymbolKind::Field),
        "module" => Some(SymbolKind::Module),
        "file" => Some(SymbolKind::File),
        _ => None,
    }
}

pub async fn dispatch_binary(
    root: &Utf8Path,
    name: &str,
    args: Value,
    session_format: OutputStyle,
) -> Result<String> {
    let graph = codegraph_extract::BinaryGraph::open_from_config(root)
        .await
        .map_err(|e| Error::Other(e.to_string()))?;
    let format = format_from_args(&args, session_format);
    match name {
        "codegraph_graphbin_list" => {
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .and_then(parse_bin_kind);
            let flag = args
                .get("flag")
                .and_then(|v| v.as_str())
                .and_then(codegraph_extract::BinFlag::parse);
            let path = args.get("path").and_then(|v| v.as_str());
            let order = match args.get("order").and_then(|v| v.as_str()) {
                Some("addr") => codegraph_extract::ListOrder::Addr,
                Some("id") => codegraph_extract::ListOrder::Id,
                _ => codegraph_extract::ListOrder::Name,
            };
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(50)
                .min(500);
            let page = graph
                .list(kind, flag, path, order, offset, limit)
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
            let rows: Vec<Value> = page
                .rows
                .iter()
                .map(|r| bin_row_json(root.as_str(), r, format))
                .collect();
            emit_value(root.as_str(), json!({ "total": page.total, "rows": rows }))
        }
        "codegraph_graphbin_addr" => {
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .min(500);
            let path = args.get("path").and_then(|v| v.as_str());
            if let Some(addr) = args.get("addr").and_then(|v| v.as_u64()) {
                let rows = graph
                    .by_addr(addr, limit)
                    .await
                    .map_err(|e| Error::Other(e.to_string()))?;
                let rows: Vec<Value> = rows
                    .iter()
                    .map(|r| bin_row_json(root.as_str(), r, format))
                    .collect();
                emit_value(root.as_str(), Value::Array(rows))
            } else {
                let eps = graph
                    .entrypoints(path, limit)
                    .await
                    .map_err(|e| Error::Other(e.to_string()))?;
                let list: Vec<_> = eps
                    .iter()
                    .map(|(p, n)| json!({ "path": p, "name": n }))
                    .collect();
                emit_value(root.as_str(), Value::Array(list))
            }
        }
        _ => Err(Error::Invalid(format!("unknown binary tool: {name}"))),
    }
}
