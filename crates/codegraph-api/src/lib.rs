//! Shared graph query API cho MCP + visualize HTTP server.
//!
//! `GraphApi` wrap `Arc<SharedGraphIndex>` — mọi query chạy trên snapshot index
//! mới nhất (`ensure_fresh`: rebuild khi version file đổi). Query surface mới
//! của semgraph: search/symbol/flow/search_flow/callers/callees/references.

use codegraph_context::{Candidate, ContextRequest, Judge, RerankInfo};
use codegraph_core::{
    CallSiteResult, ClassInfo, DependenciesReport, Error, FileInfo, FlowResult, FullFlowPath,
    FunctionScope, MemberInfo, ResolveResult, Result, SearchFlowResult, Symbol, SymbolKind,
    SymbolMatch,
};
use codegraph_graph::{
    ExecutionSlice, ExplorationBudget, GraphIndex, SearchCursor, SharedGraphIndex,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Mermaid diagram generators (control-flow / call-graph) — shared bởi mọi frontend.
pub mod mermaid;
/// Session — quản lý vòng đời index (bind/init/deindex/reindex) của một
/// workspace root. Dùng chung bởi MCP server và GraphQL server (cả hai đều
/// là transport mỏng trên tầng `codegraph-api`).
pub mod session;
/// Transport-agnostic tool implementations (sandbox / diff / simulate) — dùng
/// chung bởi MCP server và GraphQL server.
pub mod tools;

pub struct GraphApi {
    shared_index: Arc<SharedGraphIndex>,
    /// Session store cho search resumable (resume id → cursor).
    sessions: Arc<SearchSessionStore>,
}

/// Giá trị `timeout_ms` đặc biệt: deadline **đã hết hạn ngay tại thời điểm gọi**
/// → search chắc chắn `timed_out` trên mọi máy (dùng cho test xác định, không
/// phụ thuộc tốc độ đồng hồ tường như `timeout_ms = 1`).
pub const TIMEOUT_EXPIRE_IMMEDIATELY: u64 = u64::MAX;

// ==================== Search session store ====================

/// Loại search tạo resume — dùng validate resume id (không cho cross-tool
/// resume: id của `codegraph_search_symbol` không dùng được cho `codegraph_references`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeKind {
    Name,
    Annotation,
    ListKind,
    References,
    Flow,
}

/// Mô tả query lưu trong resume để validate: tool-type + query + kind phải
/// khớp. Sai → lỗi bảo LLM retry không có `resume`.
#[derive(Debug, Clone)]
pub struct ResumeDesc {
    pub ty: ResumeKind,
    pub query: String,
    pub kind: Option<SymbolKind>,
}

/// Cursor resume lưu trong session store.
/// - `Name`: name search (DFS checkpoint từ engine).
/// - `Offset`: các search scan tuyến tính (annotation/list_by_kind/references/
///   flow) — tiếp tục từ `next` offset; `desc` để validate resume.
#[derive(Debug, Clone)]
pub enum ResumeCursor {
    Name(SearchCursor),
    Callers(codegraph_graph::CallersCursor),
    Offset { next: usize, desc: ResumeDesc },
}

/// Cursor session lưu **phía server** — LLM chỉ cầm một id ngắn (hex) và echo
/// lại khi retry. Id vô nghĩa ngoài tiến trình này: index version đổi (re-ingest)
/// hoặc server restart → session stale, báo LLM retry không có `resume`.
struct StoredResume {
    created: Instant,
    /// Version index lúc tạo — đổi (re-ingest) → cursor mất giá trị.
    index_version: u64,
    cursor: ResumeCursor,
}

/// Store in-process cho resume id → cursor. Không persist; purge theo TTL khi
/// `put` (đủ cho use-case retry trong vài phút).
pub struct SearchSessionStore {
    inner: Mutex<HashMap<String, StoredResume>>,
    ttl: Duration,
    max_sessions: usize,
    next_id: AtomicU64,
}

