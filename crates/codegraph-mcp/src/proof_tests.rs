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
    proof_with(api, root, json!({ "claim": claim })).await
}

async fn proof_with(api: &GraphApi, root: &Utf8Path, args: Value) -> Value {
    let text = dispatch_with_api(
        api,
        root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        args,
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

#[tokio::test]
async fn proof_models_are_untrusted_and_downgrade_to_unknown() {
    // A reaches B, with an unresolved external call on the same path.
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
            chains: HashMap::from([(A, vec![A, 0, B, codegraph_core::MARKER_RETURN])]),
            calls: vec![call_record(A, "outside", 1), call_record(A, "target", 2)],
            fn_ptr_assigns: Vec::new(),
            file_deps: None,
        }],
        None,
    )
    .await
    .unwrap();
    drop(idx);
    let api = GraphApi::new_with_index(Arc::new(SharedGraphIndex::open(Some(dsn)).await.unwrap()));

    // A resolved target reachable from the entry, with an unresolved external call
    // on the same path.
    let claim = json!({ "kind": "Reachable", "data": { "entry_id": A, "target_id": B } });

    // Caller-declared provenance is ignored: MCP models are always LLM-inferred.
    let out = proof_with(
        &api,
        &root,
        json!({
            "claim": claim,
            "environment_models": [
                { "callee": "outside", "returns": "result > 0", "source": "userContract" }
            ]
        }),
    )
    .await;
    assert_eq!(out["status"], "unknown");
    assert_eq!(out["assumptions"][0]["source"], "llmInferredModel");
    assert_eq!(out["assumptions"][0]["affects_proof"], true);

    // Removing the model restores the structural verdict.
    let out = proof(&api, &root, claim).await;
    assert_eq!(out["status"], "proved");
    assert!(out["unused_models"].as_array().is_none_or(Vec::is_empty));
}

#[tokio::test]
async fn proof_rejects_duplicate_models() {
    let (api, _dir, root) = api_with_call().await;
    let err = dispatch_with_api(
        &api,
        &root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        json!({
            "claim": { "kind": "Reachable", "data": { "entry_id": A, "target_id": B } },
            "environment_models": [
                { "callee": "outside" },
                { "callee": "outside" }
            ]
        }),
    )
    .await;

    let err = err.unwrap_err();
    assert!(err.to_string().contains("duplicate environment model"));
}

#[test]
fn proof_schema_documents_environment_models() {
    let tools = crate::tools::rmcp_tools();
    let proof = tools
        .iter()
        .find(|t| t.name == "codegraph_proof")
        .expect("codegraph_proof tool");
    let models = &proof.input_schema["properties"]["environment_models"];
    assert_eq!(models["type"], "array");
    assert_eq!(models["items"]["required"][0], "callee");
    assert!(proof.input_schema["properties"]["spec"].is_object());
}

#[tokio::test]
async fn proof_spec_only_reports_unknown_and_forces_provenance() {
    let (api, _dir, root) = api_with_call().await;
    let out = proof_with(
        &api,
        &root,
        json!({
            "claim": { "kind": "Spec", "data": { "entry_id": A } },
            "spec": {
                "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
                "pre": [{ "kind": "ge", "args": [
                    { "kind": "var", "args": "x" },
                    { "kind": "int", "args": 0 }
                ] }],
                "asserts": [{ "at": 4, "expr": { "kind": "bool", "args": true } }],
                "post": [{ "kind": "bool", "args": true }]
            }
        }),
    )
    .await;

    assert_eq!(out["status"], "unknown");
    assert_eq!(out["spec"]["status"], "unknown");
    // The tool overrides spec provenance: a model-authored spec is never a user contract.
    assert_eq!(out["spec"]["assumptions"][0]["source"], "llmInferredModel");
}
