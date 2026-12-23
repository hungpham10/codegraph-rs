//! Orchestrator: walk project tree → parse từng file (rayon) → `GraphIndex::ingest`.
//!
//! Full re-index (đã chốt — bỏ incremental): mọi lần `index_all` reset toàn bộ
//! index rồi ingest lại (register + remap + resolve + persist + bump version).

use crate::config::ExtractConfig;
use crate::languages::effects::{self, EffectClassifier};
use crate::languages::flows;
use crate::{walker, LangParser};
use camino::Utf8Path;
use codegraph_core::Result;
use codegraph_graph::{GraphIndex, IngestProgress, ParseResult};
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::sync::Arc;

#[derive(Debug, Default, Clone)]
pub struct ExtractStats {
    pub files: u64,
    pub symbols: u64,
    pub chains: u64,
    pub calls: u64,
    pub skipped: u64,
}

pub struct Orchestrator {
    parsers: Vec<Arc<dyn LangParser>>,
}

impl Orchestrator {
    pub fn new(parsers: Vec<Arc<dyn LangParser>>) -> Self {
        Self { parsers }
    }

    pub fn with_registry() -> Self {
        Self::new(crate::registry())
    }

    /// Walk `root` → parse song song → trả về `(parsed, stats)`, KHÔNG ingest.
    ///
    /// Dùng cho benchmark để tách riêng thời gian của codegraph-extract (walk +
    /// parse) khỏi codegraph-graph (ingest). Đi xe cùng logic với `index_all` qua
    /// `parse_files`.
    pub fn parse_project(&self, root: &Utf8Path) -> Result<(Vec<ParseResult>, ExtractStats)> {
        let config = ExtractConfig::load(root);
        let files = walker::walk(root, &self.parsers, &config);
        let (mut parsed, mut skipped) = self.parse_files(
            &files,
            None,
            config.effect_classifier.clone(),
            config.flow_classifier.clone(),
        );
        #[cfg(feature = "binary")]
        {
            let (bin, bin_skipped) = codegraph_binary::collect_binaries(root, &config.binary);
            parsed.extend(bin);
            skipped += bin_skipped;
        }
        let stats = stats_of(&parsed, skipped);
        Ok((parsed, stats))
    }

    /// Walk `root` → parse song song → ingest (full re-index).
    pub async fn index_all(
        &self,
        root: &Utf8Path,
        index: &mut GraphIndex,
        progress: Option<Arc<ProgressBar>>,
    ) -> Result<ExtractStats> {
        let config = ExtractConfig::load(root);
        let files = walker::walk(root, &self.parsers, &config);
        // Snapshot file mtimes before parsing so the stamp reflects exactly what
        // this index run read (a later edit must make it stale).
        let stamped_files = collect_stamps(&files);

        // Create progress bar if requested (nếu progress `None` → invisible bar).
        let pb0 = if let Some(ref bar) = progress {
            bar.clone()
        } else {
            Arc::new(ProgressBar::hidden())
        };
        if progress.is_some() {
            pb0.set_length(files.len() as u64);
            pb0.set_style(
                ProgressStyle::default_bar()
                    .template("[{elapsed_precise}] [{wide_bar}] {pos}/{len} ({percent}%)")
                    .expect("valid progress bar template")
                    .progress_chars("#>-"),
            );
        }

        let (mut parsed, mut skipped) = self.parse_files(
            &files,
            progress.clone(),
            config.effect_classifier.clone(),
            config.flow_classifier.clone(),
        );

        // Binary đi dataset riêng (`[bingraph]` → binary.sqlite) — KHÔNG ingest
        // vào code index nữa (tránh n_symbol binary làm phình trie/RAM của
        // GraphIndex). `[bingraph]` tắt → giữ hành vi cũ (đẩy vào code index).
        #[cfg(feature = "binary")]
        let mut bin_stats: Vec<ParseResult> = Vec::new();

        #[cfg(feature = "binary")]
        {
            let (bin, bin_skipped) = codegraph_binary::collect_binaries(root, &config.binary);
            skipped += bin_skipped;
            if config.bingraph.is_enabled() && !bin.is_empty() {
                let bin_base = config.bin_base();
                let dsn = config.bingraph_dsn(root);
                if dsn.is_none() {
                    tracing::warn!("[bingraph] backend không phải sqlite — fallback in-memory");
                }
                match crate::bingraph::BinaryGraph::open(dsn.as_deref(), bin_base).await {
                    Ok(bg) => {
                        for r in &bin {
                            if let Err(e) = bg.ingest(r, bin_base).await {
                                tracing::warn!("binary ingest {} thất bại: {e}", r.path);
                            }
                        }
                        bin_stats = bin;
                    }
                    Err(e) => {
                        tracing::warn!("mở binary graph thất bại: {e} — fallback code index");
                        parsed.extend(bin);
                    }
                }
            } else {
                parsed.extend(bin);
            }
        }

        // Đưa ProgressBar vào ingest (register → edges → files → engines) — phase
        // index chiếm phần lớn thời gian, không thể để im trong lúc `GraphIndex`
        // ghi sqlite.
        let ingest_progress: Option<Arc<dyn IngestProgress>> = progress
            .as_ref()
            .map(|bar| Arc::new(IngestBar(bar.clone())) as Arc<dyn IngestProgress>);
        index.ingest(&parsed, ingest_progress).await?;

        // Write the freshness stamp only after a successful ingest. The hook
        // refuses to enrich from a stale index, so this must reflect the files
        // read above.
        write_index_stamp(root, &stamped_files, index.version());

        // Finish the progress bar on success.
        if let Some(bar) = progress {
            bar.finish_with_message("Indexing complete");
        }

        #[allow(unused_mut)]
        let mut all_for_stats = parsed;
        #[cfg(feature = "binary")]
        all_for_stats.extend(bin_stats);

        Ok(stats_of(&all_for_stats, skipped))
    }

