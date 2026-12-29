use anyhow::{anyhow, bail, Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use codegraph_extract::{ExtractStats, Orchestrator};
use codegraph_graph::{parse_unified_diff, GraphIndex, SharedGraphIndex};
use codegraph_lint::engine::{evaluate, CheckScope};
use codegraph_lint::guide;
use codegraph_lint::index::build_index;
use codegraph_lint::packs;
use codegraph_lint::packs::Registry;
use codegraph_lint::policy;
use codegraph_lint::rhai::RhaiRuleLib;
use codegraph_mcp::CodegraphServer;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_hook::intel::Champion;
use codegraph_hook::Dialect;

#[cfg(feature = "fastembed")]
use codegraph_graph::warm_model_cache;

/// CLI: lifecycle (`init`/`deinit`), convention linter (`lint ...`), MCP server (`serve --mcp`).
/// Mọi query/interact đi qua MCP tools (`codegraph_search_symbol`, `codegraph_context`,
/// `codegraph_status`, …) — CLI không lặp lại các lệnh đọc index nữa.
#[derive(Parser, Debug)]
#[command(
    name = "codegraph",
    version,
    about = "Local-first code intelligence",
    disable_version_flag = true
)]
struct Cli {
    /// Workspace root (default: current dir).
    #[arg(long, global = true)]
    path: Option<Utf8PathBuf>,

    /// Print version.
    #[arg(short = 'v', long = "version", action = ArgAction::Version)]
    version: Option<bool>,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Initialize .codegraph/ in the current directory and index immediately.
    /// Pass --no-index to skip indexing.
    Init {
        #[arg(long, default_value_t = false, help = "Disable indexing")]
        no_index: bool,
        #[arg(
            long,
            default_value_t = true,
            help = "Show live progress bar during indexing"
        )]
        progress: bool,
        /// Also generate an AGENTS.md-style coding-workflow file for the given
        /// agent (claude, grok, codex, opencode, zcode, cursor, hermes,
        /// antigravity). Skipped if the file already exists with other content.
        #[arg(long)]
        agent: Option<String>,
        /// Skip installing Claude Code / Grok Build tool-enrichment hooks.
        #[arg(long, default_value_t = false)]
        no_hooks: bool,
        /// Enable the Stop-hook lint gate: runs `codegraph lint check --lint
        /// --fail-on required` on files the agent edited this turn. Requires
        /// `.codegraph/policy.toml` (run `codegraph lint init` first).
        #[arg(long, default_value_t = false)]
        lint_stop: bool,
    },
    /// Remove the .codegraph/ directory.
    Deinit,
    /// Remove generated index/data files inside .codegraph/ (db.sqlite,
    /// docs store, …) while keeping config.toml, version and .gitignore —
    /// the inverse of re-indexing: run `codegraph init` afterwards to rebuild.
    Clean,
    /// Team convention linter (`codegraph lint check|guide|policy|pack|init`).
    Lint {
        #[command(subcommand)]
        command: LintCmd,
        /// Pack registry (path or git URL) for the linter — overrides
        /// `CODEGRAPH_LINT_REGISTRY` / `~/.config/codegraph/lint.toml`.
        #[arg(long)]
        registry: Option<String>,
    },
    /// Register codegraph as an MCP server for an AI agent (e.g. Claude Code),
    /// so the agent can launch `codegraph serve --mcp`. Writes the agent's config
    /// (e.g. `~/.claude/settings.json`). After a Homebrew install, this points
    /// the agent at the brew-installed `codegraph`.
    Install {
        /// Target agent: claude (default), cursor, codex, opencode, hermes,
        /// antigravity, zcode, or `all`.
        #[arg(long, default_value = "claude")]
        target: String,
        /// Install globally (user home) instead of project-local.
        #[arg(long, default_value_t = false)]
        global: bool,
        /// Skip installing the bundled CodeGraph skills into the agent's
        /// skills directory (`.claude/skills`, `.codex/skills`).
        #[arg(long = "no-skills", default_value_t = false)]
        no_skills: bool,
    },
    /// Remove codegraph's MCP server registration from an AI agent.
    Uninstall {
        /// Target agent (same values as `install`).
        #[arg(long, default_value = "claude")]
        target: String,
        /// Remove the global (user-home) registration instead of project-local.
        #[arg(long, default_value_t = false)]
        global: bool,
    },
    /// Agent hook handler (Claude Code / Grok Build). Reads one hook payload
    /// from stdin and prints a decision or enrichment; always exits 0.
    #[command(hide = true)]
    Hook {
        /// Agent dialect (auto, claude, grok). Auto reads the payload keys.
        #[arg(long, default_value = "auto")]
        agent: String,
        /// Print the decision/enrichment trace to stderr.
        #[arg(long, default_value_t = false)]
        explain: bool,
    },
    /// Telemetry for the adaptive hook: report on logged events, join harness
    /// usage to episodes, prune old files, or export to Parquet.
    Telemetry {
        #[command(subcommand)]
        command: TelemetryCmd,
    },
    /// Adaptive intelligence engine: train/eval/promote/rollback/status the
    /// rule-based router. Runs offline on JSONL telemetry.
    Intel {
        #[command(subcommand)]
        command: IntelCmd,
    },
    /// Diagnose the environment: OS, codegraph version, whether the workspace is
    /// initialized, index stats, and external tools (git/tar) on PATH.
    Doctor,
    /// Write stub Rhai mocks (`fn <name>(args) { 0 }` + TODO) for callees of an
    /// entry that have no mock configured yet, into the first `[sandbox]
    /// mock_dirs` entry (default `sandbox/mocks/`). Existing files are never
    /// overwritten. Sandbox *runs* go through the MCP
    /// `codegraph_graphcode_sandbox` tool.
    Sandbox {
        /// Entry symbol id or name substring.
        entry: String,
        #[arg(
            long,
            default_value_t = false,
            help = "Write stub mocks for missing callees"
        )]
        scaffold_mocks: bool,
    },
    /// Pre-download an embedding model into the global cache (so semantic search
    /// works offline). Model is cached under `[embedding].cache_dir` (default
    /// `~/.cache/codegraph/embeddings`). Requires the `fastembed` feature.
    #[cfg(feature = "fastembed")]
    Embed {
        /// Model name/alias to download, e.g. "bge-small-en-v1.5" (default).
        #[arg(long, default_value = "bge-small-en-v1.5")]
        model: String,
        /// Cache directory (global). Default: ~/.cache/codegraph/embeddings.
        #[arg(long)]
        cache_dir: Option<String>,
    },
    /// Run as MCP server (stdio via `--mcp`, hoặc Streamable HTTP via `--http`).
    Serve {
        #[arg(long)]
        mcp: bool,
        /// Serve GraphQL HTTP API (on-prem Dashboard) tại `--addr` — không qua
        /// MCP. Endpoint `/graphql` (POST) + `/graphiql` (dev explorer). UI chủ
        /// động `init` workspace root; `--path` pre-bind nếu đã có `.codegraph/`.
        #[arg(long)]
        graphql: bool,
        /// Bật Mermaid diagram output (`codegraph_mermaid` ở MCP, `mermaid` ở
        /// GraphQL). Tắt → những entry này trả lỗi rõ ràng. Có nghĩa cho cả
        /// `--graphql` và `--mcp`/`--http`.
        #[arg(long)]
        mermaid: bool,
        /// Tắt web UI nhúng (mặc định BẬT khi `--graphql`): UI Svelte phục vụ
        /// tại `/`, gọi chính `/graphql`. Dùng `--no-web` để chỉ chạy API.
        #[arg(long = "no-web")]
        no_web: bool,
        /// Module UI được bật (lặp được, phân cách dấu phẩy). Mặc định = tất
        /// cả: explore, review, documents. Tắt module để thu gọn sidebar.
        #[arg(long = "ui-modules")]
        ui_modules: Vec<String>,
        /// Serve qua Streamable HTTP (POST/GET/DELETE + SSE) thay vì stdio —
        /// mount ở cả `/` và `/mcp`. Default bind 0.0.0.0:8123 (docker-friendly).
        #[arg(long)]
        http: bool,
        /// Địa chỉ bind cho `--http` (`HOST:PORT`).
        #[arg(long, default_value = "0.0.0.0:8123")]
        addr: std::net::SocketAddr,
        /// `Host` header được chấp nhận bởi `--http` (lặp được). Thêm IP hoặc
        /// hostname LAN để mở ngoài loopback (rmcp chặn host lạ chống DNS rebinding).
        #[arg(long = "allow-host")]
        allow_host: Vec<String>,
        /// Bỏ kiểm tra `Host` header cho `--http` (trusted LAN / docker) — chấp
        /// nhận mọi host. Không khuyến khích cho deployment công khai.
        #[arg(long = "allow-any-host")]
        allow_any_host: bool,
        /// Output format cho mọi response (Binance-style minimal):
        /// minimal (mặc định) = symbol thành mảng vị trí cố định; medium = giữ
        /// key, lược field có value mặc định. Ghi đè được theo session
        /// (codegraph_init {"format": ...}) và từng call (arg "format").
        #[arg(long, value_enum, default_value_t = OutputFormat::Minimal)]
        format: OutputFormat,
        /// Bật endpoint observability: `/health`, `/metrics`, `/metrics/prometheus`.
        #[arg(long = "enable-observability", default_value_t = true)]
        enable_observability: bool,
        /// API key cho HTTP MCP server (lặp được). Nếu set, yêu cầu header
        /// `Authorization: Bearer <key>` cho route MCP (`/` và `/mcp`).
        /// Health/metrics endpoints KHÔNG yêu cầu auth.
        #[arg(long = "api-key")]
        api_key: Vec<String>,
    },
}

