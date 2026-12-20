use crate::config::{self, ExtractConfig, HeaderLanguage, SourceSettings};
use crate::LangParser;
use camino::{Utf8Path, Utf8PathBuf};
use codegraph_source::{DiskSource, SourceConfig, SourceEntry, SourceKind};
use std::collections::HashMap;
use std::sync::Arc;

pub struct FileMatch {
    pub path: Utf8PathBuf,
    pub parser: Arc<dyn LangParser>,
}

pub type ExtMap = HashMap<&'static str, Arc<dyn LangParser>>;

pub struct WalkOptions<'a> {
    pub config: &'a ExtractConfig,
    pub project_hint: Option<HeaderLanguage>,
    pub c_parser: Option<Arc<dyn LangParser>>,
    pub cpp_parser: Option<Arc<dyn LangParser>>,
    /// Đọc nội dung file (sniff header C/C++) — qua trait `Source` để đường
    /// ingest không tự gọi `std::fs`.
    pub source: &'a DiskSource,
}

pub fn build_ext_map(parsers: &[Arc<dyn LangParser>]) -> ExtMap {
    let mut ext_map: ExtMap = HashMap::new();
    for p in parsers {
        for e in p.extensions() {
            ext_map.insert(*e, p.clone());
        }
    }
    ext_map
}

fn find_parser<'a>(
    parsers: &'a [Arc<dyn LangParser>],
    lang: &str,
) -> Option<&'a Arc<dyn LangParser>> {
    parsers.iter().find(|p| p.name() == lang)
}

pub fn walk_options<'a>(
    parsers: &'a [Arc<dyn LangParser>],
    config: &'a ExtractConfig,
    source: &'a DiskSource,
) -> WalkOptions<'a> {
    let project_hint = if config.header_language == HeaderLanguage::Auto {
        config::detect_project_header_hint(source)
    } else {
        None
    };
    WalkOptions {
        config,
        project_hint,
        c_parser: find_parser(parsers, "c").cloned(),
        cpp_parser: find_parser(parsers, "cpp").cloned(),
        source,
    }
}

/// Dựng `(root quét, SourceConfig)` từ `[source.<name>]`.
///
/// Default của `SourceConfig::for_kind` được giữ nguyên cho mọi field không
/// khai báo trong config, nên project không có `[source.*]` chạy y hệt trước.
/// `root` được join vào project root; root không tồn tại → cảnh báo + fallback
/// về project root (không âm thầm index sai chỗ).
pub fn source_config(root: &Utf8Path, settings: &SourceSettings) -> (Utf8PathBuf, SourceConfig) {
    let scan_root = match settings.root.as_deref() {
        Some(rel) => {
            let candidate = root.join(rel);
            // The configured root is documented as workspace-relative; resolve
            // symlinks and `..` so indexing cannot escape the bound workspace.
            let within_root = std::fs::canonicalize(candidate.as_std_path())
                .ok()
                .zip(std::fs::canonicalize(root.as_std_path()).ok())
                .is_some_and(|(candidate, root)| candidate.starts_with(root));
            if candidate.is_dir() && within_root {
                candidate
            } else {
                tracing::warn!(
                    "[source] root `{rel}` không phải thư mục bên trong {} — dùng project root",
                    root
                );
                root.to_path_buf()
            }
        }
        None => root.to_path_buf(),
    };

    let mut config = SourceConfig::for_kind(SourceKind::Code, scan_root.clone());
    config.include = settings.include.clone();
    config.exclude = settings.exclude.clone();
    if let Some(v) = settings.respect_ignore {
        config.respect_ignore = v;
    }
    if let Some(v) = settings.skip_hidden {
        config.skip_hidden = v;
    }
    if let Some(v) = &settings.ignore_filename {
        config.ignore_filename = v.clone();
    }
    (scan_root, config)
}

/// Traversal dùng chung policy ignore của `codegraph-source` — trước đây
/// `WalkBuilder` bị copy y hệt ở đây và `config::detect_project_header_hint`.
pub fn walk(
    root: &Utf8Path,
    parsers: &[Arc<dyn LangParser>],
    config: &ExtractConfig,
) -> Vec<FileMatch> {
    let ext_map = build_ext_map(parsers);
    let (scan_root, source_config) = source_config(root, &config.source);
    let source = DiskSource::new(source_config);
    // `list_blocking` đã lọc file + stat; ta chỉ cần extension để chọn parser.
    let Ok(entries) = source.list_blocking() else {
        return Vec::new();
    };
    let opts = walk_options(parsers, config, &source);

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(ext) = entry.path.extension() else {
            continue;
        };
        let path = scan_root.join(&entry.path);
        let parser = if ext == "h" {
            resolve_header_parser(&entry, &opts)
        } else {
            ext_map.get(ext).cloned()
        };
        let Some(parser) = parser else {
            continue;
        };
        out.push(FileMatch { path, parser });
    }
    out
}