    /// Parse song song một danh sách file — trả về parsed + số file bị skip.
    fn parse_files(
        &self,
        files: &[walker::FileMatch],
        progress: Option<Arc<ProgressBar>>,
        classifier: EffectClassifier,
        flow_classifier: crate::languages::flows::FlowClassifier,
    ) -> (Vec<ParseResult>, u64) {
        let classifier = Arc::new(classifier);
        let flow_classifier = Arc::new(flow_classifier);
        let progress_opt = progress.clone();
        let results: Vec<_> = files
            .par_iter()
            .map(|fm| {
                // Classifier là ambient config — install vào thread-local của
                // worker thread trước khi parse file (rayon reuse thread, mỗi
                // job set lại cho chắc).
                effects::install_current(Some(classifier.clone()));
                flows::install_current(Some(flow_classifier.clone()));
                let res = parse_one(fm);
                if let Some(ref bar) = progress_opt {
                    bar.inc(1);
                    bar.set_message(fm.path.to_string());
                }
                res
            })
            .collect();
        let mut parsed = Vec::new();
        let mut skipped = 0u64;

        for r in results {
            match r {
                Ok(Some(p)) => parsed.push(p),
                Ok(None) => skipped += 1,
                Err(_) => {}
            }
        }
        (parsed, skipped)
    }
}

/// Nối `IngestProgress` (graph crate) vào `indicatif::ProgressBar` của CLI:
/// `phase` reset bar về 0 + set length theo số đơn vị phase (không hiện chữ —
/// template chỉ `pos/len/percent`), `advance` tăng pos.
struct IngestBar(Arc<ProgressBar>);

impl IngestProgress for IngestBar {
    fn phase(&self, _name: &'static str, total: usize) {
        if total > 0 {
            self.0.set_length(total as u64);
            self.0.set_position(0);
        }
    }

    fn advance(&self, n: usize) {
        self.0.inc(n as u64);
    }
}

/// One indexed file's mtime/size, captured before parsing.
#[derive(Debug, Clone, serde::Serialize)]
struct StampedFile {
    path: String,
    mtime_ms: u64,
    size: u64,
}

/// `.codegraph/index.stamp` — the hook compares the filesystem against this
/// before trusting the index for enrichment.
#[derive(Debug, Clone, serde::Serialize)]
struct IndexStamp<'a> {
    schema: u32,
    binary_version: &'a str,
    built_at_unix_ms: u64,
    index_version: u64,
    root: &'a str,
    files: &'a [StampedFile],
}