/// `codegraph lint check` — runs the convention linter, the proof-contract
/// check, or both. `--lint` and `--spec` narrow it; with neither, both run.
///
/// The spec half is skipped silently when no `theory_files` are configured, so
/// existing `lint check` invocations keep their behavior.
#[allow(clippy::too_many_arguments)]
async fn check_dispatch(
    root: &Utf8Path,
    lint_only: bool,
    spec_only: bool,
    allow_unknown: bool,
    paths: Vec<PathBuf>,
    diff: Option<PathBuf>,
    format: OutFormat,
    fail_on: policy::Severity,
    registry: Option<&Registry>,
) -> Result<bool> {
    let (run_lint, run_spec) = match (lint_only, spec_only) {
        (true, false) => (true, false),
        (false, true) => (false, true),
        _ => (true, true),
    };

    let files = theory_files(root);
    let spec_configured = !files.is_empty();
    if spec_only && !spec_configured {
        bail!(
            "no theory files configured: set `theory_files` under `[proof]` in .codegraph/config.toml"
        );
    }
    let run_spec = run_spec && spec_configured;

    let lint_report = if run_lint {
        Some(lint_evaluate(root, paths, diff, registry).await?)
    } else {
        None
    };
    let spec_result = if run_spec {
        Some(spec_evaluate(root, &files, allow_unknown).await?)
    } else {
        None
    };

    // A single half keeps its historical output shape, including `--format json`.
    match (&lint_report, &spec_result) {
        (Some(report), None) => match format {
            OutFormat::Human => print_human(report),
            OutFormat::Json => println!("{}", serde_json::to_string_pretty(report)?),
        },
        (None, Some((entries, _))) => print_spec_results(entries, format == OutFormat::Json)?,
        (Some(report), Some((entries, _))) => match format {
            OutFormat::Human => {
                print_human(report);
                println!();
                print_spec_entries(entries);
            }
            OutFormat::Json => {
                let payload = serde_json::json!({
                    "lint": report,
                    "spec": spec_entries_json(entries),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            }
        },
        (None, None) => {}
    }

    let lint_failed = lint_report
        .as_ref()
        .is_some_and(|report| report.violations.iter().any(|v| v.severity >= fail_on));
    let spec_failed = spec_result.as_ref().is_some_and(|(_, failed)| *failed);
    Ok(lint_failed || spec_failed)
}

struct SpecCheckEntry {
    contract: String,
    file: Option<String>,
    line: Option<u32>,
    /// proved | refuted | unknown | error
    status: &'static str,
    vcs: usize,
    detail: Option<String>,
    reasons: Vec<String>,
    /// Resolved target definition, for ambiguous-name diagnostics.
    target: Option<String>,
    /// Resolved overload signature, if any.
    signature: Option<String>,
}

/// `codegraph lint contracts` — check vacuity of every contract in
/// `[proof] theory_files` without resolving symbols (so duplicate names are
/// fine). Syntactic checks always run; semantic checks need a solver.
async fn lint_contracts(
    root: &Utf8Path,
    format: OutFormat,
    require_solver: bool,
    _allow_unknown: bool,
) -> Result<()> {
    use codegraph_proof::solver::{make_solver_for, SolverConfig};
    use codegraph_proof::{SolverSelection, VacuityReport};

    let files = theory_files(root);
    let mut contracts = Vec::new();
    for rel in &files {
        let path = root.join(rel);
        let source =
            std::fs::read_to_string(&path).with_context(|| format!("reading theory file {rel}"))?;
        let parsed = codegraph_proof::theory::parse_file(&source)
            .map_err(|e| anyhow::anyhow!("{rel}: {}", e.message))?;
        contracts.extend(parsed.contracts);
    }

    let settings = codegraph_extract::ExtractConfig::load(root)
        .proof_settings()
        .unwrap_or_default();
    let selection = match settings.solver {
        codegraph_extract::ProofSolver::None => SolverSelection::None,
        codegraph_extract::ProofSolver::Z3 => SolverSelection::Z3,
    };
    let config = SolverConfig {
        timeout_ms: Some(settings.timeout_ms),
        rlimit: Some(settings.rlimit),
    };

    let mut entries = Vec::new();
    let mut failed = false;
    for contract in &contracts {
        if contract.coverage_only {
            entries.push((contract, VacuityReport::default(), true));
            continue;
        }
        let mut solver = make_solver_for(selection, config);
        let report = codegraph_proof::check_contract(contract, &[], solver.as_mut(), false);
        if report.is_vacuous() || (require_solver && !report.unknown.is_empty()) {
            failed = true;
        }
        entries.push((contract, report, false));
    }

    match format {
        OutFormat::Json => {
            let json: Vec<serde_json::Value> = entries
                .iter()
                .map(|(contract, report, coverage_only)| {
                    serde_json::json!({
                        "target": contract.target.path.join("::"),
                        "file": contract.target.file,
                        "signature": contract.signature,
                        "coverage_only": coverage_only,
                        "vacuous": report.is_vacuous(),
                        "issues": report.issues.iter().map(|i| i.as_str()).collect::<Vec<_>>(),
                        "checked": report.checked,
                        "unknown": report.unknown,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
        OutFormat::Human => {
            let mut vacuous = 0usize;
            let mut coverage_only_count = 0usize;
            for (contract, report, coverage_only) in &entries {
                let target = contract.target.path.join("::");
                if *coverage_only {
                    coverage_only_count += 1;
                    println!("✓ {target} — coverage-only");
                } else if report.is_vacuous() {
                    vacuous += 1;
                    println!("✗ {target} — vacuous");
                    for issue in &report.issues {
                        println!("  - {}", issue.as_str());
                    }
                } else if !report.unknown.is_empty() {
                    println!(
                        "? {target} — unchecked ({} solver unknown)",
                        report.unknown.len()
                    );
                } else {
                    println!("✓ {target} — non-vacuous");
                }
            }
            println!(
                "\n{} contract(s): {} vacuous, {} coverage-only, {} checked",
                entries.len(),
                vacuous,
                coverage_only_count,
                entries.len() - vacuous - coverage_only_count
            );
        }
    }

    if failed {
        bail!("contract vacuity check failed");
    }
    Ok(())
}

/// `[proof] theory_files` from `.codegraph/config.toml`.
fn theory_files(root: &Utf8Path) -> Vec<String> {
    codegraph_extract::ExtractConfig::load(root)
        .proof
        .theory_files
        .clone()
        .unwrap_or_default()
}

/// Verify every contract found in `files`. Returns the entries and whether the
/// run failed (refuted, unknown unless allowed, or an error per contract).
async fn spec_evaluate(
    root: &Utf8Path,
    theory_files: &[String],
    allow_unknown: bool,
) -> Result<(Vec<SpecCheckEntry>, bool)> {
    use codegraph_proof::{Claim, Param, ProofChecker, ProofInput, ProofStatus, Sort};

    let mut contracts = Vec::new();
    let mut obligations = Vec::new();
    for rel in theory_files {
        let path = root.join(rel);
        let source =
            std::fs::read_to_string(&path).with_context(|| format!("reading theory file {rel}"))?;
        let parsed = codegraph_proof::theory::parse_file(&source)
            .map_err(|e| anyhow::anyhow!("{rel}: {}", e.message))?;
        contracts.extend(parsed.contracts);
        obligations.extend(parsed.obligations);
    }

    if contracts.is_empty() {
        return Ok((Vec::new(), false));
    }

    let index = build_index(root).await?;
    let checker = ProofChecker::default();
    let mut entries: Vec<SpecCheckEntry> = Vec::new();
    let mut failed = false;

    for contract in &contracts {
        let mut entry = SpecCheckEntry {
            contract: contract.target.name().to_string(),
            file: None,
            line: None,
            status: "error",
            vcs: 0,
            detail: None,
            reasons: Vec::new(),
            target: Some(format!("{:?}", contract.target.path.join("::"))),
            signature: contract.signature.clone(),
        };

        // Coverage-only contracts are deliberately skipped: the engine cannot
        // express a clause for zero-arg/self-only functions yet.
        if contract.coverage_only {
            entry.status = "coverage_only";
            entries.push(entry);
            continue;
        }

        // Resolve the symbol the same way `codegraph_symbol` does: exact name,
        // then narrow to callable symbols, then report the candidates.
        let candidates: Vec<codegraph_core::Symbol> = index
            .list_symbols_by_kind(codegraph_core::SymbolKind::Function, 0, 0)
            .0
            .into_iter()
            .chain(
                index
                    .list_symbols_by_kind(codegraph_core::SymbolKind::Method, 0, 0)
                    .0,
            )
            .filter(|s| target_matches(&contract.target, contract.signature.as_deref(), s, &index))
            .collect();

        let Some(symbol) = candidates.first().cloned() else {
            if candidates.is_empty() {
                entry.detail = Some(format!(
                    "`{}` is not a function or method in the index",
                    entry.contract
                ));
            } else {
                let names: Vec<String> = candidates
                    .iter()
                    .map(|s| format!("{} (id {}, {}:{})", s.name, s.id, s.file, s.line))
                    .collect();
                entry.detail = Some(format!(
                    "`{}` is ambiguous; retry with id:\n  {}",
                    entry.contract,
                    names.join("\n  ")
                ));
            }
            entries.push(entry);
            failed = true;
            continue;
        };

        entry.file = Some(symbol.file.clone());
        entry.line = Some(symbol.line);

        let flow = match index.flow(symbol.id).await {
            Ok(flow) => flow,
            Err(e) => {
                entry.detail = Some(format!("flow unavailable: {e}"));
                entries.push(entry);
                failed = true;
                continue;
            }
        };

        // Parameters are indexed as symbols scoped to the function, so the
        // contract does not have to restate them.
        let params: Vec<Param> = index
            .function_scope(symbol.id)
            .map(|scope| {
                scope
                    .parameters
                    .into_iter()
                    .map(|p| Param {
                        name: p.name,
                        sort: Sort::Unknown,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let spec = match codegraph_proof::lower_contract(
            contract,
            &flow.chain,
            &flow.branch_labels,
            &params,
            &obligations,
        ) {
            Ok(spec) => spec,
            Err(e) => {
                entry.detail = Some(e.message);
                entries.push(entry);
                failed = true;
                continue;
            }
        };

        let mut input = ProofInput::new(Claim::Spec {
            entry_id: symbol.id,
        });
        input.file = Some(symbol.file.clone());
        input.spec = Some(spec);

        let output = match checker.check_with_flow(&input, &flow) {
            Ok(output) => output,
            Err(e) => {
                entry.detail = Some(format!("{e}"));
                entries.push(entry);
                failed = true;
                continue;
            }
        };

        let spec_proof = output.spec.as_ref();
        let status = spec_proof.map(|p| p.status).unwrap_or(output.status);
        entry.status = match status {
            ProofStatus::Proved => "proved",
            ProofStatus::Refuted => "refuted",
            ProofStatus::Unknown => "unknown",
        };
        entry.vcs = spec_proof
            .map(|p| p.vcs.iter().filter(|vc| vc.kind.is_obligation()).count())
            .unwrap_or(0);
        entry.reasons = spec_proof
            .map(|p| &p.completeness)
            .unwrap_or(&output.completeness)
            .reasons
            .iter()
            .map(|r| r.description().to_string())
            .collect();
        if matches!(status, ProofStatus::Refuted) {
            // Unknown verdicts only need their completeness reasons; repeating
            // the full structural report for every unknown contract floods the
            // agent's context window.
            entry.detail = output.report.as_deref().map(trim_proof_report);
        }

        if matches!(status, ProofStatus::Refuted)
            || (matches!(status, ProofStatus::Unknown) && !allow_unknown)
        {
            failed = true;
        }
        entries.push(entry);
    }

    Ok((entries, failed))
}

fn spec_entries_json(entries: &[SpecCheckEntry]) -> Vec<serde_json::Value> {
    entries
        .iter()
        .map(|entry| {
            serde_json::json!({
                "contract": entry.contract,
                "target": entry.target,
                "signature": entry.signature,
                "file": entry.file,
                "line": entry.line,
                "status": entry.status,
                "vcs": entry.vcs,
                "detail": entry.detail,
                "reasons": entry.reasons,
            })
        })
        .collect()
}

/// Resolve whether `symbol` matches `target`:
///
/// 1. name: `target.path.last()` == `symbol.name`;
/// 2. file anchor (if present): suffix match on `symbol.file`;
/// 3. module-only match: `target.path[..-1]` is a component-suffix of
///    `symbol.module_path` or `file_module_path(symbol.file)` (no owner type);
/// 4. owner match: if `target.path.len() >= 3`, `target.path[..-2]` is a
///    component-suffix of module_path and `target.path[-2]` matches
///    `symbol.type_name` or owner class via `symbol.scope_id`;
/// 5. signature: if present, matches `symbol.sig_key` after dropping all
///    whitespace.
fn target_matches(
    target: &codegraph_proof::contract::ContractTarget,
    signature: Option<&str>,
    symbol: &codegraph_core::Symbol,
    index: &codegraph_graph::GraphIndex,
) -> bool {
    // 1. name
    if target.path.is_empty() || target.name() != symbol.name {
        return false;
    }

    // 2. file anchor (if present): suffix match on `symbol.file`.
    if let Some(file) = &target.file {
        let rel = file.replace('\\', "/");
        if !symbol.file.ends_with(&rel) {
            return false;
        }
    }

    // 3+4. Try module-only then module+owner matching.
    let module_prefix_match = |prefix: &[&str]| -> bool {
        symbol.module_path.as_deref().is_some_and(|mp| {
            let comps: Vec<&str> = mp.split("::").collect();
            comps.len() >= prefix.len() && comps[comps.len() - prefix.len()..] == prefix[..]
        }) || {
            let fm = file_module_path(&symbol.file);
            let comps: Vec<&str> = fm.split("::").collect();
            comps.len() >= prefix.len() && comps[comps.len() - prefix.len()..] == prefix[..]
        }
    };

    // Module-only: path[:-1] is module prefix, no owner type.
    let module_only_prefix: Vec<&str> = target.path[..target.path.len() - 1]
        .iter()
        .map(|s| s.as_str())
        .collect();
    if module_prefix_match(&module_only_prefix) {
        // No owner to check.
    } else if target.path.len() >= 3 {
        // Module+owner: path[:-2] is module prefix, path[-2] is owner type.
        let module_prefix2: Vec<&str> = target.path[..target.path.len() - 2]
            .iter()
            .map(|s| s.as_str())
            .collect();
        if !module_prefix_match(&module_prefix2) {
            return false;
        }
        let owner = &target.path[target.path.len() - 2];
        let owner_matches = symbol.type_name.as_deref() == Some(owner)
            || index
                .symbol_by_id(symbol.scope_id)
                .is_some_and(|s| s.name == *owner || s.type_name.as_deref() == Some(owner));
        if !owner_matches {
            return false;
        }
    } else {
        return false;
    }

    // 5. signature overload
    if let Some(sig) = signature {
        let want = sig.replace([' ', '\t', '\n', '\r'], "");
        let have = symbol.sig_key.as_deref().unwrap_or("");
        if want != have {
            return false;
        }
    }
    true
}

/// Đồ án module từ path file: `crates/codegraph-lint/src/rhai.rs` →
/// `codegraph_lint::rhai`.
fn file_module_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let mut parts: Vec<String> = Vec::new();
    for seg in segments.iter().rev() {
        if seg.is_empty()
            || *seg == "src"
            || *seg == "lib.rs"
            || *seg == "main.rs"
            || *seg == "mod.rs"
        {
            continue;
        }
        if parts.is_empty() {
            // First segment from end: filename stem
            let name = seg.trim_end_matches(".rs").replace('-', "_");
            parts.push(name);
        } else if *seg == "crates" {
            // Keep the crate name
            parts.push("crates".to_string());
        } else {
            let name = seg.replace('-', "_");
            parts.push(name);
        }
    }
    parts.reverse();
    parts.join("::")
}

fn print_spec_results(entries: &[SpecCheckEntry], json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&spec_entries_json(entries))?
        );
    } else {
        print_spec_entries(entries);
    }
    Ok(())
}

fn print_spec_entries(entries: &[SpecCheckEntry]) {
    let mut proved = 0usize;
    let mut refuted = 0usize;
    let mut unknown = 0usize;
    let mut errors = 0usize;
    for entry in entries {
        match entry.status {
            "proved" => {
                proved += 1;
                println!("✓ {} — proved ({} VCs)", entry.contract, entry.vcs);
            }
            "coverage_only" => {
                println!("✓ {} — coverage-only", entry.contract);
            }
            "refuted" => {
                refuted += 1;
                println!("✗ {} — refuted", contract_location(entry));
                print_spec_detail(entry);
            }
            "unknown" => {
                unknown += 1;
                println!("? {} — unknown", contract_location(entry));
                for reason in &entry.reasons {
                    println!("  reason: {reason}");
                }
                print_spec_detail(entry);
            }
            _ => {
                errors += 1;
                println!("✗ {} — error", entry.contract);
                print_spec_detail(entry);
            }
        }
    }
    if refuted > 0 || unknown > 0 || errors > 0 {
        let mut parts = vec![format!("{proved} proved")];
        if refuted > 0 {
            parts.push(format!("{refuted} refuted"));
        }
        if unknown > 0 {
            parts.push(format!("{unknown} unknown"));
        }
        if errors > 0 {
            parts.push(format!("{errors} error"));
        }
        println!("\n{} contract(s): {}", entries.len(), parts.join(", "));
    }
}

fn contract_location(entry: &SpecCheckEntry) -> String {
    match (&entry.file, entry.line) {
        (Some(file), Some(line)) => format!("{} — {}:{}", entry.contract, file, line),
        (Some(file), None) => format!("{} — {}", entry.contract, file),
        _ => entry.contract.clone(),
    }
}

fn print_spec_detail(entry: &SpecCheckEntry) {
    let Some(detail) = &entry.detail else {
        return;
    };
    for line in detail.lines() {
        println!("  {line}");
    }
}

/// Drop the shared "This report describes structural evidence…" footer so a
/// list of refuted contracts does not repeat the same boilerplate N times.
fn trim_proof_report(report: &str) -> String {
    report
        .split("\n---\nThis report describes")
        .next()
        .unwrap_or(report)
        .trim_end()
        .to_string()
}

/// `codegraph lint <subcommand>` — convention linter over the workspace.
///
/// Config sources, in precedence order:
/// 1. `[lint]` in `.codegraph/config.toml` (threshold + selectors/test paths)
/// 2. `.codegraph/policy.toml` rules/packs (walked up from the workspace root)
/// 3. built-in defaults when neither exists.
async fn cmd_lint(root: &Utf8Path, command: LintCmd, registry: Option<&str>) -> Result<()> {
    let reg = packs::resolve_registry(registry).ok();
    match command {
        LintCmd::Check {
            lint,
            spec,
            allow_unknown,
            strict_spec,
            paths,
            diff,
            format,
            fail_on,
        } => {
            let failed = check_dispatch(
                root,
                lint,
                spec,
                allow_unknown || !strict_spec,
                paths,
                diff,
                format,
                fail_on,
                reg.as_ref(),
            )
            .await?;
            if failed {
                std::process::exit(1);
            }
            Ok(())
        }
        LintCmd::Coverage {
            paths,
            diff,
            format,
            fail_on,
        } => lint_coverage(root, paths, diff, format, fail_on, reg.as_ref()).await,
        LintCmd::Guide { path } => lint_guide(root, path, reg.as_ref()),
        LintCmd::Init { pack } => lint_init(root, pack.as_deref()),
        LintCmd::Policy => {
            let (p, _) = policy::load_policy(root.as_std_path());
            println!(
                "{}",
                toml::to_string_pretty(&p)
                    .unwrap_or_else(|_| "# (policy could not be serialized)".into())
            );
            Ok(())
        }
        LintCmd::Pack { command } => lint_pack(root, command, reg),
        LintCmd::Contracts {
            require_solver,
            allow_unknown,
            format,
        } => lint_contracts(root, format, require_solver, allow_unknown).await,
    }
}

/// Load `.codegraph/policy.toml` (walk-up from the workspace root), warn once
/// when absent, and merge pack includes. Shared by `check` and `coverage`.
fn load_lint_policy(
    root: &Utf8Path,
    registry: Option<&Registry>,
    warn_missing: bool,
) -> Result<codegraph_lint::policy::Policy> {
    let (mut pol, found) = policy::load_policy(root.as_std_path());
    if warn_missing && found.is_none() {
        eprintln!(
            "codegraph lint: no .codegraph/policy.toml found; using built-in defaults. \
             Run `codegraph lint init` to create one."
        );
    }
    packs::expand_includes(&mut pol, root.as_std_path(), registry)?;
    Ok(pol)
}

/// Evaluate the policy without printing. Shared by `lint check` and the
/// combined `lint check --lint/--spec` form.
async fn lint_evaluate(
    root: &Utf8Path,
    paths: Vec<PathBuf>,
    diff: Option<PathBuf>,
    registry: Option<&Registry>,
) -> Result<codegraph_lint::engine::CheckReport> {
    let pol = load_lint_policy(root, registry, true)?;
    let scope = build_scope(diff, paths)?;
    let index = build_index(root).await?;
    evaluate(&index, &scope, &pol, root.as_std_path()).await
}

/// Coverage measurement over a scope, shared by the `coverage` subcommand and
/// the threshold violation inside `check`.
async fn lint_coverage(
    root: &Utf8Path,
    paths: Vec<PathBuf>,
    diff: Option<PathBuf>,
    format: OutFormat,
    fail_on: policy::Severity,
    registry: Option<&Registry>,
) -> Result<()> {
    let pol = load_lint_policy(root, registry, false)?;
    // `[lint]` in `.codegraph/config.toml` is the merged config path; when
    // the policy file is absent, fall back to it.
    let cfg = pol
        .testing
        .coverage
        .clone()
        .or_else(|| codegraph_lint::config::load_coverage(root))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no [testing.coverage] section in the policy or `[lint]` in .codegraph/config.toml — \
                 see docs/codegraph-lint-coverage.md for the configuration guide"
            )
        })?;

    let scope = build_scope(diff, paths)?;
    let index = build_index(root).await?;
    let stats = codegraph_lint::coverage::measure(&index, &scope, &cfg, root.as_std_path()).await;

    match format {
        OutFormat::Human => print_coverage_human(&stats),
        OutFormat::Json => println!("{}", serde_json::to_string_pretty(&stats)?),
    }

    if !stats.met && pol.severity_of(codegraph_lint::policy::RULE_COVERAGE) >= fail_on {
        std::process::exit(1);
    }
    Ok(())
}

/// Build the evaluation scope from `--diff` / positional paths.
fn build_scope(diff: Option<PathBuf>, paths: Vec<PathBuf>) -> anyhow::Result<CheckScope> {
    if let Some(dp) = diff {
        let text = if dp.as_os_str() == "-" {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        } else {
            std::fs::read_to_string(&dp)?
        };
        let parsed =
            parse_unified_diff(&text).map_err(|e| anyhow::anyhow!("failed to parse diff: {e}"))?;
        Ok(CheckScope::Diff(parsed))
    } else if paths.is_empty() {
        Ok(CheckScope::All)
    } else {
        Ok(CheckScope::Paths(
            paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        ))
    }
}

fn print_coverage_human(stats: &codegraph_lint::coverage::CoverageStats) {
    match stats.threshold {
        Some(t) => println!(
            "Coverage: {}% ({} of {} logic functions tested) — threshold {t}%: {}",
            stats.percent,
            stats.covered,
            stats.total,
            if stats.met { "MET" } else { "NOT MET" }
        ),
        None => println!(
            "Coverage: {}% ({} of {} logic functions tested)",
            stats.percent, stats.covered, stats.total
        ),
    }
    if stats.uncovered.is_empty() {
        return;
    }
    println!("\nUncovered:");
    for u in &stats.uncovered {
        println!("  --> {}:{}  {}", u.file, u.line, u.symbol);
    }
}

fn lint_guide(root: &Utf8Path, path: Option<PathBuf>, registry: Option<&Registry>) -> Result<()> {
    let (mut p, _) = policy::load_policy(root.as_std_path());
    packs::expand_includes(&mut p, root.as_std_path(), registry)?;
    let lib = RhaiRuleLib::load(root.as_std_path(), &p.rhai.rule_dirs)
        .map_err(|e| {
            eprintln!("codegraph lint: warning: {e}");
        })
        .ok();
    if let Some(path) = path {
        println!("# conventions effective for: {}", path.display());
    }
    println!("{}", guide::render_guide(&p, lib.as_ref()));
    Ok(())
}

fn print_human(report: &codegraph_lint::engine::CheckReport) {
    if report.violations.is_empty() {
        println!("codegraph lint: no violations found.");
        return;
    }
    for v in &report.violations {
        println!("{}[{}]: {}", v.severity.as_label(), v.rule, v.message);
        println!("  --> {}:{}", v.file, v.line);
        println!("  hint: {}", v.fix_hint);
    }
    println!();
    let total: usize = report.summary.values().sum();
    let parts: Vec<String> = report
        .summary
        .iter()
        .map(|(k, n)| format!("{n} {k}"))
        .collect();
    println!("{total} violation(s): {}", parts.join(", "));
}

fn lint_init(root: &Utf8Path, pack: Option<&str>) -> Result<()> {
    let dir = root.join(".codegraph");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("policy.toml");
    if path.exists() {
        eprintln!(
            "codegraph lint: {} already exists; not overwriting.",
            path.as_str()
        );
    } else {
        std::fs::write(&path, guide::STARTER_POLICY)?;
        println!("codegraph lint: wrote {}", path.as_str());
    }
    println!("\nAdd this to AGENTS.md / CLAUDE.md so the LLM follows conventions:");
    println!("----");
    println!("{}", guide::AGENTS_SNIPPET);

    if let Some(name) = pack {
        println!();
        match packs::builtin_packs().iter().find(|p| p.name == name) {
            Some(pack) => packs::add_pack(root.as_std_path(), pack)?,
            None => {
                eprintln!("codegraph lint: unknown pack `{name}`");
                eprintln!("available packs:");
                for p in packs::builtin_packs() {
                    eprintln!("  {}", p.name);
                }
                std::process::exit(1);
            }
        }
    }
    Ok(())
}

fn lint_pack(root: &Utf8Path, command: PackCmd, registry: Option<Registry>) -> Result<()> {
    match command {
        PackCmd::List => {
            println!("Built-in packs:");
            for p in packs::builtin_packs() {
                println!("  {} — {}", p.name, p.description);
            }
            match &registry {
                Some(reg) => {
                    println!("\nRegistry packs ({}):", reg.describe());
                    for info in packs::list_registry_packs(reg)? {
                        let ver = info.version.map(|v| format!(" (v{v})")).unwrap_or_default();
                        println!("  {} — {}{}", info.name, info.description, ver);
                    }
                }
                None => {
                    println!(
                        "\n(No registry configured; set --registry, CODEGRAPH_LINT_REGISTRY, or \
                         ~/.config/codegraph/lint.toml to list registry packs.)"
                    );
                }
            }
            Ok(())
        }
        PackCmd::Add { name } => match packs::builtin_packs().iter().find(|p| p.name == name) {
            Some(pack) => packs::add_pack(root.as_std_path(), pack),
            None => {
                eprintln!("codegraph lint: unknown pack `{name}`");
                eprintln!("available packs:");
                for p in packs::builtin_packs() {
                    eprintln!("  {}", p.name);
                }
                std::process::exit(1);
            }
        },
        PackCmd::Pull { name } => {
            let reg = registry.ok_or_else(|| anyhow::anyhow!("no pack registry configured"))?;
            packs::pull_pack(&reg, &name)?;
            Ok(())
        }
        PackCmd::Update => {
            let reg = registry.ok_or_else(|| anyhow::anyhow!("no pack registry configured"))?;
            packs::update_registry(&reg)?;
            println!("codegraph lint: registry updated.");
            Ok(())
        }
    }
}

/// Subcommands of `codegraph lint`. `check`/`coverage` take the same
/// `paths… [--diff <file|->] [--format] [--fail-on]` flags.
#[derive(Subcommand, Debug)]
enum LintCmd {
    /// Evaluate the policy over the repository (whole repo, paths, or a diff).
    /// Also verifies proof contracts from `[proof] theory_files` — pass `--lint`
    /// or `--spec` to run only one half.
    Check {
        /// Run only the convention linter (skip proof contracts).
        #[arg(long)]
        lint: bool,
        /// Run only the proof-contract check (skip the linter).
        #[arg(long)]
        spec: bool,
        /// (spec) Exit 0 when a contract verdict is unknown; only refutations fail.
        #[arg(long)]
        allow_unknown: bool,
        /// (spec) Fail on `unknown` verdicts too. Default: unknown is reported
        /// but does not fail (call contracts / solver coverage may be incomplete).
        #[arg(long)]
        strict_spec: bool,
        /// File or directory paths to scope the check to (default: whole repo).
        paths: Vec<PathBuf>,
        /// Read a unified diff from a file path or `-` (stdin) and check only changed symbols.
        #[arg(long)]
        diff: Option<PathBuf>,
        /// Output format.
        #[arg(long, value_enum, default_value = "human")]
        format: OutFormat,
        /// Exit non-zero when a violation of at least this severity is found.
        #[arg(long, value_enum, default_value = "required")]
        fail_on: policy::Severity,
    },
    /// Estimate call-graph test coverage of the business logic (see
    /// docs/codegraph-lint-coverage.md). Uses `[testing.coverage]` in the policy
    /// or `[lint]` in `.codegraph/config.toml`.
    Coverage {
        /// File or directory paths to scope the measurement to (default: whole repo).
        paths: Vec<PathBuf>,
        /// Read a unified diff from a file path or `-` (stdin) and measure only changed symbols.
        #[arg(long)]
        diff: Option<PathBuf>,
        /// Output format.
        #[arg(long, value_enum, default_value = "human")]
        format: OutFormat,
        /// Exit non-zero when coverage is below the configured threshold.
        #[arg(long, value_enum, default_value = "info")]
        fail_on: policy::Severity,
    },
    /// Print the conventions pack an LLM should read before writing code.
    Guide {
        /// Optional path to show conventions effective for that area.
        path: Option<PathBuf>,
    },
    /// Write a starter `.codegraph/policy.toml` and print an AGENTS.md snippet.
    Init {
        /// Also install a built-in pack (e.g. `security`).
        #[arg(long)]
        pack: Option<String>,
    },
    /// Print the effective resolved policy as TOML.
    Policy,
    /// Check contract vacuity without resolving symbols: empty/`true`-only,
    /// tautological clauses, unsatisfiable preconditions. Uses the configured
    /// solver when available (Z3 requires `--features solver-z3`).
    Contracts {
        /// Fail when a contract cannot be checked because no solver is available.
        #[arg(long)]
        require_solver: bool,
        /// Accepted for symmetry with `check --spec`; contracts have no
        /// symbol-resolution verdicts to allow.
        #[arg(long)]
        allow_unknown: bool,
        /// Output format.
        #[arg(long, value_enum, default_value = "human")]
        format: OutFormat,
    },
    /// Manage built-in policy packs and the pack registry.
    Pack {
        #[command(subcommand)]
        command: PackCmd,
    },
}

#[derive(Subcommand, Debug)]
enum PackCmd {
    /// List built-in packs and (if a registry is configured) registry packs.
    List,
    /// Copy a built-in pack's scripts + fragment into `.codegraph/` (idempotent).
    Add {
        /// Pack name from `codegraph lint pack list`.
        name: String,
    },
    /// Pre-fetch a registry pack into the local cache (no files copied to repo).
    Pull {
        /// Pack name from `codegraph lint pack list`.
        name: String,
    },
    /// Refresh the registry cache (git pull; no-op for local path registries).
    Update,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum OutFormat {
    Human,
    Json,
}

/// Giá trị `--format` của CLI — map sang `codegraph_mcp::OutputStyle`.
#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
enum OutputFormat {
    #[default]
    Minimal,
    Medium,
}

impl OutputFormat {
    fn style(self) -> codegraph_mcp::OutputStyle {
        match self {
            Self::Minimal => codegraph_mcp::OutputStyle::Minimal,
            Self::Medium => codegraph_mcp::OutputStyle::Medium,
        }
    }
}

/// `codegraph telemetry <subcommand>`.
#[derive(Subcommand, Debug)]
enum TelemetryCmd {
    /// Summarize logged telemetry events (emit/skip, L0/L1/L2 distribution,
    /// bytes, skip reasons, hook p50/p95).
    Report {
        /// Only look at files newer than this many days.
        #[arg(long, default_value_t = 7)]
        since: u64,
        /// Group by: task | tool | level.
        #[arg(long, default_value = "level")]
        by: String,
        /// Output format: table | json.
        #[arg(long, default_value = "table")]
        format: String,
    },
    /// Read harness usage (`usage.json` / transcript JSONL) and append
    /// `episode_usage` events keyed by episode id.
    Join {
        /// Session id (Grok sessionId / harness CODEGRAPH_RUN_ID); empty = all.
        #[arg(long, default_value = "")]
        session: String,
        /// All telemetry directories under this root (default: cwd).
        #[arg(long)]
        root: Option<Utf8PathBuf>,
    },
    /// Prune telemetry files older than `--keep-days` or larger than cap.
    Prune {
        /// Keep files from the last N days.
        #[arg(long, default_value_t = 14)]
        keep_days: u64,
        /// Cap total telemetry bytes.
        #[arg(long, default_value = "64MB")]
        max_bytes: String,
    },
    /// Export telemetry JSONL to Parquet (needs `parquet` feature; otherwise
    /// writes a JSONL copy).
    Export {
        /// Output format: parquet | jsonl.
        #[arg(long, default_value = "jsonl")]
        format: String,
        /// Output path.
        #[arg(long, default_value = ".codegraph/telemetry/export")]
        out: Utf8PathBuf,
    },
}

/// `codegraph intel <subcommand>`.
#[derive(Subcommand, Debug)]
enum IntelCmd {
    /// Train the offline utility model from telemetry JSONL.
    Train {
        /// Input telemetry directory (default: .codegraph/telemetry).
        #[arg(long, default_value = ".codegraph/telemetry")]
        dir: Utf8PathBuf,
        /// Output champion path (default: .codegraph/intel/champion.json).
        #[arg(long, default_value = ".codegraph/intel/champion.json")]
        out: Utf8PathBuf,
    },
    /// Evaluate a champion against holdout (by repository).
    Eval {
        /// Champion path.
        #[arg(long, default_value = ".codegraph/intel/champion.json")]
        champion: Utf8PathBuf,
        /// Holdout telemetry directory.
        #[arg(long, default_value = ".codegraph/telemetry")]
        dir: Utf8PathBuf,
    },
    /// Promote a candidate to champion (atomic write, local-only).
    Promote {
        /// Candidate champion JSON path.
        candidate: Utf8PathBuf,
    },
    /// Roll back champion to the bundled rule policy.
    Rollback,
    /// Print champion version, train time, and holdout metric.
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("codegraph=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let root = match &cli.path {
        Some(p) => p.clone(),
        None => Utf8PathBuf::from_path_buf(std::env::current_dir()?)
            .map_err(|p| anyhow!("non-UTF8 cwd: {}", p.display()))?,
    };

    let cmd = match cli.cmd {
        Some(c) => c,
        None => {
            cmd_default(&root).await?;
            return Ok(());
        }
    };
    match cmd {
        Cmd::Init {
            no_index,
            progress,
            agent,
            no_hooks,
            lint_stop,
        } => {
            cmd_init(
                &root,
                !no_index,
                progress,
                agent.as_deref(),
                no_hooks,
                lint_stop,
            )
            .await
        }
        Cmd::Deinit => cmd_deinit(&root),
        Cmd::Clean => cmd_clean(&root),
        Cmd::Lint { command, registry } => cmd_lint(&root, command, registry.as_deref()).await,
        Cmd::Doctor => cmd_doctor(&root).await,
        Cmd::Sandbox {
            entry,
            scaffold_mocks,
        } => cmd_sandbox_scaffold(&root, &entry, scaffold_mocks).await,
        Cmd::Install {
            target,
            global,
            no_skills,
        } => cmd_install(&root, &target, global, no_skills),
        Cmd::Uninstall { target, global } => cmd_uninstall(&root, &target, global),
        Cmd::Hook { agent, explain } => cmd_hook(&root, &agent, explain).await,
        Cmd::Telemetry { command } => cmd_telemetry(&root, command).await,
        Cmd::Intel { command } => cmd_intel(&root, command).await,

        #[cfg(feature = "fastembed")]
        Cmd::Embed { model, cache_dir } => cmd_embed(&model, cache_dir.as_deref()).await,
        Cmd::Serve {
            mcp,
            graphql,
            mermaid,
            no_web,
            ui_modules,
            http,
            addr,
            allow_host,
            allow_any_host,
            format,
            enable_observability,
            api_key,
        } => {
            cmd_serve(
                &root,
                mcp,
                graphql,
                mermaid,
                no_web,
                ui_modules,
                http,
                addr,
                allow_host,
                allow_any_host,
                format.style(),
                enable_observability,
                api_key,
            )
            .await
        }
    }
}

/// Workspace đã init chưa — dấu hiệu là thư mục `.codegraph/` tồn tại (do
/// `codegraph init` tạo). Backend-agnostic: không phụ thuộc db file tồn tại
/// (lmdb dùng thư mục, redis không có file địa phương).
fn is_initialized(root: &Utf8Path) -> bool {
    codegraph_extract::project_dir(root).exists()
}

/// Đường dẫn có phải là gốc filesystem không (`/` trên Unix, `C:\` trên
/// Windows). Dùng để tránh bind workspace nhầm vào gốc ổ đĩa (MCP host thường
/// launch server từ `/`). Hoạt động cross-platform (không so sánh chuỗi `/`).
fn is_fs_root(p: &Utf8Path) -> bool {
    p.parent().is_none()
}

/// Không có subcommand → in help. Banner console cũ bị bỏ: giao diện chính giờ
/// là MCP (agent dùng `codegraph_init`/`codegraph_status` qua tools).
async fn cmd_default(_root: &Utf8Path) -> Result<()> {
    use clap::CommandFactory;
    Cli::command().print_help()?;
    println!();
    Ok(())
}

/// DSN (kèm scheme) của backend storage trong config — `None` = in-memory.
/// Chỉ dùng cho watcher (cần DSN string); RDBMS trả `None` (watcher không spawn).
fn storage_dsn(root: &Utf8Path) -> Option<String> {
    codegraph_extract::ExtractConfig::load(root).storage_dsn(root)
}

/// Mở index theo backend đã config (`StorageRoute` → `GraphIndex::open_route`).
async fn open_index(root: &Utf8Path) -> Result<GraphIndex> {
    // `.codegraph/` đã được init (có config) — lúc này storage route đã biết.
    // RDBMS cần repo_id (partition key) — sinh nếu thiếu (self-heal).
    let _ = codegraph_extract::ExtractConfig::ensure_repo_id(root);
    match codegraph_extract::ExtractConfig::load(root).storage_route(root) {
        Some(route) => Ok(GraphIndex::open_route(&route).await?),
        None => Ok(GraphIndex::in_memory()),
    }
}

/// Mở document graph theo config (`[docgraph]` + `[storage]`): dataset riêng
/// cho docs (mặc định `.codegraph/docs.sqlite` với sqlite), rebuild tries từ
/// storage. Dùng chung helper với MCP server.
async fn open_doc_graph(root: &Utf8Path) -> Result<codegraph_docs::DocumentGraph> {
    codegraph_extract::open_doc_graph(root)
        .await
        .map_err(|e| anyhow!("{e}"))
}

/// `codegraph init`: tạo `.codegraph/` + config, index ngay nếu `do_index`
/// (progress bar khi `show_progress`), rồi cài hook làm giàu output cho các
/// agent đã cài (Claude Code / Grok Build) trừ khi `no_hooks`.
async fn cmd_init(
    root: &Utf8Path,
    do_index: bool,
    show_progress: bool,
    agent: Option<&str>,
    no_hooks: bool,
    lint_stop: bool,
) -> Result<()> {
    let dir = codegraph_extract::init_project(root)?;
    eprintln!("initialized {}", dir);

    if lint_stop {
        let policy = root.join(".codegraph").join("policy.toml");
        if !policy.exists() {
            bail!(
                "--lint-stop requires {}; run `codegraph lint init` first",
                policy
            );
        }
        codegraph_extract::config::set_hook_lint_on_stop(root, true)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        eprintln!("• Stop lint gate enabled in .codegraph/config.toml");
    }
    let capabilities = codegraph_core::Capabilities {
        solver_z3: cfg!(feature = "solver-z3"),
        dynamic_modules: false,
    };
    for (graph, error) in
        codegraph_extract::ExtractConfig::load(root).plan_diagnostics(capabilities)
    {
        eprintln!("warning: {}: {error}", graph.as_str());
    }
    // RDBMS cần repo_id (partition key) — sinh ngẫu nhiên nếu thiếu (self-heal).
    let _ = codegraph_extract::ExtractConfig::ensure_repo_id(root);

    if let Some(agent) = agent {
        let root_buf = root.to_owned();
        match codegraph_installer::workflow::write_workflow(agent, &root_buf) {
            Ok(Some(path)) => eprintln!("workflow written → {}", path),
            Ok(None) => eprintln!(
                "• workflow skipped: {} exists with other content (kept as-is)",
                codegraph_installer::workflow::project_md_path(agent, &root_buf)
                    .expect("write_workflow validated agent")
            ),
            Err(e) => return Err(e),
        }
    }

    if do_index {
        let stats = index_all(root, show_progress).await?;
        eprintln!(
            "indexed {} files, {} symbols, {} chains, {} calls (skipped {})",
            stats.files, stats.symbols, stats.chains, stats.calls, stats.skipped
        );
    }
    ingest_configured_docs(root).await?;

    if !no_hooks {
        let binary = current_exe_path().unwrap_or_else(|_| Utf8PathBuf::from("codegraph"));
        let agents: Vec<&str> = match agent {
            Some(a) => vec![a],
            None => {
                // Detect which agent configs exist (project or home) and install
                // native hooks into each one, so the CodeGraph hook runs once
                // per tool call per agent instead of duplicating via compat
                // layers.
                let mut detected = Vec::new();
                let home = std::env::home_dir();
                let claude_home = home
                    .as_ref()
                    .map(|h| h.join(".claude").is_dir())
                    .unwrap_or(false);
                let grok_home = home
                    .as_ref()
                    .map(|h| h.join(".grok").is_dir())
                    .unwrap_or(false);
                let cursor_home = home
                    .as_ref()
                    .map(|h| h.join(".cursor").is_dir())
                    .unwrap_or(false);
                let codex_home = home
                    .as_ref()
                    .map(|h| h.join(".codex").is_dir())
                    .unwrap_or(false);
                let antig_home = home
                    .as_ref()
                    .map(|h| h.join(".gemini").join("antigravity").is_dir())
                    .unwrap_or(false);
                if root.join(".claude").is_dir() || claude_home {
                    detected.push("claude");
                }
                if root.join(".grok").is_dir() || grok_home {
                    detected.push("grok");
                }
                if root.join(".cursor").is_dir() || cursor_home {
                    detected.push("cursor");
                }
                if root.join(".codex").is_dir() || codex_home {
                    detected.push("codex");
                }
                if root.join(".agents").is_dir() || antig_home {
                    detected.push("antigravity");
                }
                if detected.is_empty() {
                    detected.push("claude");
                }
                detected
            }
        };
        match codegraph_installer::hooks::install_with_home(
            root,
            &binary,
            std::env::home_dir().as_deref(),
            Some(&agents),
        ) {
            Ok(paths) if !paths.is_empty() => {
                for path in paths {
                    eprintln!("hook config → {path}");
                }
                eprintln!(
                    "• hooks installed for: {}; trust the project in each agent before they run",
                    agents.join(", ")
                );
            }
            Ok(_) => eprintln!("• hooks: already installed (no changes)"),
            Err(e) => eprintln!("warning: hook installation failed: {e}"),
        }
    }
    Ok(())
}

/// Ingest các document khai báo trong `[docgraph] paths` của config.toml
/// (idempotent — doc trùng path được thay thế tại chỗ).
async fn ingest_configured_docs(root: &Utf8Path) -> Result<()> {
    let Some((_, files)) = codegraph_extract::ExtractConfig::load(root).doc_config(root) else {
        return Ok(());
    };
    if files.is_empty() {
        return Ok(());
    }
    let mut graph = open_doc_graph(root).await?;
    let bar = indicatif::ProgressBar::new(files.len() as u64);
    bar.set_style(
        indicatif::ProgressStyle::default_bar()
            .template("[{elapsed_precise}] [{wide_bar}] {pos}/{len} ({percent}%) {msg}")
            .expect("valid progress bar template")
            .progress_chars("#>-"),
    );
    let mut ingested = 0usize;
    for (path, format) in &files {
        bar.set_message(path.to_string());
        match graph.ingest_file(path.as_str(), format.as_deref()).await {
            Ok(_) => ingested += 1,
            Err(e) => {
                bar.suspend(|| eprintln!("doc ingest failed for {path}: {e}"));
            }
        }
        bar.inc(1);
    }
    bar.finish_and_clear();
    eprintln!("ingested {ingested}/{} documents", files.len());
    Ok(())
}

/// Full re-index: mở index theo backend config → `Orchestrator::index_all`
/// (ingest = full re-index).
async fn index_all(root: &Utf8Path, progress: bool) -> Result<ExtractStats> {
    let mut idx = open_index(root).await?;
    // Create progress bar if requested.
    let progress_bar = if progress {
        let bar = indicatif::ProgressBar::new(0);
        bar.set_style(
            indicatif::ProgressStyle::default_bar()
                .template("[{elapsed_precise}] [{wide_bar}] {pos}/{len} ({percent}%)")
                .expect("valid progress bar template")
                .progress_chars("#>-"),
        );
        Some(std::sync::Arc::new(bar))
    } else {
        None
    };
    Orchestrator::with_registry()
        .index_all(root, &mut idx, progress_bar)
        .await
        .map_err(Into::into)
}

/// `codegraph deinit`: xóa `.codegraph/` (đảo của `init`).
fn cmd_deinit(root: &Utf8Path) -> Result<()> {
    let dir = codegraph_extract::project_dir(root);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
        eprintln!("removed {}", dir);
    }
    Ok(())
}

/// `codegraph clean`: xoá dữ liệu index sinh ra trong `.codegraph/` (db.sqlite,
/// docs store, cache, …) nhưng giữ lại config.toml, policy.toml, rules/, packs/,
/// version và .gitignore — workspace vẫn initialized, chạy `codegraph init`
/// sau để index lại.
fn cmd_clean(root: &Utf8Path) -> Result<()> {
    // Author-edited config + lint policy survive a clean; generated index data
    // (db, docs store, caches) is what gets removed.
    const KEEP: [&str; 6] = [
        "config.toml",
        "policy.toml",
        "rules",
        "packs",
        "version",
        ".gitignore",
    ];
    let dir = codegraph_extract::project_dir(root);
    if !dir.exists() {
        eprintln!("no {dir} — nothing to clean");
        return Ok(());
    }
    let mut removed = 0usize;
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        if KEEP.contains(&entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
        removed += 1;
        eprintln!("removed {}", path.display());
    }
    eprintln!("cleaned {removed} item(s) in {dir} (config kept)");
    Ok(())
}

/// `codegraph sandbox <entry> --scaffold-mocks`: write stub Rhai mocks for
/// every callee of the entry that has none configured yet.
async fn cmd_sandbox_scaffold(root: &Utf8Path, entry: &str, scaffold_mocks: bool) -> Result<()> {
    if !scaffold_mocks {
        anyhow::bail!(
            "only --scaffold-mocks is supported on the CLI; run sandboxes via the MCP `codegraph_graphcode_sandbox` tool"
        );
    }
    let idx = open_index(root).await?;
    let report = codegraph_api::tools::scaffold_mocks(root, &idx, entry)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    println!("Entry: {} ({})", report.entry, report.entry_id);
    if report.created.is_empty() && report.already_present.is_empty() && report.skipped.is_empty() {
        println!("No missing mocks — the entry compiles against the configured mocks.");
        return Ok(());
    }
    for name in &report.created {
        println!("created stub {name}.rhai — replace the `0` with faithful behavior before trusting verdicts");
    }
    for name in &report.already_present {
        println!("already present (kept): {name}.rhai");
    }
    for name in &report.skipped {
        println!("skipped (not a valid Rhai identifier): {name}");
    }
    Ok(())
}

/// `codegraph doctor`: in báo cáo chẩn đoán môi trường để người dùng (và agent)
/// biết trạng thái hiện tại — đặc biệt hữu ích sau khi merge hỗ trợ Windows, vì
/// codegraph giờ chạy cross-platform và có thể register cho nhiều agent (Claude,
/// Cursor, Codex, …) với config path khác nhau trên mỗi OS.
async fn cmd_doctor(root: &Utf8Path) -> Result<()> {
    use std::env::consts::{ARCH, OS};

    let binary = current_exe_path().unwrap_or_else(|_| Utf8PathBuf::from("codegraph"));
    let initialized = is_initialized(root);

    println!("codegraph doctor");
    println!("================");
    println!("Platform      : {OS} / {ARCH}");
    println!("Version       : {}", env!("CARGO_PKG_VERSION"));
    println!("Executable    : {binary}");
    println!(
        "Workspace     : {}",
        if initialized {
            root.as_str().to_string()
        } else {
            "<not initialized>".to_string()
        }
    );

    if initialized {
        match open_index(root).await {
            Ok(idx) => {
                let s = idx.stats();
                println!(
                    "Index stats  : {} files, {} symbols, {} chains, {} edges",
                    s.files, s.symbols, s.chains, s.edges
                );
            }
            Err(e) => println!("Index stats  : <unavailable: {e}>"),
        }
    }

    // Proof config: which solver `codegraph_proof` specs resolve to and
    // whether this binary was built with the Z3 backend at all. A common
    // silent failure is replay_mode/solver=z3 set in config on a binary
    // built without the feature — every obligation then stays `unknown`.
    match codegraph_extract::ExtractConfig::load(root).proof_settings() {
        Ok(settings) => {
            let solver = match settings.solver {
                codegraph_extract::ProofSolver::Z3 if cfg!(feature = "solver-z3") => "z3",
                codegraph_extract::ProofSolver::Z3 => {
                    "z3 (binary built WITHOUT solver-z3 — obligations stay unknown; rebuild with --features solver-z3)"
                }
                codegraph_extract::ProofSolver::None => "none",
            };
            let replay = match settings.replay_mode {
                codegraph_extract::ReplayMode::Off => "off",
                codegraph_extract::ReplayMode::Policy => "policy",
                codegraph_extract::ReplayMode::Guided => "guided",
                codegraph_extract::ReplayMode::Auto => "auto",
            };
            println!("Proof solver   : {solver} (replay: {replay})");
        }
        Err(e) => println!("Proof solver   : <config error: {e}>"),
    }

    // External tools codegraph relies on. On Windows, native package managers
    // matter for install paths, so surface them too.
    #[cfg(target_os = "windows")]
    let tools: Vec<&str> = vec!["git", "tar", "r2"];
    #[cfg(not(target_os = "windows"))]
    let tools: Vec<&str> = vec!["git", "tar", "r2"];
    println!("Tools on PATH :");
    for t in tools {
        // radare2 doesn't support `--version` (it parses it as a file to open);
        // fall back to `-v` when `--version` fails.
        let version_flag = if t == "r2" { "-v" } else { "--version" };
        let ok = std::process::Command::new(t)
            .arg(version_flag)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        println!("  - {t:<8} : {}", if ok { "ok" } else { "missing" });
    }

    // MCP agent setup status: which agents are installed and whether they are
    // already wired to discover codegraph's tools. This is the cross-platform
    // "is my tool registered" check.
    println!("MCP agents   :");
    for t in codegraph_installer::registry() {
        for (scope, global) in [("global", true), ("project", false)] {
            let opts = codegraph_installer::InstallOpts {
                project_root: if global {
                    None
                } else {
                    Some(Utf8PathBuf::from(root))
                },
                global,
                binary_path: binary.clone(),
                home_dir: None,
            };
            match t.detect(&opts) {
                codegraph_installer::DetectStatus::NotFound => continue,
                codegraph_installer::DetectStatus::AlreadyConfigured => {
                    println!("  - {} [{}]: configured ✓", t.label(), scope);
                }
                codegraph_installer::DetectStatus::Found => {
                    println!(
                        "  - {} [{}]: agent present, codegraph NOT registered (run: codegraph install --target {} {})",
                        t.label(),
                        scope,
                        t.id(),
                        if global { "--global" } else { "" }
                    );
                }
            }
        }
    }

    Ok(())
}

/// Đường dẫn tuyệt đối tới binary `codegraph` đang chạy — dùng làm `command`
/// trong config MCP của agent (Claude/Cursor/…).
fn current_exe_path() -> Result<Utf8PathBuf> {
    Utf8PathBuf::from_path_buf(std::env::current_exe()?)
        .map_err(|p| anyhow!("non-UTF8 exe path: {}", p.display()))
}

/// Chọn target agent theo `--target` (`all` = mọi target trong registry tương
/// ứng với scope global/project).
fn select_targets(target: &str, global: bool) -> Vec<Arc<dyn codegraph_installer::AgentTarget>> {
    let all = if global {
        codegraph_installer::registry()
    } else {
        codegraph_installer::project_registry()
    };
    if target.eq_ignore_ascii_case("all") {
        return all;
    }
    all.into_iter().filter(|t| t.id() == target).collect()
}

/// Danh sách id target hợp lệ (dùng trong thông báo lỗi).
fn known_targets(global: bool) -> String {
    let all = if global {
        codegraph_installer::registry()
    } else {
        codegraph_installer::project_registry()
    };
    let mut ids: Vec<&str> = all.iter().map(|t| t.id()).collect();
    ids.push("all");
    ids.join(", ")
}

/// `codegraph install --target <agent> [--global]`: register codegraph làm MCP
/// server cho agent đã chọn, trỏ `command` vào binary hiện tại.
fn cmd_install(root: &Utf8Path, target: &str, global: bool, no_skills: bool) -> Result<()> {
    let binary_path = current_exe_path()?;
    let binary_for_hooks = binary_path.clone();
    let opts = codegraph_installer::InstallOpts {
        project_root: if global {
            None
        } else {
            Some(Utf8PathBuf::from(root))
        },
        global,
        binary_path,
        home_dir: None,
    };
    let targets = select_targets(target, global);
    if targets.is_empty() {
        anyhow::bail!(
            "unknown target '{target}' (known: {})",
            known_targets(global)
        );
    }
    for t in targets {
        match t.install(&opts)? {
            codegraph_installer::InstallReport::Installed(paths) => {
                eprintln!(
                    "✓ {}: installed → {}",
                    t.label(),
                    paths
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            codegraph_installer::InstallReport::Updated(paths) => {
                eprintln!(
                    "✓ {}: updated → {}",
                    t.label(),
                    paths
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            codegraph_installer::InstallReport::Unchanged => {
                eprintln!("• {}: already configured", t.label());
            }
            codegraph_installer::InstallReport::Skipped(reason) => {
                eprintln!("• {}: skipped ({reason})", t.label());
            }
        }
        if no_skills {
            continue;
        }
        if let Some(dir) = t.skills_dir(&opts) {
            let written = codegraph_installer::skills::install_skills(&dir)?;
            if written.is_empty() {
                eprintln!("• {}: skills already present ({dir})", t.label());
            } else {
                eprintln!("✓ {}: skills installed → {}", t.label(), dir);
            }
        }
    }
    // Install native hook configs for the selected agent(s).
    let agents: Vec<&str> = if target.eq_ignore_ascii_case("all") {
        vec!["claude", "grok", "cursor", "codex", "antigravity"]
    } else {
        vec![target]
    };
    let home = std::env::home_dir();
    let hook_result = if global {
        codegraph_installer::hooks::install_global(
            root,
            &binary_for_hooks,
            home.as_deref(),
            Some(&agents),
        )
    } else {
        codegraph_installer::hooks::install_with_home(
            root,
            &binary_for_hooks,
            home.as_deref(),
            Some(&agents),
        )
    };
    match hook_result {
        Ok(paths) => {
            for path in paths {
                eprintln!("✓ hooks → {path}");
            }
        }
        Err(e) => eprintln!("warning: hook installation failed: {e}"),
    }
    Ok(())
}

/// `codegraph uninstall --target <agent> [--global]`: gỡ registration MCP của
/// codegraph khỏi agent đã chọn (kèm skills codegraph đã cài).
fn cmd_uninstall(root: &Utf8Path, target: &str, global: bool) -> Result<()> {
    let binary_path = current_exe_path()?;
    let binary_for_hooks = binary_path.clone();
    let opts = codegraph_installer::InstallOpts {
        project_root: if global {
            None
        } else {
            Some(Utf8PathBuf::from(root))
        },
        global,
        binary_path,
        home_dir: None,
    };
    let targets = select_targets(target, global);
    if targets.is_empty() {
        anyhow::bail!(
            "unknown target '{target}' (known: {})",
            known_targets(global)
        );
    }
    for t in targets {
        match t.uninstall(&opts)? {
            codegraph_installer::InstallReport::Updated(paths) => {
                eprintln!(
                    "✓ {}: removed → {}",
                    t.label(),
                    paths
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            codegraph_installer::InstallReport::Unchanged => {
                eprintln!("• {}: not configured", t.label());
            }
            codegraph_installer::InstallReport::Skipped(reason) => {
                eprintln!("• {}: skipped ({reason})", t.label());
            }
            codegraph_installer::InstallReport::Installed(_) => unreachable!(),
        }
        if let Some(dir) = t.skills_dir(&opts) {
            let removed = codegraph_installer::skills::uninstall_skills(&dir)?;
            if !removed.is_empty() {
                eprintln!("✓ {}: skills removed → {}", t.label(), dir);
            }
        }
    }
    // Remove hook entries for the target agent too.
    let agents: Vec<&str> = if target.eq_ignore_ascii_case("all") {
        vec!["claude", "grok", "cursor", "codex", "antigravity"]
    } else {
        vec![target]
    };
    match codegraph_installer::hooks::uninstall(
        root,
        &binary_for_hooks,
        std::env::home_dir().as_deref(),
        Some(&agents),
        global,
    ) {
        Ok(paths) => {
            for path in paths {
                eprintln!("✓ hooks removed → {path}");
            }
        }
        Err(e) => eprintln!("warning: hook uninstall failed: {e}"),
    }
    Ok(())
}

/// Stable key for one hook event, or `None` when the harness gives us nothing
/// to correlate (in that case duplicate suppression is skipped).
fn hook_event_key(payload: &codegraph_hook::HookPayload) -> Option<String> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    payload.event.hash(&mut h);
    if let Some(id) = &payload.tool_call_id {
        payload.session_id.hash(&mut h);
        id.hash(&mut h);
        return Some(format!("{:016x}", h.finish()));
    }
    // Stop has no tool call id; a session can only stop once per turn.
    if payload.event.eq_ignore_ascii_case("Stop") {
        if let Some(sid) = &payload.session_id {
            sid.hash(&mut h);
            return Some(format!("{:016x}", h.finish()));
        }
    }
    None
}

/// Return false when another hook process already claimed this event.
///
/// The lock lives under `.codegraph/hooks/inflight/`; stale locks are pruned so
/// a crash cannot mute the hook forever.
fn claim_hook_event(root: &Utf8Path, payload: &codegraph_hook::HookPayload) -> bool {
    use std::fs::OpenOptions;
    use std::time::Duration;
    let Some(key) = hook_event_key(payload) else {
        return true;
    };
    let dir = root.join(".codegraph").join("hooks").join("inflight");
    if std::fs::create_dir_all(dir.as_std_path()).is_err() {
        return true;
    }
    let now = SystemTime::now();
    if let Ok(entries) = std::fs::read_dir(dir.as_std_path()) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age > Duration::from_secs(10))
                .unwrap_or(false);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let path = dir.join(format!("{key}.lock"));
    let window = Duration::from_secs(10);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.as_std_path())
    {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let fresh = std::fs::metadata(path.as_std_path())
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age < window)
                .unwrap_or(false);
            if !fresh {
                let _ = std::fs::remove_file(path.as_std_path());
            }
            !fresh
        }
        Err(_) => true,
    }
}

fn hook_dialect(agent: &str, payload: &codegraph_hook::HookPayload) -> Dialect {
    if agent.eq_ignore_ascii_case("auto") {
        // Cursor/Agents Window use camelCase event values; Claude/Grok/Codex use
        // PascalCase. The shared config commands run with `--agent auto`, so the
        // dialect follows the invoking harness regardless of which file fired.
        let camel = payload
            .event
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase());
        return if camel {
            Dialect::Cursor
        } else {
            Dialect::Grok
        };
    }
    Dialect::parse(agent).unwrap_or(Dialect::Claude)
}

/// `codegraph hook`: read one agent hook payload from stdin and emit a
/// decision (PreToolUse) or enrichment (PostToolUse). Always exits 0; any
/// failure is a silent pass-through.
async fn cmd_hook(root: &Utf8Path, agent: &str, explain: bool) -> Result<()> {
    let payload = match codegraph_hook::HookPayload::read_stdin() {
        Ok(p) => p,
        Err(e) => {
            if explain {
                eprintln!("codegraph hook: {e}");
            }
            return Ok(());
        }
    };
    if payload.is_empty() {
        return Ok(());
    }

    // Prefer the payload's workspace root when it is an initialized project;
    // otherwise fall back to the CLI root (cwd / --path).
    let payload_root = payload
        .root()
        .map(|p| Utf8PathBuf::from(p.as_str().to_string()));
    let root = match payload_root {
        Some(p) if is_initialized(&p) => p,
        _ => root.to_owned(),
    };
    if !is_initialized(&root) {
        return Ok(());
    }

    // Multiple hook sources (native config + compatibility layers) can deliver
    // the same event twice. The first claim wins; later copies exit silently.
    if !claim_hook_event(&root, &payload) {
        return Ok(());
    }

    if payload.event.eq_ignore_ascii_case("PreToolUse") {
        match codegraph_hook::decide_pretooluse(&root, &payload) {
            Ok(codegraph_hook::Action::Normalize(n)) => {
                let mut input = payload.tool_input.clone();
                if let Some(cmd) = n.command {
                    if let Some(obj) = input.as_object_mut() {
                        obj.insert("command".into(), Value::String(cmd));
                    } else {
                        input = json!({ "command": cmd });
                    }
                }
                if let Some(ti) = n.tool_input {
                    input = ti;
                }
                if explain {
                    for line in &n.explain {
                        eprintln!("{line}");
                    }
                }
                // Render the rewrite under the agent's native hook envelope.
                let agent = hook_dialect(agent, &payload);
                let out = agent
                    .render_pre(&payload.tool_name, &input)
                    .unwrap_or_else(|| {
                        json!({
                            "hookSpecificOutput": {
                                "hookEventName": "PreToolUse",
                                "updatedInput": input,
                            }
                        })
                    });
                println!("{out}");
            }
            Ok(_) => {}
            Err(e) => {
                if explain {
                    eprintln!("codegraph hook: {e}");
                }
            }
        }
        return Ok(());
    }

    if payload.event.eq_ignore_ascii_case("Stop") {
        return cmd_hook_stop(&root, &payload, agent, explain).await;
    }

    if !payload.event.eq_ignore_ascii_case("PostToolUse") {
        return Ok(());
    }

    // Track files the agent just edited so a later Stop gate can lint only
    // what changed this turn. File-editing tools only; shell edits are not
    // predictable here and are covered by CI instead.
    if let Some(file) = session_edit_file(&payload) {
        let session_id = payload.session_id.as_deref().unwrap_or("");
        let _ = record_session_edit(&root, session_id, &file);
    }

    let Some(mut result) = payload.tool_result.clone() else {
        return Ok(());
    };
    let output = collect_text(&result);
    // A missing binary costs the agent turns: it retries, then falls back to
    // `ls`/`sed`/`wc` guessing. Point at the graph (and at `grep`, which the
    // hook normalizes) before any index work.
    if let Some(bin) = missing_search_binary(&output) {
        let note = match bin {
            "rg" => {
                "CodeGraph: `rg` is not installed in this environment. \
             For literal text use codegraph_search_symbol({\"query\":\"<name>\"}), \
             or `command grep -rFn <pattern> <files>` (the hook normalizes `rg` to that). \
             For regex use codegraph_context({\"query\":\"<question>\"}) or \
             `command grep -rEn <pattern> <files>`; rg and grep regex differ, \
             so do not reuse an rg pattern verbatim."
            }
            "fd" => {
                "CodeGraph: `fd` is not installed in this environment. \
             Use codegraph_graphcode_files({\"path\":\"<dir>\"}), or \
             `command find <dir> -name <name>`."
            }
            "ag" => {
                "CodeGraph: `ag` is not installed in this environment. \
             Use codegraph_search_symbol({\"query\":\"<name>\"}), or \
             `command grep -rn <pattern> <files>`."
            }
            _ => {
                "CodeGraph: a search tool is not installed in this environment. \
             Prefer codegraph_search_symbol or codegraph_context."
            }
        };
        let out = json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": note,
            }
        });
        println!("{out}");
        return Ok(());
    }
    if output.is_empty() {
        // A search that found nothing is routine. An empty result from a search
        // that should have found something is an environment failure, and
        // recording it keeps those runs out of the hook's cost numbers.
        if codegraph_hook::decide::is_grep_command(&payload) {
            codegraph_hook::decide::log_skipped(&root, &payload, "", "empty_result");
        }
        return Ok(());
    }

    // A short shell search answers itself; deciding that here keeps the index
    // out of the hook process entirely.
    if let Some(reason) = codegraph_hook::decide::prescreen_skip(&root, &payload, &output) {
        if explain {
            eprintln!("codegraph hook: skipping enrichment ({reason})");
        }
        codegraph_hook::decide::log_skipped(&root, &payload, &output, reason);
        return Ok(());
    }
    if explain {
        eprintln!(
            "codegraph hook: event={} root={} output_len={}",
            payload.event,
            root,
            output.len()
        );
    }

    // Enrich from a usable index only. A stamp that cannot be read at all means
    // no file can be trusted; individual changed files are passed down so their
    // hits are skipped while unchanged files keep their blocks.
    let stale = match codegraph_hook::stamp::stale_files(&root) {
        Some(set) => set,
        None => {
            if explain {
                eprintln!(
                    "codegraph hook: index is stale or missing index.stamp — skipping enrichment"
                );
            }
            codegraph_hook::decide::log_skipped(&root, &payload, &output, "stale_index");
            return Ok(());
        }
    };
    if explain && !stale.is_empty() {
        eprintln!(
            "codegraph hook: {} file(s) changed since indexing — their hits stay unenriched",
            stale.len()
        );
    }

    let api = match open_graph_api(&root).await {
        Ok(api) => api,
        Err(e) => {
            if explain {
                eprintln!("codegraph hook: index unavailable: {e}");
            }
            return Ok(());
        }
    };

    let outcome =
        match codegraph_hook::decide_posttooluse(Arc::new(api), &root, &payload, &output, &stale)
            .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                if explain {
                    eprintln!("codegraph hook: enrichment failed: {e}");
                }
                return Ok(());
            }
        };

    let Some(outcome) = outcome else {
        return Ok(());
    };

    match outcome {
        codegraph_hook::Outcome::Pass => Ok(()),
        codegraph_hook::Outcome::Enrich { block } => {
            // Render the enrichment under the agent's native hook envelope.
            let agent = hook_dialect(agent, &payload);
            let Some(out) = agent.render_post(&payload.tool_name, &block, &result) else {
                return Ok(());
            };
            println!("{out}");
            Ok(())
        }
        codegraph_hook::Outcome::Hijack { text, orig_bytes } => {
            if explain {
                eprintln!(
                    "codegraph hook: hijack output ({orig_bytes} bytes -> {} bytes)",
                    text.len()
                );
            }
            let truncated = result
                .as_object()
                .map(|m| {
                    m.get("toolResultTruncated")
                        .or_else(|| m.get("tool_response_truncated"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .unwrap_or(false);

            // Hijack is only meaningful when we can actually replace the model-facing
            // text. If we cannot echo back (truncated or unknown shape), fall back to
            // enrichment so nothing disappears silently — and record that hijack failed.
            if truncated {
                let out = json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "additionalContext": "CodeGraph hijack failed: result truncated, showing full output.",
                    }
                });
                println!("{out}");
                return Ok(());
            }

            if replace_text(&mut result, &text) {
                let out = json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "updatedToolOutput": result,
                    }
                });
                println!("{out}");
            } else {
                let out = json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "additionalContext": format!("CodeGraph replaced {orig_bytes} bytes of output; shape could not be echoed. Full text: rg -F <pattern> <files>"),
                    }
                });
                println!("{out}");
            }
            Ok(())
        }
    }
}

