use super::*;
use camino::Utf8PathBuf;
use codegraph_core::{ScopeLevel, SYMBOL_BASE};
use codegraph_graph::{GraphIndex, ParseResult, SharedGraphIndex};
use std::collections::HashMap;

const A: u64 = SYMBOL_BASE;
const B: u64 = SYMBOL_BASE + 1;

fn symbol(id: u64, name: &str) -> Symbol {
    Symbol {
        id,
        name: name.into(),
        kind: SymbolKind::Function,
        scope: ScopeLevel::Global,
        scope_id: 0,
        type_ref: 0,
        type_name: None,
        file: "a.rs".into(),
        line: 1,
        end_line: 1,
        signature: None,
        doc: None,
        annotations: vec![],
        language: "rust".into(),
        impl_trait: None,
        sig_key: None,
    }
}

/// entry A calls B; B returns.
fn call_record(caller: u64, callee: &str, position: usize) -> codegraph_core::CallRecord {
    codegraph_core::CallRecord {
        caller_id: caller,
        call_name: callee.to_string(),
        position,
        line: 2,
        ..Default::default()
    }
}

async fn api_with_call() -> (GraphApi, tempfile::TempDir, Utf8PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    let dsn = format!("sqlite://{}", root.join("index.db"));
    let mut idx = GraphIndex::open(&dsn).await.unwrap();
    idx.ingest(
        &[ParseResult {
            path: "a.rs".into(),
            language: "rust".into(),
            bytes: 0,
            lines: 1,
            symbols: vec![symbol(A, "entry"), symbol(B, "target")],
            chains: HashMap::from([
                (
                    A,
                    vec![
                        A,
                        codegraph_core::MARKER_CALL_ENTER,
                        B,
                        codegraph_core::MARKER_CALL_EXIT,
                        A,
                        codegraph_core::MARKER_RETURN,
                    ],
                ),
                (B, vec![B, codegraph_core::MARKER_RETURN]),
            ]),
            calls: vec![call_record(A, "target", 2)],
            fn_ptr_assigns: Vec::new(),
            file_deps: None,
        }],
        None,
    )
    .await
    .unwrap();
    drop(idx);
    let api = GraphApi::new_with_index(Arc::new(SharedGraphIndex::open(Some(dsn)).await.unwrap()));
    (api, dir, root)
}

async fn proof(api: &GraphApi, root: &Utf8Path, claim: Value) -> Value {
    let text = dispatch_with_api(
        api,
        root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        json!({ "claim": claim }),
    )
    .await
    .unwrap();
    let text = format_response(
        root.as_str(),
        &text,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn proof_reachable_proved() {
    let (api, _dir, root) = api_with_call().await;
    let out = proof(
        &api,
        &root,
        json!({ "kind": "Reachable", "data": { "entry_id": A, "target_id": B } }),
    )
    .await;
    assert_eq!(out["status"], "proved");
    assert_eq!(out["completeness"]["fully_explored"], true);
}

#[tokio::test]
async fn proof_unreachable_refuted_with_counterexample() {
    let (api, _dir, root) = api_with_call().await;
    let out = proof(
        &api,
        &root,
        json!({ "kind": "Unreachable", "data": { "entry_id": A, "target_id": B } }),
    )
    .await;
    assert_eq!(out["status"], "refuted");
    assert!(out["counterexample"].is_object());
}

#[tokio::test]
async fn proof_budget_cap_is_unknown() {
    let (api, _dir, root) = api_with_call().await;
    let text = dispatch_with_api(
        &api,
        &root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        json!({
            "claim": { "kind": "Reachable", "data": { "entry_id": A, "target_id": B } },
            "budget": { "max_states": 0 }
        }),
    )
    .await
    .unwrap();
    let out: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(out["status"], "unknown");
    assert_eq!(out["completeness"]["fully_explored"], false);
}
