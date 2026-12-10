//! MCP server on the `rmcp` SDK.
//!
//! Server start lên rồi **quản lý theo session**: với transport stdio mỗi tiến
//! trình host đúng **1 session slot** — agent gọi `codegraph_init {"path": ...}`
//! để bind session vào workspace root, `codegraph_deinit` để nhả. Mọi tool khác
//! chạy qua session (chưa bind/init → refuse). `--path` lúc khởi động là
//! pre-seed, không bắt buộc.
//!
//! Hai transport module: [`stdio`] (luồng chính, 1 process = 1 session cố định)
//! và [`http`] (Streamable HTTP — rmcp cấp một `CodegraphServer` riêng per
//! `mcp-session-id`, mỗi phiên bind root riêng).

mod docgraph;
#[cfg(feature = "http")]
pub mod http;
#[cfg(test)]
mod response_tests;
mod session;
pub mod stdio;
mod tools;
mod usage;

pub use docgraph::SharedDocGraph;
#[cfg(feature = "http")]
pub use http::serve_http;
pub use session::{DetailLevel, InitOutcome, OutputStyle, Session};
pub use stdio::serve_stdio;

use codegraph_graph::InMemoryStorage;
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock as TokioRwLock;

use codegraph_api::{GraphApi, SearchSessionStore};
use codegraph_docs::{DocConfig, DocumentGraph};
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer};
use serde_json::{json, Value};

/// Hướng dẫn sử dụng tools — client render trong instructions sau `initialize`.
/// Nguồn chân lý nằm ở `docs/codegraph.md` (gom chung tài liệu trong docs/).
pub const SERVER_INSTRUCTIONS: &str = include_str!("../../../docs/codegraph.md");
pub const SERVER_NAME: &str = "codegraph";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Server MCP. Transport-agnostic: stdio (1 process = 1 session) mount trực
/// tiếp, http (tương lai) sẽ xoay vòng session store riêng.
pub struct CodegraphServer {
    session: Arc<Session>,
    usage: Arc<Mutex<usage::UsageStats>>,
    /// Session store cho search resumable — sống qua nhiều tool call để resume
    /// id (trả về khi timeout) có thể retry được.
    search_sessions: Arc<SearchSessionStore>,
    /// Bật output Mermaid cho `codegraph_mermaid` (diagram visualization). Tắt →
    /// tool trả lỗi rõ ràng. Tương ứng flag `--mermaid` ở CLI.
    mermaid: bool,
    /// Document graph for structured document operations (HCL, YAML, JSON, TOML).
    /// Lazy: chỉ giữ root lúc startup, open+rebuild trễ tới doc tool đầu tiên.
    doc_graph: Arc<SharedDocGraph>,
}

impl CodegraphServer {
    /// Server với session trống — `codegraph_init` sẽ bind root trong phiên.
    pub fn new() -> Self {
        Self::new_with_format(OutputStyle::default(), false)
    }

    /// `new()` nhưng seed output format từ CLI lúc khởi động
    /// (`codegraph serve --mcp --format=...`), và flag `--mermaid`.
    pub fn new_with_format(format: OutputStyle, mermaid: bool) -> Self {
        let storage: Arc<TokioRwLock<dyn codegraph_graph::Storage>> =
            Arc::new(TokioRwLock::new(InMemoryStorage::default()));
        let doc_graph = Arc::new(TokioRwLock::new(DocumentGraph::new(
            storage,
            DocConfig::default(),
        )));
        Self {
            session: Arc::new(Session::new_with_format(format)),
            usage: Arc::new(Mutex::new(usage::UsageStats::default())),
            search_sessions: Arc::new(SearchSessionStore::new()),
            mermaid,
            doc_graph: Arc::new(SharedDocGraph::ready(doc_graph)),
        }
    }

    /// Pre-seed root từ `--path` lúc khởi động (tương đương đã `codegraph_init`
    /// với root đó, không index thêm). Giữ CLI/watcher flow không vỡ.
    pub async fn with_root(root: camino::Utf8PathBuf) -> anyhow::Result<Self> {
        Self::with_root_and_format(root, OutputStyle::default(), false).await
    }