impl Default for SearchSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchSessionStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(600),
            max_sessions: 512,
            next_id: AtomicU64::new(0),
        }
    }

    /// Lưu cursor, trả id hex ngắn. Trước khi thêm: purge session quá TTL, chặn
    /// số session tối đa (evict session già nhất).
    pub fn put(&self, cursor: ResumeCursor, index_version: u64) -> String {
        let mut map = self.inner.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, s| now.duration_since(s.created) < self.ttl);
        while map.len() >= self.max_sessions {
            let oldest = map
                .iter()
                .min_by_key(|(_, s)| s.created)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                map.remove(&k);
            } else {
                break;
            }
        }
        let id = Self::gen_id(&self.next_id);
        map.insert(
            id.clone(),
            StoredResume {
                created: now,
                index_version,
                cursor,
            },
        );
        id
    }

    /// Đọc cursor theo id — `None` nếu không có / quá TTL.
    pub fn get(&self, id: &str) -> Option<(u64, ResumeCursor)> {
        let map = self.inner.lock().unwrap();
        map.get(id)
            .filter(|s| s.created.elapsed() < self.ttl)
            .map(|s| (s.index_version, s.cursor.clone()))
    }

    /// Xoá session (khi search hoàn tất, không còn page nào).
    pub fn remove(&self, id: &str) {
        self.inner.lock().unwrap().remove(id);
    }

    /// Id hex 16 ký tự: epoch-nanos + counter tiến trình — đủ unique trong
    /// tiến trình, không cần crate random.
    fn gen_id(counter: &AtomicU64) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = counter.fetch_add(1, Ordering::Relaxed);
        let v = (nanos as u64) ^ (n.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        format!("{:016x}", v)
    }
}

/// Kết quả search resumable từ `GraphApi` — tầng MCP dựng message từ đây.
#[derive(Debug)]
pub struct ResumeSearchOutcome {
    pub page: Vec<Symbol>,
    pub total: usize,
    pub timed_out: bool,
    /// Số đơn vị đã xử lý lúc ngắt (names khi đang phase A, symbols khi phase B).
    pub progress: usize,
    /// Resume id để retry: `Some` khi timed_out HOẶC còn page sau. `None` =
    /// xong và hết page (session đã xoá).
    pub resume: Option<String>,
    /// Version index mà search chạy trên — đổi giữa các lần retry → resume
    /// không còn giá trị.
    pub index_version: u64,
}

/// Kết quả `search_symbol_reranked`: symbol kèm xác suất (nếu có).
#[derive(Debug)]
pub struct RerankedSearch {
    pub symbols: Vec<(Symbol, Option<f32>)>,
    /// Tổng số khớp gốc của search (trước rerank) — không phải số phần tử trả về.
    pub total: usize,
    pub no_match: bool,
    pub rerank: Option<RerankInfo>,
}

/// Kết quả resumable cho search trả `Vec<CallSiteResult>` (`codegraph_references`
/// / `codegraph_search_by_call`). Cùng hình dạng [`ResumeSearchOutcome`].
#[derive(Debug)]
pub struct ResumeCallSiteOutcome {
    pub page: Vec<CallSiteResult>,
    pub timed_out: bool,
    /// Số kết quả đã collect lúc ngắt (dùng cho message báo LLM).
    pub progress: usize,
    /// Resume id để retry khi `timed_out`; `None` khi hoàn tất.
    pub resume: Option<String>,
    pub index_version: u64,
}

/// Kết quả resumable cho search trả `Vec<SearchFlowResult>`
/// (`codegraph_search_flow`). Cùng hình dạng [`ResumeSearchOutcome`].
#[derive(Debug)]
pub struct ResumeFlowOutcome {
    pub page: Vec<SearchFlowResult>,
    pub timed_out: bool,
    pub progress: usize,
    pub resume: Option<String>,
    pub index_version: u64,
}