fn resolve_header_parser(
    entry: &SourceEntry,
    opts: &WalkOptions<'_>,
) -> Option<Arc<dyn LangParser>> {
    let c = opts.c_parser.as_ref();
    let cpp = opts.cpp_parser.as_ref();

    match (c, cpp) {
        (None, None) => None,
        (Some(c), None) => Some(c.clone()),
        (None, Some(cpp)) => Some(cpp.clone()),
        (Some(c), Some(cpp)) => Some(resolve_header_with_both(entry, opts, c, cpp)),
    }
}

fn resolve_header_with_both(
    entry: &SourceEntry,
    opts: &WalkOptions<'_>,
    c: &Arc<dyn LangParser>,
    cpp: &Arc<dyn LangParser>,
) -> Arc<dyn LangParser> {
    match opts.config.header_language {
        HeaderLanguage::C => c.clone(),
        HeaderLanguage::Cpp => cpp.clone(),
        HeaderLanguage::Auto => {
            if let Some(hint) = opts.project_hint {
                return match hint {
                    HeaderLanguage::C => c.clone(),
                    HeaderLanguage::Cpp => cpp.clone(),
                    HeaderLanguage::Auto => unreachable!(),
                };
            }
            // Mixed C/C++ project: sniff file content.
            if header_looks_like_cpp(entry, opts.source) {
                cpp.clone()
            } else {
                c.clone()
            }
        }
    }
}

/// Sniff 8KB đầu header để đoán C++.
///
/// Đọc **đúng 8KB** qua `Source::read(Some(n))`, không phải `std::fs::read`
/// cả file rồi `&bytes[..min(8192)]` — trước đó file header lớn (header sinh
/// máy, header đệ quy kéo theo) bị nạp toàn bộ chỉ để xem 8KB.
const HEADER_SNIFF_BYTES: usize = 8192;