    /// `with_root()` nhưng seed output format và flag `--mermaid` từ CLI lúc
    /// khởi động.
    pub async fn with_root_and_format(
        root: camino::Utf8PathBuf,
        format: OutputStyle,
        mermaid: bool,
    ) -> anyhow::Result<Self> {
        // Document graph mở LAZY theo `[docgraph]`/`[storage]` config của root
        // (dataset riêng, persist qua các phiên): startup chỉ giữ root, open +
        // rebuild (tuyến tính với số node — có thể lâu trên repo document lớn)
        // trễ tới doc tool đầu tiên. Xem `SharedDocGraph`.
        let doc_graph = Arc::new(SharedDocGraph::lazy(root.clone()));
        Ok(Self {
            session: Arc::new(Session::with_root_and_format(root, format).await?),
            usage: Arc::new(Mutex::new(usage::UsageStats::default())),
            search_sessions: Arc::new(SearchSessionStore::new()),
            mermaid,
            doc_graph,
        })
    }

    /// Flag `--mermaid` của server (gate cho `codegraph_mermaid`).
    pub fn mermaid_enabled(&self) -> bool {
        self.mermaid
    }

    /// Prewarm symbol index ngầm: `initialize` của client không chờ index,
    /// nhưng tool call đầu tiên sẽ block cho tới khi `SharedGraphIndex` build
    /// xong snapshot (repo lớn → cả phút). Spawn task build ngay sau khi
    /// serve bắt đầu — call đầu không còn chờ (hoặc chỉ chờ task này xong).
    /// Chỉ có ý nghĩa khi session đã pre-seed root (`with_root_and_format`);
    /// session trống → `ensure_ready` refuse, bỏ qua im lặng.
    pub fn prewarm_symbol_index(&self) {
        let session = Arc::clone(&self.session);
        tokio::spawn(async move {
            match session.ensure_ready().await {
                Ok(index) => {
                    let _ = index.ensure_fresh().await;
                }
                Err(e) => tracing::debug!("symbol index prewarm skipped: {e}"),
            }
        });
    }

    /// Dispatch một tool call đã verify tên. Trả [`ToolOutput::Text`] cho thành
    /// công, [`ToolOutput::Error`] cho lỗi tool (client thấy `is_error`),
    /// [`Err`] cho lỗi protocol (unknown tool đã bị chặn trước ở `call_tool`).
    async fn run_tool(&self, name: &str, args: Value) -> Result<ToolOutput, McpError> {
        let detail = tools::detail_from_args(&args, self.session.detail().await);
        let format = tools::response_format_from_args(name, &args, self.session.format().await);
        let root = self.session.root().await;
        let output = self.run_tool_raw(name, args).await?;
        let root = self.session.root().await.or(root);
        match output {
            ToolOutput::Text { text, source_bytes } => {
                match tools::format_response(
                    root.as_deref().map_or("", |p| p.as_str()),
                    &text,
                    detail,
                    format,
                ) {
                    Ok(text) => Ok(ToolOutput::Text { text, source_bytes }),
                    Err(e) => Ok(ToolOutput::Error(e.to_string())),
                }
            }
            error => Ok(error),
        }
    }