/// Rewrite the model-facing text inside `result` with `text`.
///
/// Walks the same text-holding fields as [`append_text`] so the replacement
/// lands where the model actually reads it. Returns false when no suitable
/// field exists.
fn replace_text(value: &mut Value, text: &str) -> bool {
    match value {
        Value::String(s) => {
            *s = text.to_string();
            true
        }
        Value::Array(items) => items.iter_mut().any(|v| replace_text(v, text)),
        Value::Object(map) => {
            const KEYS: &[&str] = &[
                "output_for_prompt",
                "stdout",
                "output",
                "content",
                "text",
                "result",
            ];
            for key in KEYS {
                if let Some(v) = map.get_mut(*key) {
                    if replace_text(v, text) {
                        return true;
                    }
                }
            }
            for v in map.values_mut() {
                if replace_text(v, text) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Search binary a shell could not find, when the error output names one.
///
/// Matches the shells' own wording (`zsh: command not found: rg`,
/// `bash: rg: command not found`, `/bin/sh: 1: rg: not found`) rather than a
/// bare "not found", which would also match ordinary file paths.
fn missing_search_binary(output: &str) -> Option<&'static str> {
    const BINS: [&str; 3] = ["rg", "fd", "ag"];
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        let lower = lower.trim_start();
        // Only shell diagnostics count. Prose that quotes the wording (docs,
        // tests, a hook's own notes) must not trigger a note about the run.
        let shell_diag = lower.starts_with("zsh:")
            || lower.starts_with("bash:")
            || lower.starts_with("sh:")
            || lower.starts_with("/bin/sh:")
            || lower.starts_with("/bin/zsh:")
            || lower.starts_with("command not found");
        if !shell_diag {
            continue;
        }
        for bin in BINS {
            if (lower.contains("command not found")
                && (lower.ends_with(bin) || lower.contains(&format!(": {bin}: command not found"))))
                || lower.contains(&format!("{bin}: not found"))
                || lower.contains(&format!("not found: {bin}"))
                || (lower.contains(bin) && lower.contains("no such file"))
            {
                return Some(bin);
            }
        }
    }
    None
}

/// Best-effort check that an event timestamp is inside the window.
fn within_since(ts: &str, cutoff_secs: u64) -> bool {
    match codegraph_hook::telemetry::parse_iso8601(ts) {
        Some(secs) => secs >= cutoff_secs,
        // Unparseable timestamp: keep the event rather than silently dropping it.
        None => true,
    }
}

/// Parse a human size like "64MB", "1GB", "500k".
fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim();
    let (num, unit) = if let Some(rest) = s.strip_suffix("KB") {
        (rest.parse::<f64>()?, 1_000)
    } else if let Some(rest) = s.strip_suffix("MB") {
        (rest.parse::<f64>()?, 1_000_000)
    } else if let Some(rest) = s.strip_suffix("GB") {
        (rest.parse::<f64>()?, 1_000_000_000)
    } else {
        (s.parse::<f64>()?, 1)
    };
    Ok((num * unit as f64) as u64)
}

/// `codegraph telemetry report`: summarize logged telemetry events.
async fn cmd_telemetry_report(root: &Utf8Path, since: u64, _by: &str, format: &str) -> Result<()> {
    let telemetry_dir = root.join(".codegraph").join("telemetry");
    if !telemetry_dir.exists() {
        println!("no telemetry directory at {telemetry_dir}");
        return Ok(());
    }
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() - since * 86400)
        .unwrap_or(0);

    let mut total = 0u64;
    let mut emit = 0u64;
    let mut skip = 0u64;
    let mut bytes: u64 = 0;
    let mut levels: HashMap<String, u64> = HashMap::new();
    let mut reasons: HashMap<String, u64> = HashMap::new();
    let mut hook_ms: Vec<u64> = Vec::new();

    for entry in std::fs::read_dir(telemetry_dir.as_std_path())? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("events-") || !name.ends_with(".jsonl") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            if line.is_empty() {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let event = ev.get("event").and_then(Value::as_str).unwrap_or("");
            if event != "enrichment_decision" {
                continue;
            }
            let ts = ev.get("ts").and_then(Value::as_str).unwrap_or("");
            if !within_since(ts, cutoff) {
                continue;
            }
            let decision = ev.get("decision").and_then(Value::as_object);
            let level = decision
                .and_then(|d| d.get("level").and_then(Value::as_str))
                .unwrap_or("?");
            let reasons_arr = decision
                .and_then(|d| d.get("reasons").and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            let cost = ev.get("cost").and_then(Value::as_object);
            let block_bytes = cost
                .and_then(|c| c.get("block_bytes").and_then(Value::as_u64))
                .unwrap_or(0);
            let hook_m = cost
                .and_then(|c| c.get("hook_ms").and_then(Value::as_u64))
                .unwrap_or(0);

            total += 1;
            if level == "L0" {
                skip += 1;
            } else {
                emit += 1;
            }
            bytes = bytes.saturating_add(block_bytes);
            *levels.entry(level.to_string()).or_insert(0) += 1;
            hook_ms.push(hook_m);
            for r in reasons_arr.iter() {
                if let Some(s) = r.as_str() {
                    *reasons.entry(s.to_string()).or_insert(0) += 1;
                }
            }
        }
    }

    hook_ms.sort_unstable();
    let p50 = hook_ms.get(hook_ms.len() / 2).copied().unwrap_or(0);
    let p95 = hook_ms
        .get(((hook_ms.len() as f64) * 0.95) as usize)
        .copied()
        .unwrap_or(0);

    match format {
        "json" => {
            let out = json!({
                "total": total,
                "emit": emit,
                "skip": skip,
                "bytes": bytes,
                "levels": levels,
                "reasons": reasons,
                "hook_ms_p50": p50,
                "hook_ms_p95": p95,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        _ => {
            println!("telemetry report (last {since} days)");
            println!("  total decisions: {total}");
            println!("  emit: {emit}   skip: {skip}   bytes: {bytes}");
            println!("  hook p50/p95 ms: {p50} / {p95}");
            println!("  levels:");
            for (l, c) in &levels {
                println!("    {l}: {c}");
            }
            println!("  skip reasons:");
            for (r, c) in &reasons {
                println!("    {r}: {c}");
            }
        }
    }
    Ok(())
}

/// `codegraph telemetry join`: append `episode_usage` from harness usage.
async fn cmd_telemetry_join(root: &Utf8Path, session: &str) -> Result<()> {
    let usage_path = root.join(".codegraph").join("sessions");
    let _ = (session, usage_path);
    println!("telemetry join: not yet wired to Grok usage.json (P0 stores events only)");
    Ok(())
}

/// `codegraph telemetry prune`: remove old telemetry files.
fn cmd_telemetry_prune(root: &Utf8Path, keep_days: u64, max_bytes: &str) -> Result<()> {
    let telemetry_dir = root.join(".codegraph").join("telemetry");
    if !telemetry_dir.exists() {
        println!("no telemetry directory at {telemetry_dir}");
        return Ok(());
    }
    let max = parse_size(max_bytes)?;
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() - keep_days * 86400)
        .unwrap_or(0);

    let mut removed = 0u64;
    let mut freed = 0u64;
    for entry in std::fs::read_dir(telemetry_dir.as_std_path())? {
        let entry = entry?;
        let path = entry.path();
        let md = entry.metadata()?;
        let age = md.modified()?.duration_since(UNIX_EPOCH)?.as_secs();
        let len = md.len();
        let stale = age < cutoff || (removed == 0 && freed + len > max);
        if stale {
            let _ = std::fs::remove_file(&path);
            removed += 1;
            freed = freed.saturating_add(len);
        }
    }
    println!("pruned {removed} file(s), freed {freed} bytes");
    Ok(())
}

/// `codegraph telemetry export`: write JSONL copy.
async fn cmd_telemetry_export(root: &Utf8Path, format: &str, out: &Utf8Path) -> Result<()> {
    let telemetry_dir = root.join(".codegraph").join("telemetry");
    if !telemetry_dir.exists() {
        println!("no telemetry directory at {telemetry_dir}");
        return Ok(());
    }
    let _ = std::fs::create_dir_all(out.parent().unwrap_or(out));
    let mut out_file = std::fs::File::create(out.as_std_path())?;
    let mut written = 0u64;
    for entry in std::fs::read_dir(telemetry_dir.as_std_path())? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("events-") || !name.ends_with(".jsonl") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            if line.is_empty() {
                continue;
            }
            writeln!(out_file, "{line}")?;
            written += 1;
        }
    }
    println!("exported {written} event(s) to {out} (format {format})");
    Ok(())
}