/// Phân trang cho search symbol: `limit` chặn số symbol mỗi trang (`0` =
/// không giới hạn), `offset` bỏ qua `offset` symbol đầu.
#[derive(Debug, Clone, Copy)]
pub struct Pagination {
    pub limit: u32,
    pub offset: u32,
}

impl GraphApi {
    pub fn new_with_index(index: Arc<SharedGraphIndex>) -> Self {
        Self {
            shared_index: index,
            sessions: Arc::new(SearchSessionStore::new()),
        }
    }

    /// Dùng chung session store (resume id) — server MCP giữ store ở vòng đời
    /// server để resume id sống qua nhiều tool call.
    pub fn new_with_sessions(
        index: Arc<SharedGraphIndex>,
        sessions: Arc<SearchSessionStore>,
    ) -> Self {
        Self {
            shared_index: index,
            sessions,
        }
    }

    /// Snapshot index mới nhất (rebuild nếu stale) — mọi query chạy trên đây.
    pub async fn index(&self) -> Arc<GraphIndex> {
        self.shared_index.ensure_fresh().await
    }

    /// Search symbol nâng cao (resumable + deadline-aware) — nền cho
    /// `codegraph_search_symbol`. `timeout_ms = 0` = không giới hạn;
    /// `timeout_ms = u64::MAX` ([`TIMEOUT_EXPIRE_IMMEDIATELY`]) = chắc chắn
    /// `timed_out` (dùng cho test xác định).
    ///
    /// `resume` được validate (index version + query/mode/kind phải khớp) —
    /// sai → lỗi báo LLM retry không có `resume`.
    pub async fn search_symbol_paged_resumable(
        &self,
        query: &str,
        kind: Option<SymbolKind>,
        mode: SymbolMatch,
        pagination: Pagination,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeSearchOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let q = query.to_lowercase();

        // ── Validate resume id (nếu có) ──
        let cursor = match &resume {
            Some(id) => {
                let (stored_version, stored) = self.sessions.get(id).ok_or_else(|| {
                    Error::Invalid("resume id expired or unknown — retry without resume".into())
                })?;
                if stored_version != version {
                    return Err(Error::Invalid(
                        "index was re-built since this resume was created — retry without resume"
                            .into(),
                    ));
                }
                let c =
                    match stored {
                        ResumeCursor::Name(c) => c,
                        _ => return Err(Error::Invalid(
                            "resume id was created for a different query — retry without resume"
                                .into(),
                        )),
                    };
                if c.query != q || c.mode != mode || c.kind != kind {
                    return Err(Error::Invalid(
                        "resume id was created for a different query — retry without resume".into(),
                    ));
                }
                Some(c)
            }
            None => None,
        };

        // ── Deadline ──
        // `timeout_ms == 0`            → không giới hạn (None)
        // `timeout_ms == u64::MAX`     → [`TIMEOUT_EXPIRE_IMMEDIATELY`]: deadline
        //                                 đã hết hạn ngay → chắc chắn timed_out
        //                                 (dùng cho test xác định)
        // khác                         → now + timeout_ms
        let deadline = match timeout_ms {
            0 => None,
            u64::MAX => Some(Instant::now()),
            _ => Some(Instant::now() + Duration::from_millis(timeout_ms)),
        };

        let out = idx
            .search_symbol_paged_resumable(
                query,
                kind,
                mode,
                codegraph_graph::Pagination {
                    limit: pagination.limit as usize,
                    offset: pagination.offset as usize,
                },
                cursor,
                deadline,
            )
            .await?;

        // ── Quản lý session: lưu khi còn tiếp tục (timeout / còn page), xoá
        // khi xong hẳn. ──
        let resume_id = match &out.cursor {
            Some(c) => Some(self.sessions.put(ResumeCursor::Name(c.clone()), version)),
            None => {
                if let Some(id) = &resume {
                    self.sessions.remove(id);
                }
                None
            }
        };

        Ok(ResumeSearchOutcome {
            page: out.page,
            total: out.total,
            timed_out: out.timed_out,
            progress: out.progress,
            resume: resume_id,
            index_version: version,
        })
    }

