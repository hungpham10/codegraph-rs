//! Index freshness check for hook enrichment.
//!
//! The hook will not enrich from a stale index: `.codegraph/index.stamp`
//! records every indexed file's mtime/size at build time. If any recorded file
//! changed (or the binary/config root changed), enrichment is skipped and the
//! real tool output stands.

use camino::Utf8Path;
use serde::Deserialize;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Hard cap on stamped files to keep the pre-tool path bounded.
const MAX_STAMPED_FILES: usize = 50_000;
/// Hard cap on the freshness check itself.
const MAX_CHECK: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
struct IndexStamp {
    schema: u32,
    binary_version: String,
    root: String,
    index_version: u64,
    #[serde(default)]
    files: Vec<StampedFile>,
}

#[derive(Debug, Deserialize)]
struct StampedFile {
    path: String,
    mtime_ms: u64,
    size: u64,
}

/// Returns true when the on-disk index matches the stamped file set.
pub fn is_fresh(root: &Utf8Path) -> bool {
    matches!(stale_files(root), Some(stale) if stale.is_empty())
}

/// Files whose on-disk state no longer matches the stamp, as paths relative to
/// `root` (the same form enrichment uses).
///
/// `None` means the stamp itself is unusable (missing, wrong binary version,
/// different root, oversized) and no enrichment is safe. `Some(set)` — possibly
/// empty — means the index is usable, but hits inside the returned files must
/// not be enriched: their line numbers may have moved.
pub fn stale_files(root: &Utf8Path) -> Option<std::collections::HashSet<String>> {
    let path = root.join(".codegraph").join("index.stamp");
    let text = std::fs::read_to_string(path.as_std_path()).ok()?;
    let stamp: IndexStamp = serde_json::from_str(&text).ok()?;
    if stamp.schema != 1 || stamp.binary_version != env!("CARGO_PKG_VERSION") {
        return None;
    }
    let _ = stamp.index_version;
    if !same_root(root, &stamp.root) {
        return None;
    }
    if stamp.files.is_empty() || stamp.files.len() > MAX_STAMPED_FILES {
        return None;
    }

    let start = Instant::now();
    let mut stale = std::collections::HashSet::new();
    for file in &stamp.files {
        if start.elapsed() > MAX_CHECK {
            // Too slow to decide: treat the whole index as unusable rather than
            // enriching from files we could not verify.
            return None;
        }
        let Ok(md) = std::fs::metadata(&file.path) else {
            stale.insert(relative_to(root, &file.path));
            continue;
        };
        let Ok(modified) = md.modified() else {
            stale.insert(relative_to(root, &file.path));
            continue;
        };
        let Ok(age) = modified.duration_since(UNIX_EPOCH) else {
            stale.insert(relative_to(root, &file.path));
            continue;
        };
        if age.as_millis() as u64 != file.mtime_ms || md.len() != file.size {
            stale.insert(relative_to(root, &file.path));
        }
    }
    Some(stale)
}

/// Root-relative form of a stamped path, matching `enrich::normalize_path`.
fn relative_to(root: &Utf8Path, path: &str) -> String {
    let p = Utf8Path::new(path);
    if let Ok(rel) = p.strip_prefix(root) {
        return rel.to_string();
    }
    if let (Ok(pc), Ok(rc)) = (p.canonicalize_utf8(), root.canonicalize_utf8()) {
        if let Ok(rel) = pc.strip_prefix(&rc) {
            return rel.to_string();
        }
    }
    path.to_string()
}

fn same_root(root: &Utf8Path, stamped: &str) -> bool {
    let stamped = Utf8Path::new(stamped);
    if stamped == root {
        return true;
    }
    match (stamped.canonicalize_utf8(), root.canonicalize_utf8()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_stamp_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        assert!(!is_fresh(root));
        assert!(stale_files(root).is_none());
    }

    #[test]
    fn stale_files_names_only_the_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        std::fs::write(&a, "fn a() {}\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();
        let mut files = Vec::new();
        for f in [&a, &b] {
            let md = std::fs::metadata(f).unwrap();
            let mtime = md
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            files.push(serde_json::json!({
                "path": f.as_str(), "mtime_ms": mtime, "size": md.len()
            }));
        }
        let stamp = serde_json::json!({
            "schema": 1,
            "binary_version": env!("CARGO_PKG_VERSION"),
            "root": root.as_str(),
            "index_version": 1,
            "files": files
        });
        std::fs::write(
            root.join(".codegraph").join("index.stamp"),
            serde_json::to_string(&stamp).unwrap(),
        )
        .unwrap();
        assert_eq!(stale_files(root).unwrap().len(), 0);

        std::fs::write(&a, "fn a() { /* edited */ }\n").unwrap();
        let stale = stale_files(root).unwrap();
        assert!(stale.contains("a.rs"), "{stale:?}");
        assert!(!stale.contains("b.rs"), "{stale:?}");
        assert!(!is_fresh(root));
    }

    #[test]
    fn fresh_stamp_matches() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        let file = root.join("a.rs");
        std::fs::write(&file, "fn a() {}\n").unwrap();
        let md = std::fs::metadata(&file).unwrap();
        let mtime = md
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let stamp = serde_json::json!({
            "schema": 1,
            "binary_version": env!("CARGO_PKG_VERSION"),
            "root": root.as_str(),
            "index_version": 1,
            "files": [{ "path": file.as_str(), "mtime_ms": mtime, "size": md.len() }]
        });
        std::fs::write(
            root.join(".codegraph").join("index.stamp"),
            serde_json::to_string(&stamp).unwrap(),
        )
        .unwrap();
        assert!(is_fresh(root));

        // Editing the file makes it stale.
        std::fs::write(&file, "fn a() { /* changed */ }\n").unwrap();
        assert!(!is_fresh(root));
    }
}