    async fn run_tool_raw(&self, name: &str, args: Value) -> Result<ToolOutput, McpError> {
        // ── Telemetry — không cần session ──
        if name == "codegraph_query_usage_report" {
            let reset = args.get("reset").and_then(|v| v.as_bool()).unwrap_or(false);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let mut u = self.usage.lock().unwrap();
            let report = u.report(limit);
            if reset {
                u.reset();
            }
            drop(u);
            let v = serde_json::to_value(&report).map_err(|e| {
                McpError::internal_error(
                    "usage report failed",
                    Some(json!({"reason": e.to_string()})),
                )
            })?;
            let text = serde_json::to_string(&v).map_err(|e| {
                McpError::internal_error(
                    "usage report failed",
                    Some(json!({"reason": e.to_string()})),
                )
            })?;
            return Ok(ToolOutput::Text {
                text,
                source_bytes: 0,
            });
        }

        // ── Admin / session lifecycle ──
        match name {
            "codegraph_init" => {
                let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                    return Ok(ToolOutput::Error(
                        "codegraph_init requires `path` — the workspace root to bind this session to, \
                         e.g. {\"path\": \"/abs/path/to/project\"}. \
                         To index immediately pass {\"path\": ..., \"index\": true}, \
                         otherwise call codegraph_index {} afterwards."
                            .into(),
                    ));
                };
                // Default = KHÔNG index — bind nhanh, không block user. Agent muốn
                // data thì chủ động gọi codegraph_index {} (hoặc truyền index=true).
                let do_index = args.get("index").and_then(|v| v.as_bool()).unwrap_or(false);
                // Detail level mặc định cho symbol trong list tools (minimal/medium/verbose).
                let detail = args
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .and_then(DetailLevel::parse)
                    .unwrap_or_default();
                // Output format (minimal/medium) — None giữ nguyên seed từ CLI.
                let format = args
                    .get("format")
                    .and_then(|v| v.as_str())
                    .and_then(OutputStyle::parse);
                return match self
                    .session
                    .init(camino::Utf8PathBuf::from(path), do_index, detail, format)
                    .await
                {
                    Ok(out) => {
                        let mut v = json!({
                            "root": out.root.as_str(),
                            "initialized": out.dir.as_str(),
                            "detail": detail.as_str(),
                            "format": self.session.format().await.as_str(),
                        });
                        if let Some(stats) = &out.indexed {
                            v["indexed"] = session::stats_json(stats);
                        }
                        Ok(ToolOutput::json(&v))
                    }
                    Err(e) => Ok(ToolOutput::Error(e.to_string())),
                };
            }
            "codegraph_deinit" => {
                return match self.session.deinit().await {
                    Ok(prev) => {
                        let v = json!({
                            "deinitialized": true,
                            "root": prev.map(|p| Value::String(p.into_string())).unwrap_or(Value::Null),
                        });
                        Ok(ToolOutput::json(&v))
                    }
                    Err(e) => Ok(ToolOutput::Error(e.to_string())),
                };
            }
            "codegraph_index" => {
                return match self.session.reindex().await {
                    Ok(stats) => {
                        let v = session::stats_json(&stats);
                        Ok(ToolOutput::json(&v))
                    }
                    Err(e) => Ok(ToolOutput::Error(e.to_string())),
                };
            }
            _ => {}
        }

        // ── Query tools — cần session ready ──
        let sgi = match self.session.ensure_ready().await {
            Ok(sgi) => sgi,
            Err(e) => return Ok(ToolOutput::Error(e.to_string())),
        };
        let api = GraphApi::new_with_sessions(sgi.clone(), self.search_sessions.clone());
        // ensure_ready chỉ Ok khi session có root — đây chỉ là phòng hờ.
        let Some(root) = self.session.root().await else {
            return Ok(ToolOutput::Error("session root unavailable".into()));
        };

        let detail = self.session.detail().await;
        let format = self.session.format().await;
        // Document tools — lazy doc graph (SharedDocGraph), không cần session
        // ready. Open giờ rẻ: `DocumentGraph::open` không materialize nodes.
        // ── Effect-rule config (cần root, không cần index ready) ──
        if name == "codegraph_config_effects" {
            let root = self
                .session
                .root()
                .await
                .ok_or_else(|| McpError::invalid_params("session root unavailable", None))?;
            return tools::dispatch_config_effects(&root, &args)
                .map_err(|e| McpError::internal_error(e.to_string(), None))
                .map(|text| ToolOutput::Text {
                    text,
                    source_bytes: 0,
                });
        }

        // codegraph_config_flow đã gộp vào codegraph_config_effects — không còn route riêng.