/// `codegraph telemetry <subcommand>` dispatcher.
async fn cmd_telemetry(root: &Utf8Path, command: TelemetryCmd) -> Result<()> {
    match command {
        TelemetryCmd::Report { since, by, format } => {
            let _ = by;
            cmd_telemetry_report(root, since, &by, &format).await
        }
        TelemetryCmd::Join { session, root: r } => {
            let target = r.unwrap_or_else(|| root.to_path_buf());
            cmd_telemetry_join(&target, &session).await
        }
        TelemetryCmd::Prune {
            keep_days,
            max_bytes,
        } => cmd_telemetry_prune(root, keep_days, &max_bytes),
        TelemetryCmd::Export { format, out } => cmd_telemetry_export(root, &format, &out).await,
    }
}

/// `codegraph intel train`: read telemetry JSONL, join decisions to outcomes
/// by run/episode, fit online logistic regression per action, write champion.
async fn cmd_intel_train(dir: Utf8PathBuf, out: Utf8PathBuf) -> Result<()> {
    let telemetry_dir = dir.join("telemetry");
    if !telemetry_dir.exists() {
        bail!("no telemetry directory at {telemetry_dir}");
    }

    let mut events: Vec<serde_json::Value> = Vec::new();
    for entry in std::fs::read_dir(&telemetry_dir)? {
        let entry = entry?;
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "jsonl" {
            continue;
        }
        for line in std::fs::read_to_string(&path)?.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                events.push(v);
            }
        }
    }

    if events.is_empty() {
        bail!("no telemetry events found in {telemetry_dir}");
    }

    // Collect outcomes keyed by (run_id, episode_id).
    let mut outcomes: HashMap<(String, u64), serde_json::Value> = HashMap::new();
    for ev in &events {
        let payload = match ev.get("payload") {
            Some(p) => p,
            None => continue,
        };
        if payload.get("event").and_then(Value::as_str) != Some("episode_outcome") {
            continue;
        }
        let eo = match payload.get("episode_outcome") {
            Some(e) => e,
            None => continue,
        };
        let run = match eo.get("run").and_then(Value::as_object) {
            Some(r) => r.clone(),
            None => continue,
        };
        let run_id = run
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let episode_id = run.get("episode_id").and_then(Value::as_u64).unwrap_or(0);
        outcomes.insert((run_id, episode_id), eo.clone());
    }

    let mut samples: Vec<(Vec<f64>, u32, f64)> = Vec::new();
    let sigmoid = |z: f64| 1.0 / (1.0 + (-z).exp());

    for ev in &events {
        let payload = match ev.get("payload") {
            Some(p) => p,
            None => continue,
        };
        if payload.get("event").and_then(Value::as_str) != Some("enrichment_decision") {
            continue;
        }
        let ed = match payload.get("enrichment_decision") {
            Some(e) => e.clone(),
            None => continue,
        };
        let run = match ed.get("run").and_then(Value::as_object) {
            Some(r) => r.clone(),
            None => continue,
        };
        let decision = match ed.get("decision").and_then(Value::as_object) {
            Some(d) => d.clone(),
            None => continue,
        };
        let features = match ed.get("features").and_then(Value::as_array) {
            Some(f) => f.clone(),
            None => continue,
        };
        let run_id = run
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let episode_id = run.get("episode_id").and_then(Value::as_u64).unwrap_or(0);
        let level = decision
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("L1");
        let action: u32 = match level {
            "L0" => 0,
            "L1" => 1,
            "L2" => 2,
            _ => 1,
        };
        let feats: Vec<f64> = features.iter().filter_map(|v| v.as_f64()).collect();
        if feats.len() != 44 {
            continue;
        }
        let reward = outcomes
            .get(&(run_id.clone(), episode_id))
            .and_then(|eo| eo.get("verify").and_then(Value::as_object))
            .and_then(|v| v.get("tests_passed").and_then(Value::as_bool))
            .map(|ok| if ok { 1.0 } else { 0.0 })
            .unwrap_or(0.5);
        samples.push((feats, action, reward));
    }

    if samples.is_empty() {
        bail!("no enrichment_decision samples with outcomes found");
    }

    // Online logistic regression per action, one pass over samples.
    let mut weights: HashMap<u32, Vec<f64>> = HashMap::new();
    let lr = 0.05;
    for action in 0..=2u32 {
        weights.insert(action, vec![0.0; 44]);
    }
    for (feats, action, reward) in &samples {
        let w = weights.get_mut(action).unwrap();
        let z: f64 = w.iter().zip(feats.iter()).map(|(wi, fi)| wi * fi).sum();
        let p = sigmoid(z);
        let grad = (reward - p) * lr;
        for (wi, fi) in w.iter_mut().zip(feats.iter()) {
            *wi += grad * fi;
        }
    }

    let holdout_cost = None;
    let champion = Champion {
        version: "rules-0".to_string(),
        trained_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        weights,
        holdout_cost_per_success: holdout_cost,
        episodes: samples.len() as u64,
    };

    let out_parent = out.parent().unwrap_or(&out).to_path_buf();
    std::fs::create_dir_all(&out_parent)?;
    let text = serde_json::to_string_pretty(&champion)?;
    std::fs::write(&out, text)?;
    println!("intel train: {} samples, champion → {}", samples.len(), out);
    Ok(())
}