    /// Symbol search có **rerank bằng Jev** — chỉ dùng cho trang đầu.
    ///
    /// Pool rộng hơn `limit` (×4, cap `[jev] max_candidates`) để model có lựa
    /// chọn, sau đó cắt về `limit`. Rerank phá tính ổn định của phân trang nên
    /// chỉ nhận `offset = 0` và không có `resume`; caller phải từ chối hai
    /// trường hợp đó trước khi gọi.
    ///
    /// Fail-open: Jev lỗi/tắt → trả page theo thứ tự lexical kèm
    /// `rerank.used = false`.
    pub async fn search_symbol_reranked(
        &self,
        query: &str,
        kind: Option<SymbolKind>,
        mode: SymbolMatch,
        limit: u32,
        timeout_ms: u64,
        judge: Option<&dyn Judge>,
    ) -> Result<RerankedSearch> {
        let cfg = codegraph_core::jev_config();
        let pool_limit = ((limit as usize) * 4)
            .min(cfg.max_candidates)
            .max(limit as usize) as u32;
        let out = self
            .search_symbol_paged_resumable(
                query,
                kind,
                mode,
                Pagination {
                    limit: pool_limit,
                    offset: 0,
                },
                None,
                timeout_ms,
            )
            .await?;
        if out.timed_out {
            return Ok(RerankedSearch {
                symbols: out.page.into_iter().map(|s| (s, None)).collect(),
                total: out.total,
                no_match: false,
                rerank: Some(RerankInfo {
                    used: false,
                    reason: Some(
                        "search timed out — trả page thô, thử lại với timeout_ms lớn hơn".into(),
                    ),
                }),
            });
        }

        let total = out.total;
        let candidates: Vec<Candidate> = out
            .page
            .iter()
            .map(|s| Candidate::symbol(s, None))
            .collect();
        let outcome =
            codegraph_context::rank(query, cfg.repo.as_deref(), &candidates, cfg, judge).await;
        if !outcome.used {
            return Ok(RerankedSearch {
                symbols: out
                    .page
                    .into_iter()
                    .take(limit as usize)
                    .map(|s| (s, None))
                    .collect(),
                total,
                no_match: false,
                rerank: Some(outcome.info()),
            });
        }
        let probabilities: std::collections::HashMap<u64, f32> =
            outcome.ranking.iter().copied().collect();
        let by_id: std::collections::HashMap<u64, Symbol> =
            out.page.into_iter().map(|s| (s.id, s)).collect();
        let symbols: Vec<(Symbol, Option<f32>)> = if outcome.no_match {
            Vec::new()
        } else {
            outcome
                .ranking
                .iter()
                .take(limit as usize)
                .filter_map(|(id, _)| {
                    by_id
                        .get(id)
                        .map(|s| (s.clone(), probabilities.get(id).copied()))
                })
                .collect()
        };
        Ok(RerankedSearch {
            symbols,
            total,
            no_match: outcome.no_match,
            rerank: Some(outcome.info()),
        })
    }

    /// Methods của class (compact projection).
    pub async fn class_methods(&self, id: u64) -> Vec<MemberInfo> {
        self.index().await.list_methods_of_class(id)
    }

    /// Class info: symbol + fields + methods.
    pub async fn class_info(&self, id: u64) -> Option<ClassInfo> {
        self.index().await.get_class_info(id)
    }

    /// Liệt kê symbol theo kind (class/interface/enum) — phân trang.
    pub async fn list_by_kind(
        &self,
        kind: SymbolKind,
        limit: u32,
        offset: u32,
    ) -> (Vec<Symbol>, usize) {
        self.index()
            .await
            .list_symbols_by_kind(kind, limit as usize, offset as usize)
    }

    /// Scope của function (parameters + locals).
    pub async fn function_scope(&self, id: u64) -> Option<FunctionScope> {
        self.index().await.function_scope(id)
    }

