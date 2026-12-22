//! Repository identity is a capability of repository-partitioned backends.
//!
//! Postgres and MySQL partition every table by `repo_id`, so their handles
//! report the repository they were opened for. File-backed and in-memory
//! backends already imply it by where they live, so they return `None`.

#![cfg(feature = "sqlite")]

use camino::Utf8Path;
use codegraph_graph::{SqliteStorage, Storage};

#[tokio::test]
async fn file_backed_storage_does_not_carry_a_repository_partition() {
    let dir = tempfile::tempdir().unwrap();
    let db = Utf8Path::from_path(dir.path()).unwrap().join("db.sqlite");

    let storage = SqliteStorage::open(db.as_str()).await.unwrap();
    assert!(storage.repository().is_none());
}
