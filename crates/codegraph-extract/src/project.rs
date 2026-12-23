//! Project scaffolding: `.codegraph/` layout, paths, and `init_project`.
//!
//! Tách riêng phần init (trước đây nằm inline trong CLI `cmd_init`) để cả CLI
//! và MCP server (`codegraph_init` tool) dùng chung.

use crate::config::{DEFAULT_CONFIG_TOML, DEFAULT_TOOL_MODULES_TOML};
use camino::{Utf8Path, Utf8PathBuf};
use codegraph_core::Result;

/// Thư mục `.codegraph/` trong workspace root.
pub const CODEGRAPH_DIR: &str = ".codegraph";

/// Tên file sqlite index bên trong `.codegraph/`.
const DB_FILE: &str = "db.sqlite";

/// Đường dẫn thư mục `.codegraph/` của `root`.
pub fn project_dir(root: &Utf8Path) -> Utf8PathBuf {
    root.join(CODEGRAPH_DIR)
}

/// Đường dẫn file index sqlite: `root/.codegraph/db.sqlite`.
pub fn project_db_path(root: &Utf8Path) -> Utf8PathBuf {
    project_dir(root).join(DB_FILE)
}

/// Nội dung `.codegraph/.gitignore`: chặn dữ liệu index sinh ra (db, cache, …)
/// nhưng giữ lại config + policy linter để team commit và dùng chung.
///
/// `rules`/`packs` phải được re-include cả thư mục lẫn nội dung (`dir/**`) —
/// git không đi vào một thư mục đã bị ignore, nên chỉ `!rules/` là không đủ.
const PROJECT_GITIGNORE: &str = "\
*
!.gitignore
!config.toml
!policy.toml
!rules
!rules/**
!packs
!packs/**
";

/// Khởi tạo `.codegraph/` trong `root` (idempotent): tạo thư mục, viết
/// `.gitignore`, `version`, và `config.toml` (chỉ khi chưa có). Trả về đường
/// dẫn thư mục `.codegraph`.
pub fn init_project(root: &Utf8Path) -> Result<Utf8PathBuf> {
    let dir = project_dir(root);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(".gitignore"), PROJECT_GITIGNORE)?;
    std::fs::write(dir.join("version"), env!("CARGO_PKG_VERSION"))?;
    let config_path = dir.join("config.toml");
    if !config_path.exists() {
        std::fs::write(
            &config_path,
            format!("{DEFAULT_CONFIG_TOML}\n{DEFAULT_TOOL_MODULES_TOML}"),
        )?;
    }
    // Existing projects are upgraded in place; new ones get the module layout
    // from the template on this same pass.
    migrate_config_in_place(&config_path);
    Ok(dir)
}

/// Rewrite a V1 `config.toml` as `version = 2`. Never fails `init`: a config
/// that cannot be migrated is left alone with a warning.
fn migrate_config_in_place(path: &Utf8Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    match crate::config::migrate::migrate_text(&text) {
        Ok(migrated) if migrated != text => {
            if let Err(error) = std::fs::write(path, migrated) {
                tracing::warn!("could not migrate {path}: {error}");
            }
        }
        Ok(_) => {}
        Err(error) => tracing::warn!("could not migrate {path}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_project_creates_layout_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();

        let first = init_project(root).unwrap();
        assert_eq!(first, project_dir(root));
        assert!(first.join(".gitignore").is_file());
        assert!(first.join("version").is_file());
        assert!(first.join("config.toml").is_file());
        let gitignore = std::fs::read_to_string(first.join(".gitignore")).unwrap();
        // Index data ignored; shared config + lint policy stay tracked.
        assert!(gitignore.starts_with("*\n"));
        assert!(gitignore.contains("!config.toml"));
        assert!(gitignore.contains("!policy.toml"));
        assert!(gitignore.contains("!rules/**"));
        assert!(gitignore.contains("!packs/**"));

        // Template đã được migrate ngay trong lần init đầu.
        let config = std::fs::read_to_string(first.join("config.toml")).unwrap();
        assert!(
            config.lines().any(|line| line.trim() == "version = 2"),
            "{config}"
        );
        assert!(config.contains("[codegraph.storage]"), "{config}");

        // Lần gọi thứ hai — không lỗi, config.toml giữ nguyên.
        init_project(root).unwrap();
        assert_eq!(
            std::fs::read_to_string(first.join("config.toml")).unwrap(),
            config
        );
    }

    #[test]
    fn init_migrates_a_flat_config_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let cfg_dir = project_dir(root);
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config.toml"), "[storage]\ntype = \"lmdb\"\n").unwrap();

        init_project(root).unwrap();

        let text = std::fs::read_to_string(cfg_dir.join("config.toml")).unwrap();
        assert!(text.starts_with("version = 2"), "{text}");
        assert!(text.contains("module = \"lmdb\""), "{text}");
        let config = crate::config::parse_config(&text).unwrap();
        assert_eq!(config.config_version, 2);
        assert_eq!(config.storage.module.as_deref(), Some("lmdb"));
    }

    #[test]
    fn project_db_path_joins_under_codegraph() {
        let root = Utf8Path::new("/repo");
        assert_eq!(project_dir(root).as_str(), "/repo/.codegraph");
        assert_eq!(project_db_path(root).as_str(), "/repo/.codegraph/db.sqlite");
    }
}