    /// Tìm symbol theo annotation — (page, total, truncated).
    pub async fn search_by_annotation(
        &self,
        annotation: &str,
        kind: Option<SymbolKind>,
        offset: u32,
        limit: u32,
    ) -> (Vec<Symbol>, usize, bool) {
        self.index()
            .await
            .search_by_annotation(annotation, kind, offset as usize, limit as usize)
    }

    /// Dependencies ước lượng từ call names.
    pub async fn dependencies(&self) -> DependenciesReport {
        self.index().await.dependencies_report()
    }

    /// Symbol theo id.
    pub async fn symbol_by_id(&self, id: u64) -> Option<Symbol> {
        self.index().await.symbol_by_id(id)
    }

    /// Resolve theo id hoặc tên chính xác — trùng tên → `ambiguous` + `matches`.
    pub async fn resolve(&self, name: &str, symbol_id: u64) -> Result<ResolveResult> {
        self.index().await.resolve_by_name_or_id(name, symbol_id)
    }

    /// Callers (transitive BFS) — `depth` = số hop tối đa (1 = direct).
    pub async fn callers(&self, id: u64, depth: u32) -> Result<Vec<Symbol>> {
        self.index().await.callers(id, depth as usize).await
    }

    /// Resume caller traversal on the same query and index version.
    pub async fn callers_resumable(
        &self,
        id: u64,
        depth: u32,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeSearchOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let cursor = match &resume {
            Some(token) => {
                let (stored_version, cursor) = self.sessions.get(token).ok_or_else(|| {
                    Error::Invalid("resume id expired or unknown — retry without resume".into())
                })?;
                if stored_version != version {
                    return Err(Error::Invalid(
                        "index changed — retry without resume".into(),
                    ));
                }
                match cursor {
                    ResumeCursor::Callers(c) if c.id == id && c.depth == depth.max(1) as usize => {
                        Some(c)
                    }
                    _ => {
                        return Err(Error::Invalid(
                            "resume id was created for a different query — retry without resume"
                                .into(),
                        ));
                    }
                }
            }
            None => None,
        };
        let out = idx
            .callers_resumable(id, depth as usize, cursor, deadline_from(timeout_ms))
            .await?;
        let timed_out = out.cursor.is_some();
        if let Some(token) = &resume {
            self.sessions.remove(token);
        }
        let token = out
            .cursor
            .map(|c| self.sessions.put(ResumeCursor::Callers(c), version));
        Ok(ResumeSearchOutcome {
            total: out.callers.len(),
            page: out.callers,
            timed_out,
            progress: out.progress,
            resume: token,
            index_version: version,
        })
    }

    /// Callees trực tiếp (đọc chain, skip marker/self).
    pub async fn callees(&self, id: u64) -> Result<Vec<Symbol>> {
        self.index().await.callees(id).await
    }

    /// Impact: ai phụ thuộc (transitive callers) tới `max_depth`.
    pub async fn impact(&self, id: u64, max_depth: u32) -> Result<Vec<Symbol>> {
        self.index().await.callers(id, max_depth as usize).await
    }

    /// Flow của symbol — chain render (marker + callee) + call edges.
    pub async fn flow(&self, id: u64) -> Result<FlowResult> {
        self.index().await.flow(id).await
    }

    /// Symbol enclosing `file:line` — innermost function/method first, then
    /// class/interface/enum/module. Used by tool-enrichment modules to map a
    /// grep/rg line back to its enclosing code unit.
    pub async fn symbol_at(&self, file: &str, line: u32) -> Option<Symbol> {
        self.index().await.symbol_at(file, line)
    }

    /// Indexed file info for `file` (exact path, then unambiguous suffix).
    /// Returns `None` when the file is not part of the code graph.
    pub async fn file_at(&self, file: &str) -> Option<FileInfo> {
        self.index().await.file_info_at(file)
    }

    /// Up to `limit` symbols whose range overlaps at least one line in `file`,
    /// ordered by start line. Used by the `find` module to summarize a file.
    pub async fn symbols_in_file(&self, file: &str, limit: usize) -> Vec<Symbol> {
        self.index().await.symbols_in_file(file, limit)
    }