fn header_looks_like_cpp(entry: &SourceEntry, source: &DiskSource) -> bool {
    let Ok(bytes) = source.read_blocking(entry, Some(HEADER_SNIFF_BYTES)) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    config::is_cpp_header(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry;
    use std::io::Write;

    fn write_file(dir: &Utf8Path, name: &str, content: &str) -> Utf8PathBuf {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(path.as_std_path()).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn source_root_outside_workspace_falls_back_to_project_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        write_file(&root, "src/main.rs", "fn main() {}\n");

        let mut settings = SourceSettings {
            root: Some(outside.path().to_string_lossy().to_string()),
            ..SourceSettings::default()
        };
        let (scan_root, _) = source_config(&root, &settings);
        assert_eq!(scan_root, root, "outside roots must not be indexed");

        // A subdirectory inside the workspace is accepted.
        std::fs::create_dir_all(root.join("sub").as_std_path()).unwrap();
        settings.root = Some("sub".into());
        let (scan_root, _) = source_config(&root, &settings);
        assert_eq!(scan_root, root.join("sub"));
    }

    #[test]
    fn cpp_project_headers_use_cpp_parser() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "src/Foo.cpp", "class Foo {};\n");
        write_file(
            &root,
            "src/Foo.h",
            "#pragma once\nnamespace tnl { class Foo {}; }\n",
        );

        let parsers = registry();
        let config = ExtractConfig::default();
        let matches = walk(&root, &parsers, &config);
        let h = matches
            .iter()
            .find(|m| m.path.ends_with("Foo.h"))
            .expect("Foo.h should be indexed");
        assert_eq!(h.parser.name(), "cpp");
    }

    #[test]
    fn c_project_headers_use_c_parser() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "src/foo.c", "struct foo { int x; };\n");
        write_file(
            &root,
            "src/foo.h",
            "#ifndef FOO_H\n#define FOO_H\nstruct foo { int x; };\n#endif\n",
        );

        let parsers = registry();
        let config = ExtractConfig::default();
        let matches = walk(&root, &parsers, &config);
        let h = matches
            .iter()
            .find(|m| m.path.ends_with("foo.h"))
            .expect("foo.h should be indexed");
        assert_eq!(h.parser.name(), "c");
    }

    #[test]
    fn config_forces_cpp_headers() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "src/foo.c", "struct foo { int x; };\n");
        write_file(
            &root,
            "src/foo.h",
            "#ifndef FOO_H\n#define FOO_H\nstruct foo { int x; };\n#endif\n",
        );

        let parsers = registry();
        let config = ExtractConfig {
            header_language: HeaderLanguage::Cpp,
            effect_classifier: Default::default(),
            storage: Default::default(),
            embedding: Default::default(),
            ..Default::default()
        };
        let matches = walk(&root, &parsers, &config);
        let h = matches
            .iter()
            .find(|m| m.path.ends_with("foo.h"))
            .expect("foo.h should be indexed");
        assert_eq!(h.parser.name(), "cpp");
    }

    /// `detect_project_header_hint` giờ đọc qua `Source::list` — hành vi
    /// đếm `.c`/`.cpp` phải y hệt bản `WalkBuilder` trước đó.
    #[test]
    fn hint_nhận_diện_project_c_thuần_và_cpp_thuần() {
        use crate::config::detect_project_header_hint;

        let c_dir = tempfile::tempdir().unwrap();
        let c_root = Utf8PathBuf::from_path_buf(c_dir.path().to_path_buf()).unwrap();
        write_file(&c_root, "a.c", "int main(){}");
        write_file(&c_root, "b.c", "void f(){}");
        let c_src = DiskSource::new(SourceConfig::for_kind(SourceKind::Code, c_root));
        assert_eq!(detect_project_header_hint(&c_src), Some(HeaderLanguage::C));

        let cpp_dir = tempfile::tempdir().unwrap();
        let cpp_root = Utf8PathBuf::from_path_buf(cpp_dir.path().to_path_buf()).unwrap();
        write_file(&cpp_root, "a.cpp", "class A{};");
        write_file(&cpp_root, "b.hpp", "class B{};");
        let cpp_src = DiskSource::new(SourceConfig::for_kind(SourceKind::Code, cpp_root));
        assert_eq!(
            detect_project_header_hint(&cpp_src),
            Some(HeaderLanguage::Cpp)
        );

        // Mixed (cả .c và .cpp) → None, buộc phải sniff nội dung.
        let mixed_dir = tempfile::tempdir().unwrap();
        let mixed_root = Utf8PathBuf::from_path_buf(mixed_dir.path().to_path_buf()).unwrap();
        write_file(&mixed_root, "a.c", "int main(){}");
        write_file(&mixed_root, "b.cpp", "class B{};");
        let mixed_src = DiskSource::new(SourceConfig::for_kind(SourceKind::Code, mixed_root));
        assert_eq!(detect_project_header_hint(&mixed_src), None);
    }

    /// Sniff header phải đọc **đúng 8KB đầu**, không phải cả file: header lớn
    /// (>8KB) vẫn phải nhận diện đúng.
    #[test]
    fn sniff_chỉ_đọc_8kb_đầu_header_lớn() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        // >8KB: marker C++ nằm ở đầu, phần còn lại là comment filler.
        let mut big = String::from("namespace tnl { class Big {}; }\n");
        big.push_str(&"// filler padding padding padding padding padding\n".repeat(500));
        write_file(&root, "big.h", &big);
        assert!(
            big.len() > HEADER_SNIFF_BYTES,
            "fixture phải lớn hơn ngưỡng sniff, mới chứng minh được"
        );

        let src = DiskSource::new(SourceConfig::for_kind(SourceKind::Code, root.clone()));
        let entry = SourceEntry::new("big.h");
        assert!(
            header_looks_like_cpp(&entry, &src),
            "đọc 8KB đầu vẫn phải thấy marker ở đầu file"
        );
    }

    /// `[source.repo]` phải thực sự lọc walk: `include` là extension whitelist,
    /// `exclude` là glob — trước đây cả hai bị serde bỏ qua im lặng.
    #[test]
    fn source_settings_filter_by_include_and_exclude() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "main.go", "package main\nfunc main() {}\n");
        write_file(&root, "general_test.go", "package main\n");
        write_file(&root, "sub/helper_test.go", "package sub\n");
        write_file(&root, "main.rs", "fn main() {}\n");
        write_file(&root, "vendor/v.go", "package v\n");
        write_file(&root, "lua/thing.lua", "return 1\n");

        let parsers = registry();
        let config = ExtractConfig {
            source: SourceSettings {
                include: vec!["go".to_string()],
                exclude: vec!["**/*_test.go".to_string(), "vendor/**".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let mut names: Vec<String> = walk(&root, &parsers, &config)
            .iter()
            .filter_map(|m| m.path.file_name().map(str::to_string))
            .collect();
        names.sort();
        assert_eq!(names, vec!["main.go"], "chỉ còn main.go");
    }

    /// `root` trong `[source.<name>]` đổi gốc quét; path trả về vẫn tuyệt đối
    /// dưới project root để index/tool relativize bình thường.
    #[test]
    fn source_settings_root_scans_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "top.go", "package top\n");
        write_file(&root, "svc/app.go", "package svc\n");

        let parsers = registry();
        let config = ExtractConfig {
            source: SourceSettings {
                root: Some("svc".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let matches = walk(&root, &parsers, &config);
        assert_eq!(matches.len(), 1, "top.go ngoài root phải bị bỏ");
        assert_eq!(matches[0].path, root.join("svc/app.go"));
    }

    /// Root không tồn tại → cảnh báo + fallback project root, không index rỗng.
    #[test]
    fn source_settings_missing_root_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_file(&root, "app.go", "package app\n");

        let config = ExtractConfig {
            source: SourceSettings {
                root: Some("does-not-exist".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let matches = walk(&root, &registry(), &config);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, root.join("app.go"));
    }
}