fn collect_stamps(files: &[walker::FileMatch]) -> Vec<StampedFile> {
    use std::time::UNIX_EPOCH;
    files
        .iter()
        .filter_map(|f| {
            let md = std::fs::metadata(f.path.as_std_path()).ok()?;
            let mtime_ms = md
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis() as u64;
            Some(StampedFile {
                path: f.path.to_string(),
                mtime_ms,
                size: md.len(),
            })
        })
        .collect()
}

fn write_index_stamp(root: &Utf8Path, files: &[StampedFile], index_version: u64) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = crate::project_dir(root);
    // Temp/diff trees have no `.codegraph/`; nothing to stamp there.
    if !dir.exists() {
        return;
    }
    let built_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let stamp = IndexStamp {
        schema: 1,
        binary_version: env!("CARGO_PKG_VERSION"),
        built_at_unix_ms: built_at,
        index_version,
        root: root.as_str(),
        files,
    };
    let Ok(text) = serde_json::to_string(&stamp) else {
        tracing::warn!("index stamp: serialization failed");
        return;
    };
    let path = crate::project_dir(root).join("index.stamp");
    if let Err(e) = std::fs::write(path.as_std_path(), text) {
        tracing::warn!("index stamp: write {} failed: {e}", path);
    }
}

fn stats_of(parsed: &[ParseResult], skipped: u64) -> ExtractStats {
    ExtractStats {
        files: parsed.len() as u64,
        symbols: parsed.iter().map(|p| p.symbols.len() as u64).sum(),
        chains: parsed.iter().map(|p| p.chains.len() as u64).sum(),
        calls: parsed.iter().map(|p| p.calls.len() as u64).sum(),
        skipped,
    }
}

/// Parse một file — bỏ qua binary/quá lớn/không phải UTF-8.
fn parse_one(fm: &walker::FileMatch) -> Result<Option<ParseResult>> {
    let bytes = match std::fs::read(fm.path.as_std_path()) {
        Ok(b) if b.len() < 4 * 1024 * 1024 => b,
        _ => return Ok(None),
    };
    let source = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    fm.parser.parse_file(fm.path.as_str(), source).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use std::io::Write;

    /// Tạo fixture repo temp với 2 file (rust + go) rồi chạy `parse_project`.
    #[test]
    fn parse_project_walks_and_parses_without_ingest() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(src.as_std_path()).unwrap();
        for (name, content) in [
            (
                "lib.rs",
                "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn sub(a: i32, b: i32) -> i32 { a - b }\n",
            ),
            (
                "main.go",
                "package main\nfunc greet(name string) string { return \"hi \" + name }\n",
            ),
        ] {
            let mut f = std::fs::File::create(src.join(name).as_std_path()).unwrap();
            f.write_all(content.as_bytes()).unwrap();
        }

        let orch = Orchestrator::with_registry();
        let (parsed, stats) = orch.parse_project(&root).unwrap();

        // Cả 2 file được parse, không file nào bị skip.
        assert_eq!(parsed.len(), 2, "phải parse được cả lib.rs + main.go");
        assert_eq!(stats.files, 2);
        assert_eq!(stats.skipped, 0);
        assert!(
            parsed.iter().all(|p| !p.symbols.is_empty()),
            "mỗi file phải có symbol"
        );
        assert!(stats.symbols > 0, "tổng symbol > 0");
        // stats khớp với chính parsed (không ingest thêm gì).
        assert_eq!(
            stats.symbols,
            parsed.iter().map(|p| p.symbols.len() as u64).sum::<u64>()
        );
    }

    /// File không đọc được / quá lớn / không UTF-8 → bị đếm vào `skipped`.
    #[test]
    fn parse_project_counts_skipped_non_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(src.as_std_path()).unwrap();
        let mut f = std::fs::File::create(src.join("bin.rs").as_std_path()).unwrap();
        // Rust file chứa byte không hợp lệ UTF-8 nhưng đủ nhỏ → skip (không UTF-8).
        f.write_all(&[0xff, 0xfe, 0x00, 0x01, 0x02]).unwrap();

        let orch = Orchestrator::with_registry();
        let (parsed, stats) = orch.parse_project(&root).unwrap();
        assert_eq!(parsed.len(), 0);
        assert_eq!(stats.files, 0);
        assert_eq!(stats.skipped, 1);
    }
}
