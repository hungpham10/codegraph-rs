//! Every storage handle reports the repository it was opened for.

#![cfg(feature = "sqlite")]

use camino::Utf8Path;
use codegraph_core::RepositoryRef;
use codegraph_graph::{SqliteStorage, Storage};

#[tokio::test]
async fn sqlite_derives_the_repository_from_the_dataset_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let db = root.join(".codegraph/db.sqlite");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();

    let storage = SqliteStorage::open(db.as_str()).await.unwrap();
    let repo = storage.repository();
    assert_eq!(repo.root.as_deref(), Some(root));
    assert_eq!(repo.name, root.file_name().unwrap());
    assert_eq!(repo.tenant, None);
}

#[tokio::test]
async fn sqlite_accepts_an_enriched_repository() {
    let dir = tempfile::tempdir().unwrap();
    let db = Utf8Path::from_path(dir.path()).unwrap().join("db.sqlite");

    let storage = SqliteStorage::open(db.as_str())
        .await
        .unwrap()
        .with_repository(RepositoryRef::new("acme/api").with_tenant("acme"));
    assert_eq!(storage.repository().name, "acme/api");
    assert_eq!(storage.repository().tenant.as_deref(), Some("acme"));
}