        if name.starts_with("codegraph_graphdoc_") {
            let doc_graph = self.doc_graph.clone();
            return match name {
                "codegraph_graphdoc_ingest" => {
                    let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                        McpError::invalid_params("codegraph_graphdoc_ingest requires `path`", None)
                    })?;
                    let format = args
                        .get("format")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let limit = args
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize);
                    tools::dispatch_doc_ingest(doc_graph, path, format, limit)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_search" => {
                    let pattern =
                        args.get("pattern")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| {
                                McpError::invalid_params(
                                    "codegraph_graphdoc_search requires `pattern`",
                                    None,
                                )
                            })?;
                    let depth = args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let rerank = tools::rerank_from_args(&args);
                    tools::dispatch_doc_search(doc_graph, pattern, depth, rerank)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_hydrate" => {
                    let node_id =
                        args.get("node_id")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| {
                                McpError::invalid_params(
                                    "codegraph_graphdoc_hydrate requires `node_id`",
                                    None,
                                )
                            })?;
                    let max_depth = args
                        .get("max_depth")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize);
                    tools::dispatch_doc_hydrate(doc_graph, node_id, max_depth)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_search_value" => {
                    let query = args.get("query").and_then(|v| v.as_str()).ok_or_else(|| {
                        McpError::invalid_params(
                            "codegraph_graphdoc_search_value requires `query`",
                            None,
                        )
                    })?;
                    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                    let rerank = tools::rerank_from_args(&args);
                    tools::dispatch_doc_search_value(doc_graph, query, limit, rerank)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_ingest_dir" => {
                    let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                        McpError::invalid_params(
                            "codegraph_graphdoc_ingest_dir requires `path`",
                            None,
                        )
                    })?;
                    let limit = args
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize);
                    tools::dispatch_doc_ingest(doc_graph, path, None, limit)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_remove" => {
                    let doc_id = args.get("doc_id").and_then(|v| v.as_u64()).ok_or_else(|| {
                        McpError::invalid_params(
                            "codegraph_graphdoc_remove requires `doc_id`",
                            None,
                        )
                    })?;
                    tools::dispatch_doc_remove(doc_graph, doc_id)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_patterns" => {
                    let refresh = args
                        .get("refresh")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                    let min_count =
                        args.get("min_count").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
                    let max_depth =
                        args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(4) as usize;
                    if refresh {
                        tools::dispatch_doc_mine_patterns(doc_graph, top_k, min_count, max_depth)
                            .await
                            .map_err(|e| McpError::internal_error(e.to_string(), None))
                            .map(|text| ToolOutput::Text {
                                text,
                                source_bytes: 0,
                            })
                    } else {
                        tools::dispatch_doc_list_patterns(doc_graph)
                            .await
                            .map_err(|e| McpError::internal_error(e.to_string(), None))
                            .map(|text| ToolOutput::Text {
                                text,
                                source_bytes: 0,
                            })
                    }
                }
                "codegraph_graphdoc_mine_patterns" => {
                    // Alias: call canonical with refresh=true
                    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                    let min_count =
                        args.get("min_count").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
                    let max_depth =
                        args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(4) as usize;
                    tools::dispatch_doc_mine_patterns(doc_graph, top_k, min_count, max_depth)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_list_patterns" => tools::dispatch_doc_list_patterns(doc_graph)
                    .await
                    .map_err(|e| McpError::internal_error(e.to_string(), None))
                    .map(|text| ToolOutput::Text {
                        text,
                        source_bytes: 0,
                    }),
                "codegraph_graphdoc_search_struct" => {
                    let pattern =
                        args.get("pattern")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| {
                                McpError::invalid_params(
                                    "codegraph_graphdoc_search_struct requires `pattern`",
                                    None,
                                )
                            })?;
                    let depth = args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                    let rerank = tools::rerank_from_args(&args);
                    tools::dispatch_doc_search_struct(doc_graph, pattern, depth, limit, rerank)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))
                        .map(|text| ToolOutput::Text {
                            text,
                            source_bytes: 0,
                        })
                }
                "codegraph_graphdoc_list" => tools::dispatch_doc_list(doc_graph)
                    .await
                    .map_err(|e| McpError::internal_error(e.to_string(), None))
                    .map(|text| ToolOutput::Text {
                        text,
                        source_bytes: 0,
                    }),
                "codegraph_graphdoc_stats" => tools::dispatch_doc_stats(doc_graph)
                    .await
                    .map_err(|e| McpError::internal_error(e.to_string(), None))
                    .map(|text| ToolOutput::Text {
                        text,
                        source_bytes: 0,
                    }),
                _ => Err(McpError::method_not_found::<
                    rmcp::model::CallToolRequestMethod,
                >()),
            };
        }

        // Binary tools (codegraph_graphbin_*) — dataset riêng, lazy; mở per-call (open là O(1),
        // search contains đi radix trie persist).
        if name.starts_with("codegraph_graphbin_") {
            return match tools::dispatch_binary(&root, name, args, format).await {
                Ok(text) => Ok(ToolOutput::Text {
                    text,
                    source_bytes: 0,
                }),
                Err(e) => Ok(ToolOutput::Error(e.to_string())),
            };
        }

        // codegraph_status — stats GỘP cả 3 dataset: code index (luôn có),
        // document graph và binary graph (null khi dataset chưa tồn tại).
        if name == "codegraph_status" {
            let code = api.stats_cached().await;
            let doc = {
                let graph = self.doc_graph.graph().await;
                let graph = graph.read().await;
                graph.stats().await.ok().map(|s| {
                    json!({
                        "documents": s.docs,
                        "nodes": s.nodes,
                    })
                })
            };
            let binary = match codegraph_extract::BinaryGraph::open_from_config(&root).await {
                Ok(g) => g
                    .stats()
                    .await
                    .ok()
                    .map(|s| serde_json::to_value(&s).unwrap_or(Value::Null)),
                Err(_) => None,
            };
            let v = json!({
                "code": {
                    "symbols": code.symbols,
                    "chains": code.chains,
                    "edges": code.edges,
                    "files": code.files,
                    "next_id": code.next_id,
                },
                "doc": doc,
                "binary": binary,
            });
            return Ok(ToolOutput::json(&v));
        }

        let dispatch = match name {
            "codegraph_graphcode_sandbox" => {
                codegraph_api::tools::dispatch_sandbox(&root, sgi.clone(), args.clone()).await
            }
            "codegraph_graphcode_diff" => {
                codegraph_api::tools::dispatch_diff(&root, sgi.clone(), args.clone()).await
            }
            "codegraph_graphcode_diff_simulate" => {
                let git = codegraph_source::DiskGit::new(root.clone());
                codegraph_api::tools::dispatch_diff_simulate(&root, sgi.clone(), &git, args.clone())
                    .await
            }
            "codegraph_graphcode_origin_simulate" => {
                let git = codegraph_source::DiskGit::new(root.clone());
                codegraph_api::tools::dispatch_origin_simulate(
                    &root,
                    sgi.clone(),
                    &git,
                    args.clone(),
                )
                .await
            }
            _ => {
                tools::dispatch_with_api(
                    &api,
                    &root,
                    detail,
                    format,
                    self.mermaid_enabled(),
                    name,
                    args,
                )
                .await
            }
        };

        match dispatch {
            Ok(text) => {
                // Ước lượng source bytes mà answer "thay thế" (file refs trong answer).
                let source_bytes = match serde_json::from_str::<Value>(&text) {
                    Ok(v) => usage::estimate_source_bytes(&api, &v, root.as_str()).await,
                    Err(_) => 0,
                };
                Ok(ToolOutput::Text { text, source_bytes })
            }
            Err(e) => Ok(ToolOutput::Error(e.to_string())),
        }
    }
}