    /// Explore interprocedural execution flow forward from `entry`, returning
    /// explored paths richest first. `max_paths` caps the list; `None` keeps all.
    pub async fn explore_flow(
        &self,
        entry: u64,
        budget: Option<ExplorationBudget>,
        max_paths: Option<usize>,
    ) -> Result<Vec<ExecutionSlice>> {
        self.index()
            .await
            .explore_flow(entry, budget, max_paths)
            .await
    }

    /// Explore interprocedural execution flow backward to `target`, returning
    /// the slices that reach it, richest first.
    pub async fn explore_flow_to(
        &self,
        target_id: u64,
        budget: Option<ExplorationBudget>,
        max_paths: Option<usize>,
    ) -> Result<Vec<ExecutionSlice>> {
        self.index()
            .await
            .explore_flow_to(target_id, budget, max_paths)
            .await
    }

    /// Trace full flow đến target với stacktrace từ các caller.
    pub async fn trace_full_flow(
        &self,
        target_id: u64,
        max_depth: usize,
        max_paths: usize,
        max_loop_iter: usize,
    ) -> Result<Vec<FullFlowPath>> {
        self.index()
            .await
            .trace_full_flow(target_id, max_depth, max_paths, max_loop_iter)
            .await
    }

    /// Tìm function có chain chứa pattern. Pattern là chuỗi token cách nhau bởi
    /// dấu phẩy; mỗi token là id số, tên marker (`LOOP`, `IF_TRUE`, ...) hoặc tên
    /// symbol (resolve exact — trùng tên lấy ứng viên đầu).
    pub async fn search_flow_pattern(&self, pattern: &str) -> Result<Vec<SearchFlowResult>> {
        let idx = self.index().await;
        let ids = resolve_flow_pattern_ids(&idx, pattern)?;
        idx.search_flow(&ids).await
    }

    /// Functions gọi một library call có tên chứa `query` (kể cả call unresolved).
    pub async fn references(&self, query: &str, limit: u32) -> Result<Vec<CallSiteResult>> {
        self.index()
            .await
            .callers_by_call_name(query, limit as usize)
            .await
    }

    /// Validate resume id (nếu có) cho các search scan tuyến tính (Offset cursor):
    /// index version + tool-type + query + kind phải khớp. Trả `Some(offset)` để
    /// tiếp tục, hoặc `None` (không resume → caller dùng `pagination.offset`).
    fn resolve_offset(
        &self,
        resume: &Option<String>,
        version: u64,
        ty: ResumeKind,
        q: &str,
        kind: Option<SymbolKind>,
    ) -> Result<Option<usize>> {
        match resume {
            Some(id) => {
                let (stored_version, stored) = self.sessions.get(id).ok_or_else(|| {
                    Error::Invalid("resume id expired or unknown — retry without resume".into())
                })?;
                if stored_version != version {
                    return Err(Error::Invalid(
                        "index was re-built since this resume was created — retry without resume"
                            .into(),
                    ));
                }
                match stored {
                    ResumeCursor::Offset { next, desc } => {
                        if desc.ty != ty || desc.query != q || desc.kind != kind {
                            return Err(Error::Invalid(
                                "resume id was created for a different query — retry without resume"
                                    .into(),
                            ));
                        }
                        Ok(Some(next))
                    }
                    _ => Err(Error::Invalid(
                        "resume id was created for a different query — retry without resume".into(),
                    )),
                }
            }
            None => Ok(None),
        }
    }

