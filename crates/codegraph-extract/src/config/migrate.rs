//! Migrate a flat (V1) `config.toml` to the module layout (`version = 2`).
//!
//! `codegraph init` runs this on every invocation, so opening an older project
//! upgrades it in place. The rewrite works on the TOML document rather than on
//! the parsed config, which keeps values and the comments attached to the
//! tables that move.

use toml_edit::{value, DocumentMut, Item, Table};

/// Rewrite `text` as a V2 config. Returns `text` unchanged when it is already
/// V2 or already carries `version = 2`.
pub fn migrate_text(text: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    if doc.get("version").and_then(|version| version.as_integer()) == Some(2) {
        return Ok(text.to_string());
    }
    doc.remove("version");

    let mut codegraph = Table::new();

    for key in ["languages", "embedding", "jev", "lint", "source"] {
        if let Some(item) = doc.remove(key) {
            codegraph.insert(key, item);
        }
    }
    if let Some(rules) = doc.remove("effect_rules") {
        codegraph.insert("effect_rules", rules);
    }
    if let Some(storage) = doc
        .remove("storage")
        .and_then(|item| item.into_table().ok())
    {
        codegraph.insert("storage", migrate_storage(storage));
    }
    if let Some(proof) = doc.remove("proof").and_then(|item| item.into_table().ok()) {
        codegraph.insert("flow", migrate_flow(proof));
    }
    if !codegraph.is_empty() {
        codegraph.set_implicit(true);
        doc.insert("codegraph", Item::Table(codegraph));
    }

    if let Some(mut docgraph) = doc
        .remove("docgraph")
        .and_then(|item| item.into_table().ok())
    {
        if let Some(storage) = docgraph
            .remove("storage")
            .and_then(|item| item.into_table().ok())
        {
            docgraph.insert("storage", migrate_storage(storage));
        }
        doc.insert("docgraph", Item::Table(docgraph));
    }
    if let Some(mut bingraph) = doc
        .remove("bingraph")
        .and_then(|item| item.into_table().ok())
    {
        if let Some(storage) = bingraph
            .remove("storage")
            .and_then(|item| item.into_table().ok())
        {
            bingraph.insert("storage", migrate_storage(storage));
        }
        doc.insert("bingraph", Item::Table(bingraph));
    }
    if let Some(binary) = doc.remove("binary").and_then(|item| item.into_table().ok()) {
        let mut bingraph = doc
            .remove("bingraph")
            .and_then(|item| item.into_table().ok())
            .unwrap_or_default();
        bingraph.insert("binary", Item::Table(binary));
        doc.insert("bingraph", Item::Table(bingraph));
    }

    doc["version"] = value(2);
    Ok(move_version_below_header(doc.to_string()))
}

/// toml_edit renders scalar keys before tables, which puts `version = 2` above
/// the file's header comment. Move it below the leading comment block.
fn move_version_below_header(text: String) -> String {
    let Some(rest) = text.strip_prefix("version = 2\n") else {
        return text;
    };
    let header_len: usize = rest
        .lines()
        .take_while(|line| line.starts_with('#'))
        .map(|line| line.len() + 1)
        .sum();
    if header_len == 0 {
        return text;
    }
    let (header, tail) = rest.split_at(header_len);
    format!("{header}version = 2\n{tail}")
}

/// `[storage] type=… dsn=…` → `{ module = …, settings = { … } }`.
fn migrate_storage(mut table: Table) -> Item {
    let module = table
        .remove("type")
        .and_then(|item| item.as_str().map(str::to_string))
        .unwrap_or_else(|| "sqlite".to_string());
    let mut settings = Table::new();
    for (key, value) in table.iter() {
        settings.insert(key, value.clone());
    }
    let decor = table.decor().clone();
    let mut storage = Table::new();
    *storage.decor_mut() = decor;
    storage.insert("module", value(module));
    if !settings.is_empty() {
        storage.insert("settings", Item::Table(settings));
    }
    Item::Table(storage)
}

/// `[proof] solver=… timeout=…` → `{ solver = …, settings = { … } }`.
fn migrate_flow(mut table: Table) -> Item {
    let solver = table.remove("solver");
    // V2 uses the short names; the legacy spellings stay accepted on read.
    for (old, new) in [
        ("solver_timeout_ms", "timeout_ms"),
        ("solver_rlimit", "rlimit"),
    ] {
        if let Some(value) = table.remove(old) {
            table.insert(new, value);
        }
    }
    let decor = table.decor().clone();
    let mut flow = Table::new();
    *flow.decor_mut() = decor;
    if let Some(solver) = solver {
        flow.insert("solver", solver);
    }
    if !table.is_empty() {
        flow.insert("settings", Item::Table(table));
    }
    Item::Table(flow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_storage_and_proof() {
        let migrated = migrate_text(
            r#"# keep me
[storage]
type = "lmdb"
dsn = "lmdb:///tmp/db"

[proof]
solver = "z3"
solver_timeout_ms = 4000
"#,
        )
        .expect("migrates");

        assert!(migrated.contains("# keep me"), "{migrated}");
        assert!(
            migrated.find("# keep me") < migrated.find("version = 2"),
            "header must stay above version: {migrated}"
        );
        assert!(migrated.contains("module = \"lmdb\""), "{migrated}");
        assert!(migrated.contains("dsn = \"lmdb:///tmp/db\""), "{migrated}");
        assert!(migrated.contains("timeout_ms = 4000"), "{migrated}");

        let config = crate::config::parse_config(&migrated).expect("v2 parses");
        assert_eq!(config.config_version, 2);
        assert_eq!(config.proof.solver.as_deref(), Some("z3"));
        assert_eq!(config.proof.solver_timeout_ms, Some(4000));
    }

    #[test]
    fn is_idempotent() {
        let v2 = "version = 2\n[codegraph.storage]\nmodule = \"sqlite\"\n";
        assert_eq!(migrate_text(v2).expect("migrates"), v2);
    }

    #[test]
    fn moves_binary_and_graph_storage() {
        let migrated = migrate_text(
            r#"
[docgraph]
paths = ["docs/*.md"]
[docgraph.storage]
type = "lmdb"

[binary]
enabled = true
"#,
        )
        .expect("migrates");
        let config = crate::config::parse_config(&migrated).expect("v2 parses");
        assert_eq!(config.config_version, 2);
        assert_eq!(
            config
                .docgraph
                .storage
                .as_ref()
                .and_then(|storage| storage.module.as_deref()),
            Some("lmdb")
        );
    }
}
