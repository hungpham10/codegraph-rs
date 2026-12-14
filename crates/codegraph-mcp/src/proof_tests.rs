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

/// Write `[proof]` into the workspace config so the MCP tool can read it.
fn write_proof_config(root: &Utf8Path, body: &str) {
    let dir = root.join(".codegraph");
    std::fs::create_dir_all(dir.as_std_path()).unwrap();
    std::fs::write(dir.join("config.toml").as_std_path(), body).unwrap();
}

/// `x > 0` implies `x >= 1`; a solver proves it, the null backend does not.
fn implication_spec_args() -> Value {
    json!({
        "claim": { "kind": "Spec", "data": { "entry_id": A } },
        "spec": {
            "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
            "pre": [{ "kind": "gt", "args": [
                { "kind": "var", "args": "x" },
                { "kind": "int", "args": 0 }
            ] }],
            "asserts": [{ "at": 4, "expr": { "kind": "ge", "args": [
                { "kind": "var", "args": "x" },
                { "kind": "int", "args": 1 }
            ] } }]
        }
    })
}

#[tokio::test]
async fn proof_config_solver_none_keeps_spec_unknown() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"none\"\n");
    let out = proof_with(&api, &root, implication_spec_args()).await;
    assert_eq!(out["spec"]["status"], "unknown");
    assert_eq!(out["spec"]["outcomes"][0]["reason"], "solver_unavailable");
}

#[tokio::test]
async fn proof_config_solver_z3_proves_when_available() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\n");
    let out = proof_with(&api, &root, implication_spec_args()).await;
    if cfg!(feature = "solver-z3") {
        assert_eq!(out["spec"]["status"], "proved");
    } else {
        // A requested backend that was not compiled in must stay explicitly unknown.
        assert_eq!(out["spec"]["status"], "unknown");
        assert_eq!(out["spec"]["outcomes"][0]["reason"], "solver_unavailable");
    }
}

#[tokio::test]
async fn proof_config_rejects_unknown_solver() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"cvc5\"\n");
    let err = dispatch_with_api(
        &api,
        &root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        implication_spec_args(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("unsupported proof solver"));
}

/// `x > 0` and `x < 0` cannot both hold: the assertion is refuted with a model.
#[cfg(feature = "solver-z3")]
fn refuted_spec_args() -> Value {
    json!({
        "claim": { "kind": "Spec", "data": { "entry_id": A } },
        "spec": {
            "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
            "pre": [{ "kind": "gt", "args": [
                { "kind": "var", "args": "x" },
                { "kind": "int", "args": 0 }
            ] }],
            "asserts": [{ "at": 4, "expr": { "kind": "lt", "args": [
                { "kind": "var", "args": "x" },
                { "kind": "int", "args": 0 }
            ] } }]
        },
        "file": "a.rs"
    })
}

#[tokio::test]
async fn proof_graph_only_has_no_report_or_replay() {
    let (api, _dir, root) = api_with_call().await;
    let out = proof(
        &api,
        &root,
        json!({ "kind": "Reachable", "data": { "entry_id": A, "target_id": B } }),
    )
    .await;
    assert_eq!(out["status"], "proved");
    assert!(out.get("report").is_none());
    assert!(out.get("spec").is_none());
}

#[tokio::test]
async fn proof_spec_report_present_without_solver() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"none\"\n");
    let out = proof_with(&api, &root, implication_spec_args()).await;
    assert_eq!(out["spec"]["status"], "unknown");
    let report = out["report"].as_str().expect("report");
    assert!(report.contains("Proof Report"), "{report}");
    assert!(report.contains("Spec proof status"), "{report}");
    // Unknown obligations carry no replay evidence.
    assert!(out["spec"]["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|o| o.get("replay").is_none()));
}

#[cfg(feature = "solver-z3")]
#[tokio::test]
async fn proof_refuted_spec_carries_structural_replay() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\n");
    let out = proof_with(&api, &root, refuted_spec_args()).await;
    assert_eq!(out["spec"]["status"], "refuted");

    let refuted = out["spec"]["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outcome| outcome["status"] == "refuted")
        .expect("refuted outcome");
    assert_eq!(refuted["replay"]["status"], "structural_only");
    assert!(refuted["replay"]["args"].is_array());
    // The minimal formatter may compact repeated path records into {columns, rows}.
    let path = &refuted["replay"]["path"];
    let rows = path
        .as_array()
        .or_else(|| path.get("rows").and_then(|rows| rows.as_array()));
    assert!(rows.is_some_and(|rows| !rows.is_empty()), "{path}");

    let report = out["report"].as_str().expect("report");
    assert!(report.contains("structural_only"), "{report}");
}