    /// Resumable + deadline-aware của [`Self::search_by_annotation`]. `timeout_ms`
    /// như [`Self::search_symbol_paged_resumable`] (0 = không giới hạn, `u64::MAX`
    /// = chắc chắn timed_out). `resume` validate (index version + annotation +
    /// kind phải khớp) — sai → lỗi bảo LLM retry không có `resume`.
    pub async fn search_by_annotation_resumable(
        &self,
        annotation: &str,
        kind: Option<SymbolKind>,
        pagination: Pagination,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeSearchOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let q = annotation.to_lowercase();
        let offset = self
            .resolve_offset(&resume, version, ResumeKind::Annotation, &q, kind)?
            .unwrap_or(pagination.offset as usize);
        let deadline = deadline_from(timeout_ms);
        let (page, total, cont) = idx.search_by_annotation_resumable(
            annotation,
            kind,
            offset,
            pagination.limit as usize,
            deadline,
        );
        let timed_out = cont.is_some();
        let progress = page.len();
        let resume_id = if timed_out {
            Some(self.sessions.put(
                ResumeCursor::Offset {
                    next: offset,
                    desc: ResumeDesc {
                        ty: ResumeKind::Annotation,
                        query: q,
                        kind,
                    },
                },
                version,
            ))
        } else {
            if let Some(id) = &resume {
                self.sessions.remove(id);
            }
            None
        };
        Ok(ResumeSearchOutcome {
            page,
            total,
            timed_out,
            progress,
            resume: resume_id,
            index_version: version,
        })
    }

    /// Resumable + deadline-aware của [`Self::list_by_kind`]. `timeout_ms` như
    /// [`Self::search_symbol_paged_resumable`]. `resume` validate (index version
    /// + kind phải khớp).
    pub async fn list_by_kind_resumable(
        &self,
        kind: SymbolKind,
        pagination: Pagination,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeSearchOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let offset = self
            .resolve_offset(&resume, version, ResumeKind::ListKind, "", Some(kind))?
            .unwrap_or(pagination.offset as usize);
        let deadline = deadline_from(timeout_ms);
        let (page, total, cont) =
            idx.list_symbols_by_kind_resumable(kind, offset, pagination.limit as usize, deadline);
        let timed_out = cont.is_some();
        let progress = page.len();
        let resume_id = if timed_out {
            Some(self.sessions.put(
                ResumeCursor::Offset {
                    next: offset,
                    desc: ResumeDesc {
                        ty: ResumeKind::ListKind,
                        query: String::new(),
                        kind: Some(kind),
                    },
                },
                version,
            ))
        } else {
            if let Some(id) = &resume {
                self.sessions.remove(id);
            }
            None
        };
        Ok(ResumeSearchOutcome {
            page,
            total,
            timed_out,
            progress,
            resume: resume_id,
            index_version: version,
        })
    }

    /// Resumable + deadline-aware của [`Self::references`]. `timeout_ms` như
    /// [`Self::search_symbol_paged_resumable`]. `resume` validate (index version
    /// + query phải khớp).
    pub async fn references_resumable(
        &self,
        query: &str,
        pagination: Pagination,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeCallSiteOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let q = query.to_lowercase();
        let offset = self
            .resolve_offset(&resume, version, ResumeKind::References, &q, None)?
            .unwrap_or(pagination.offset as usize);
        let deadline = deadline_from(timeout_ms);
        let (page, cont) = idx
            .callers_by_call_name_resumable(query, offset, pagination.limit as usize, deadline)
            .await?;
        let timed_out = cont.is_some();
        let progress = page.len();
        let resume_id = if timed_out {
            Some(self.sessions.put(
                ResumeCursor::Offset {
                    next: offset,
                    desc: ResumeDesc {
                        ty: ResumeKind::References,
                        query: q,
                        kind: None,
                    },
                },
                version,
            ))
        } else {
            if let Some(id) = &resume {
                self.sessions.remove(id);
            }
            None
        };
        Ok(ResumeCallSiteOutcome {
            page,
            timed_out,
            progress,
            resume: resume_id,
            index_version: version,
        })
    }