impl Default for CodegraphServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Kết quả `run_tool` — phân biệt thành công / lỗi tool (client-visible) /
/// lỗi protocol (không dùng ở đây, `call_tool` trả Err trực tiếp).
enum ToolOutput {
    Text { text: String, source_bytes: u64 },
    Error(String),
}

impl ToolOutput {
    fn json(v: &Value) -> Self {
        match serde_json::to_string(v) {
            Ok(text) => ToolOutput::Text {
                text,
                source_bytes: 0,
            },
            Err(e) => ToolOutput::Error(format!("serialize response: {e}")),
        }
    }
}

impl ServerHandler for CodegraphServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, SERVER_VERSION))
            .with_instructions(SERVER_INSTRUCTIONS.to_string())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // Protocol 2026-07-28 (SEP-2549) bắt buộc `ttlMs`/`cacheScope` trên
        // result; client strict (vd ZCode) validate theo schema đó → phải set.
        // ttl_ms = 0: kết quả coi như stale ngay, không cache phía client.
        Ok(ListToolsResult::with_all_items(tools::rmcp_tools())
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Public))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);

        // Tên tool không tồn tại → protocol error (client thấy lỗi JSON-RPC
        // method-not-found, không thấy một "tool ảo"). Chặn sớm trước khi
        // chạy vào run_tool để không cho nhầm tool lạ chạy nhánh `_`.
        if !tools::is_known_tool(name) {
            return Err(McpError::method_not_found::<
                rmcp::model::CallToolRequestMethod,
            >());
        }

        match self.run_tool(name, args).await {
            Ok(ToolOutput::Text { text, source_bytes }) => {
                let canon = tools::canonical_name(name);
                self.usage
                    .lock()
                    .unwrap()
                    .record(canon, text.len() as u64, source_bytes, false);
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]).into())
            }
            Ok(ToolOutput::Error(msg)) => {
                let canon = tools::canonical_name(name);
                self.usage
                    .lock()
                    .unwrap()
                    .record(canon, msg.len() as u64, 0, true);
                Ok(CallToolResult::error(vec![ContentBlock::text(msg)]).into())
            }
            Err(e) => Err(e),
        }
    }
}