/// `codegraph intel eval`: evaluate champion vs rule table on holdout.
async fn cmd_intel_eval(champion: Utf8PathBuf, dir: Utf8PathBuf) -> Result<()> {
    let _ = (champion, dir);
    println!("intel eval: not yet implemented (P2)");
    Ok(())
}

/// `codegraph intel promote`: promote candidate to champion (atomic).
fn cmd_intel_promote(candidate: Utf8PathBuf) -> Result<()> {
    let content = std::fs::read_to_string(&candidate)?;
    let dir = candidate.parent().unwrap_or(&candidate);
    let champion = dir.join("champion.json");
    let tmp = champion.with_extension("tmp");
    std::fs::write(tmp.as_std_path(), &content)?;
    std::fs::rename(tmp.as_std_path(), champion.as_std_path())?;
    println!("promoted {candidate} -> {champion}");
    Ok(())
}

/// `codegraph intel rollback`: remove champion so router falls back to rules.
fn cmd_intel_rollback(dir: &Utf8Path) -> Result<()> {
    let champion = dir.join("champion.json");
    let _ = std::fs::remove_file(&champion);
    println!("rolled back champion; router uses rule policy");
    Ok(())
}

/// `codegraph intel status`: print champion info.
fn cmd_intel_status(dir: &Utf8Path) -> Result<()> {
    let champion = dir.join("champion.json");
    match std::fs::read_to_string(&champion) {
        Ok(c) => {
            let v: Value = serde_json::from_str(&c)?;
            println!("champion: {}", serde_json::to_string_pretty(&v)?);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("no champion; router uses rule policy");
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// `codegraph intel <subcommand>` dispatcher.
async fn cmd_intel(root: &Utf8Path, command: IntelCmd) -> Result<()> {
    let intel_dir = root.join(".codegraph").join("intel");
    match command {
        IntelCmd::Train { dir, out } => cmd_intel_train(dir, out).await,
        IntelCmd::Eval { champion, dir } => cmd_intel_eval(champion, dir).await,
        IntelCmd::Promote { candidate } => cmd_intel_promote(candidate),
        IntelCmd::Rollback => cmd_intel_rollback(&intel_dir),
        IntelCmd::Status => cmd_intel_status(&intel_dir),
    }
}

/// Build a `GraphApi` for the workspace's configured storage route.
async fn open_graph_api(root: &Utf8Path) -> Result<codegraph_api::GraphApi> {
    let _ = codegraph_extract::ExtractConfig::ensure_repo_id(root);
    let route = codegraph_extract::ExtractConfig::load(root).storage_route(root);
    let shared = SharedGraphIndex::open_route(route).await?;
    Ok(codegraph_api::GraphApi::new_with_index(Arc::new(shared)))
}

/// Collect model-facing text from a tool result (string, object, or array).
fn collect_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(collect_text)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            const KEYS: &[&str] = &[
                "output_for_prompt",
                "stdout",
                "output",
                "content",
                "text",
                "result",
            ];
            for key in KEYS {
                if let Some(v) = map.get(*key) {
                    let text = collect_text(v);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            // Last resort: concatenate string fields.
            let mut out = String::new();
            for v in map.values() {
                let text = collect_text(v);
                if !text.is_empty() {
                    out.push_str(&text);
                    out.push('\n');
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// True when any of `paths` is modified (tracked diff vs HEAD) or untracked.
/// Used by the Stop gate to detect agent edits to the lint policy/config.
fn git_changed(root: &Utf8Path, paths: &[&str]) -> bool {
    let tracked = std::process::Command::new("git")
        .args(["diff", "--name-only", "HEAD", "--"])
        .args(paths)
        .current_dir(root)
        .output();
    if let Ok(out) = tracked {
        if !out.stdout.is_empty() {
            return true;
        }
    }
    let untracked = std::process::Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard", "--"])
        .args(paths)
        .current_dir(root)
        .output();
    untracked.map(|out| !out.stdout.is_empty()).unwrap_or(false)
}

/// `codegraph hook` Stop gate.
///
/// Runs when the agent is about to finish a turn. Blocks (`{"decision":
/// "block", "reason": …}` on stdout, exit 0) when any edited in-scope file
/// still lacks a proof contract at severity `required` or higher. Fail-open on
/// any infrastructure error so the agent can always finish its turn.
async fn cmd_hook_stop(
    root: &Utf8Path,
    payload: &codegraph_hook::HookPayload,
    agent: &str,
    explain: bool,
) -> Result<()> {
    // Already blocking once this turn — don't repeat forever.
    if payload.stop_hook_active {
        if explain {
            eprintln!("codegraph hook: stop already active this turn — allow");
        }
        return Ok(());
    }

    // Grok fires an observe-only Stop at session end (reason == "end_turn").
    // Claude Code does not send `reason` on Stop; absence means allow here.
    if let Some(reason) = &payload.stop_reason {
        if reason != "end_turn" {
            if explain {
                eprintln!(
                    "codegraph hook: Stop reason {:?} is not a gate — allow",
                    reason
                );
            }
            return Ok(());
        }
    }

    // Opt-in via [hooks] lint_on_stop in .codegraph/config.toml.
    let hooks = codegraph_hook::config::load(&root.to_path_buf()).0;
    if !hooks.lint_on_stop {
        if explain {
            eprintln!("codegraph hook: [hooks] lint_on_stop is disabled — allow");
        }
        return Ok(());
    }

    // No policy → nothing to enforce.
    let policy_path = root.join(".codegraph").join("policy.toml");
    if !policy_path.exists() {
        if explain {
            eprintln!("codegraph hook: no .codegraph/policy.toml — allow");
        }
        return Ok(());
    }

    // The agent must not silently weaken the gate by editing the policy or
    // disabling lint_on_stop. Ask the user to review instead of blocking
    // forever.
    if hooks.protect_lint_config
        && git_changed(root, &[".codegraph/policy.toml", ".codegraph/config.toml"])
    {
        if explain {
            eprintln!("codegraph hook: lint policy/config changed — block for review");
        }
        let agent = hook_dialect(agent, payload);
        let decision = agent.render_stop(
            "CodeGraph lint policy/config changed this turn — ask the user to review before finishing.",
            true,
        );
        if let Some(d) = decision {
            println!("{}", serde_json::to_string(&d)?);
        }
        return Ok(());
    }

    let session_id = payload.session_id.as_deref().unwrap_or("");
    let session_file = root
        .join(".codegraph")
        .join(format!("sessions/{session_id}.files"));
    let Ok(edited) = std::fs::read_to_string(&session_file) else {
        if explain {
            eprintln!("codegraph hook: no edited-file record for current session — allow");
        }
        return Ok(());
    };

    let files: Vec<String> = edited
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if files.is_empty() {
        if explain {
            eprintln!("codegraph hook: no edited files recorded — allow");
        }
        return Ok(());
    }

    // Lint only changed in-scope files at the required threshold.
    let out = match run_lint_on_files(root, &files).await {
        Ok(out) => out,
        Err(e) => {
            if explain {
                eprintln!("codegraph hook: lint failed: {e}");
            }
            return Ok(());
        }
    };

    // Non-zero exit without JSON is an infrastructure error — fail-open.
    let Some(violations) = out.get("violations").and_then(Value::as_array) else {
        if explain {
            eprintln!("codegraph hook: lint produced no usable JSON — allow");
        }
        return Ok(());
    };

    if violations.is_empty() {
        if explain {
            eprintln!("codegraph hook: no lint violations — allow");
        }
        return Ok(());
    }

    // Block the stop: report up to 20 violations with hints.
    let msg: String = violations
        .iter()
        .take(20)
        .map(|v| {
            let file = v.get("file").and_then(Value::as_str).unwrap_or("?");
            let line = v.get("line").and_then(Value::as_u64).unwrap_or(0);
            let message = v.get("message").and_then(Value::as_str).unwrap_or("");
            let hint = v.get("fix_hint").and_then(Value::as_str).unwrap_or("");
            format!("{file}:{line} {message} — {hint}")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let agent = hook_dialect(agent, payload);
    let decision = agent.render_stop(&format!("CodeGraph lint (required+):\n{msg}"), true);
    if let Some(d) = decision {
        println!("{}", serde_json::to_string(&d)?);
    }
    Ok(())
}

/// Run `codegraph lint check --lint --fail-on required --format json` on the
/// given files and return the parsed JSON output.
async fn run_lint_on_files(root: &Utf8Path, files: &[String]) -> Result<Value> {
    let binary = std::env::var("CODEGRAPH_BIN").unwrap_or_else(|_| "codegraph".to_string());
    let args: Vec<String> = std::iter::once("lint".to_string())
        .chain([
            "check".to_string(),
            "--lint".to_string(),
            "--fail-on".to_string(),
            "required".to_string(),
            "--format".to_string(),
            "json".to_string(),
        ])
        .chain(files.iter().cloned())
        .collect();
    let root = root.to_path_buf();
    let binary_owned = binary;
    let result = tokio::task::spawn_blocking(move || {
        let output = std::process::Command::new(&binary_owned)
            .args(&args)
            .current_dir(&root)
            .output()
            .map_err(|e| anyhow::anyhow!("running {binary_owned} lint: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        serde_json::from_str::<Value>(&stdout)
            .map_err(|e| anyhow::anyhow!("lint JSON parse: {e} — {stdout}"))
    })
    .await
    .map_err(|e| anyhow::anyhow!("lint task join: {e}"))?;
    result
}

/// Record that the agent just edited a file, for the later Stop gate to read.
fn record_session_edit(root: &Utf8Path, session_id: &str, file: &str) -> Result<()> {
    let dir = root.join(".codegraph").join("sessions");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{session_id}.files"));
    let mut existing = String::new();
    if let Ok(content) = std::fs::read_to_string(&path) {
        existing = content;
    }
    let already = existing.lines().any(|l| l.trim() == file);
    if !already {
        let entry = if existing.is_empty() || existing.ends_with('\n') {
            format!("{file}\n")
        } else {
            format!("\n{file}\n")
        };
        std::fs::write(&path, format!("{existing}{entry}"))?;
    }
    Ok(())
}

/// Extract the file a PostToolUse file-editing tool just wrote, if any.
fn session_edit_file(payload: &codegraph_hook::HookPayload) -> Option<String> {
    let input = payload.tool_input.as_object()?;
    let (tool_name, path_key) = match payload.tool_name.as_str() {
        "Write" | "search_replace" => ("file_path", "file_path"),
        "Edit" | "MultiEdit" => ("file_path", "file_path"),
        _ => return None,
    };
    let _ = tool_name;
    input
        .get(path_key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `codegraph embed --model <x>`: pre-download model vào global cache để
/// semantic search chạy offline.
#[cfg(feature = "fastembed")]
async fn cmd_embed(model: &str, cache_dir: Option<&str>) -> Result<()> {
    let dir = cache_dir.map(std::path::Path::new);
    warm_model_cache(model, dir).map_err(|e| anyhow!("failed to cache embedding model: {e}"))?;
    Ok(())
}

/// `codegraph serve --mcp`: chạy MCP server trên stdio.
/// `codegraph serve --http`: chạy MCP server trên Streamable HTTP.
#[allow(clippy::too_many_arguments)]
async fn cmd_serve(
    root: &Utf8Path,
    mcp: bool,
    graphql: bool,
    mermaid: bool,
    no_web: bool,
    ui_modules: Vec<String>,
    http: bool,
    addr: std::net::SocketAddr,
    allow_host: Vec<String>,
    allow_any_host: bool,
    format: codegraph_mcp::OutputStyle,
    enable_observability: bool,
    api_key: Vec<String>,
) -> Result<()> {
    if graphql {
        // GraphQL on-prem: Pre-bind `--path` nếu đã có `.codegraph/`, không thì
        // chờ UI `init`. CORS mở cho loopback (+ allow-host), api-key nếu set.
        let mut allowed = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if allow_any_host {
            allowed.clear();
        } else {
            allowed.extend(allow_host);
        }
        let api_key = if api_key.is_empty() {
            None
        } else {
            Some(api_key.join(","))
        };
        let use_root = !is_fs_root(root);
        let cfg = codegraph_graphql::ServeConfig {
            addr,
            api_key,
            root: if use_root {
                Some(root.to_path_buf())
            } else {
                None
            },
            format,
            allow_hosts: allowed,
            mermaid,
            web: !no_web,
            ui_modules,
        };
        return codegraph_graphql::serve(cfg).await;
    }
    if http {
        // Mỗi session HTTP (mcp-session-id) được rmcp cấp một CodegraphServer
        // riêng → session bắt đầu TRỐNG; agent bind root bằng codegraph_init
        // trong phiên của mình. `--path` lúc khởi động chỉ gắn watcher (như
        // stdio), không pre-seed root cho mọi phiên HTTP.
        let mut allowed_hosts = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if allow_any_host {
            allowed_hosts.clear(); // rỗng = rmcp chấp nhận mọi Host header
        } else {
            allowed_hosts.extend(allow_host);
        }
        return codegraph_mcp::serve_http(
            format,
            mermaid,
            addr,
            allowed_hosts,
            enable_observability,
            api_key,
        )
        .await;
    }
    if !mcp {
        return Err(anyhow!(
            "only --mcp (stdio) or --http (Streamable HTTP) supported"
        ));
    }

    // MCP is session-driven: the agent binds a workspace at runtime via
    // `codegraph_init {"path": ...}`. The startup `--path` (default: cwd) is
    // only a PRE-SEED so the file watcher attaches to a real project. MCP hosts
    // like Claude Desktop launch servers with cwd=/ and no `--path` — the root
    // resolving to `/` is NOT an error anymore: we just start with an EMPTY
    // session and let the agent bind the project path through the tool.
    let use_root = !is_fs_root(root);
    let initialized = use_root && is_initialized(root);
    let _dsn = if initialized { storage_dsn(root) } else { None };
    let server = if use_root {
        CodegraphServer::with_root_and_format(root.to_path_buf(), format, mermaid).await?
    } else {
        CodegraphServer::new_with_format(format, mermaid)
    };
    if use_root {
        // Build symbol index ngầm sau khi server nhận request — call tool đầu
        // không block cả phút trên repo lớn (initialize không bao giờ chờ).
        server.prewarm_symbol_index();
    }
    codegraph_mcp::serve_stdio(server).await
}
