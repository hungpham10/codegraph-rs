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
    let path = root.join(".codegraph").join("index.stamp");
    let Ok(text) = std::fs::read_to_string(path.as_std_path()) else {
        return false;
    };
    let Ok(stamp) = serde_json::from_str::<IndexStamp>(&text) else {
        return false;
    };
    if stamp.schema != 1 || stamp.binary_version != env!("CARGO_PKG_VERSION") {
        return false;
    }
    let _ = stamp.index_version;
    if !same_root(root, &stamp.root) {
        return false;
    }
    if stamp.files.is_empty() || stamp.files.len() > MAX_STAMPED_FILES {
        return false;
    }

    let start = Instant::now();
    for file in &stamp.files {
        if start.elapsed() > MAX_CHECK {
            return false;
        }
        let Ok(md) = std::fs::metadata(&file.path) else {
            return false;
        };
        let Ok(modified) = md.modified() else {
            return false;
        };
        let Ok(age) = modified.duration_since(UNIX_EPOCH) else {
            return false;
        };
        if age.as_millis() as u64 != file.mtime_ms || md.len() != file.size {
            return false;
        }
    }
    true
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