    /// Resumable + deadline-aware của [`Self::search_flow_pattern`]. `timeout_ms`
    /// như [`Self::search_symbol_paged_resumable`]. `resume` validate (index
    /// version + pattern phải khớp).
    pub async fn search_flow_pattern_resumable(
        &self,
        pattern: &str,
        pagination: Pagination,
        resume: Option<String>,
        timeout_ms: u64,
    ) -> Result<ResumeFlowOutcome> {
        let idx = self.index().await;
        let version = idx.version();
        let q = pattern.to_lowercase();
        let offset = self
            .resolve_offset(&resume, version, ResumeKind::Flow, &q, None)?
            .unwrap_or(pagination.offset as usize);
        let ids = resolve_flow_pattern_ids(&idx, pattern)?;
        let deadline = deadline_from(timeout_ms);
        let (page, cont) = idx
            .search_flow_resumable(&ids, offset, pagination.limit as usize, deadline)
            .await?;
        let timed_out = cont.is_some();
        let progress = page.len();
        let resume_id = if timed_out {
            Some(self.sessions.put(
                ResumeCursor::Offset {
                    next: offset,
                    desc: ResumeDesc {
                        ty: ResumeKind::Flow,
                        query: q,
                        kind: None,
                    },
                },
                version,
            ))
        } else {
            if let Some(id) = &resume {
                self.sessions.remove(id);
            }
            None
        };
        Ok(ResumeFlowOutcome {
            page,
            timed_out,
            progress,
            resume: resume_id,
            index_version: version,
        })
    }

    /// Dựng context markdown/json. `source` là nguồn đọc cho
    /// `include_source` — `None` thì hit vẫn trả về, `source` rỗng.
    pub async fn context_markdown(
        &self,
        req: &ContextRequest,
        source: Option<&dyn codegraph_source::Source>,
    ) -> Result<String> {
        codegraph_context::build(&self.shared_index, req, source).await
    }

    /// Files trong graph (filter theo prefix đường dẫn).
    pub async fn files(&self, prefix: &str) -> Vec<FileInfo> {
        let files = self.index().await.files();
        if prefix.is_empty() {
            files
        } else {
            files
                .into_iter()
                .filter(|f| f.path.starts_with(prefix))
                .collect()
        }
    }

    pub async fn stats(&self) -> codegraph_core::SemgraphStats {
        self.index().await.stats()
    }

    /// Stats đọc O(1) từ đĩa (không rebuild in-memory) — fallback `stats()`
    /// nếu backend không hỗ trợ hoặc index cũ thiếu `sg_stats`.
    pub async fn stats_cached(&self) -> codegraph_core::SemgraphStats {
        match self.shared_index.stats_cached().await {
            Some(s) => s,
            None => self.stats().await,
        }
    }
}

/// Deadline từ `timeout_ms`: `0` = không giới hạn (None), `u64::MAX`
/// ([`TIMEOUT_EXPIRE_IMMEDIATELY`]) = đã hết hạn ngay (chắc chắn timed_out),
/// khác = `now + timeout_ms`.
fn deadline_from(timeout_ms: u64) -> Option<Instant> {
    match timeout_ms {
        0 => None,
        u64::MAX => Some(Instant::now()),
        _ => Some(Instant::now() + Duration::from_millis(timeout_ms)),
    }
}

/// Resolve pattern string thành danh sách id (số / marker / tên symbol) — dùng
/// chung cho [`GraphApi::search_flow_pattern`] và bản resumable.
fn resolve_flow_pattern_ids(idx: &GraphIndex, pattern: &str) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    for tok in pattern.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(n) = t.parse::<u64>() {
            ids.push(n);
            continue;
        }
        if let Some(m) = codegraph_core::marker_id(t) {
            ids.push(m);
            continue;
        }
        let r = idx.resolve_by_name_or_id(t, 0)?;
        let sid = r
            .symbol
            .map(|s| s.id)
            .or_else(|| r.matches.first().map(|s| s.id))
            .ok_or_else(|| Error::Invalid(format!("unknown flow token: {t}")))?;
        ids.push(sid);
    }
    if ids.is_empty() {
        return Err(Error::Invalid("empty flow pattern".into()));
    }
    Ok(ids)
}
