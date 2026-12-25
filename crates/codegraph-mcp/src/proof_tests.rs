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
        module_path: None,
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

/// Like `api_with_call`, but the entry chain has no trailing self element
/// (`A, CALL_ENTER, B, CALL_EXIT, RETURN`) — the shape real extractors emit.
/// Sandbox replay mock-dispatches every self element, so the trailing-self
/// fixture would add a spurious observed `"entry"` call.
#[cfg(feature = "solver-z3")]
async fn api_with_simple_call_chain() -> (GraphApi, tempfile::TempDir, Utf8PathBuf) {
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

async fn try_proof_with(
    api: &GraphApi,
    root: &Utf8Path,
    args: Value,
) -> std::result::Result<String, String> {
    dispatch_with_api(
        api,
        root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        args,
    )
    .await
    .map_err(|e| e.to_string())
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
            ] } }],
            // The entry flow calls `target`; an empty summary keeps the spec
            // complete so the solver result is what the test observes.
            "calls": { "target": {} }
        }
    })
}

#[tokio::test]
async fn proof_config_theory_defs_expand_in_spec() {
    let (api, _dir, root) = api_with_call().await;
    // `double(x) = x + x`; pre `double(x) > 0` with x > 0 must not report an
    // unexpanded call expression.
    write_proof_config(
        &root,
        r#"
[proof]
solver = "none"

[[proof.theory_defs]]
name = "double"
params = [{ name = "n", sort = { sort = "int", width = 32 } }]
body = { kind = "add", args = [{ kind = "var", args = "n" }, { kind = "var", args = "n" }] }
"#,
    );
    let out = proof_with(
        &api,
        &root,
        json!({
            "claim": { "kind": "Spec", "data": { "entry_id": A } },
            "spec": {
                "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
                "pre": [{ "kind": "gt", "args": [
                    { "kind": "call", "args": { "name": "double", "args": [{ "kind": "var", "args": "x" }] } },
                    { "kind": "int", "args": 0 }
                ] }],
                "asserts": [{ "at": 4, "expr": { "kind": "ge", "args": [
                    { "kind": "var", "args": "x" },
                    { "kind": "int", "args": 1 }
                ] } }]
            }
        }),
    )
    .await;

    assert!(
        !out.to_string().contains("call expression was not expanded"),
        "config theory definition must expand: {out}"
    );
    assert_eq!(out["spec"]["status"], "unknown");
}

#[tokio::test]
async fn proof_theory_file_definitions_are_expanded() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(
        &root,
        r#"
[proof]
solver = "none"
theory_files = ["theories/custom.theory"]
"#,
    );
    let theories = root.join("theories");
    std::fs::create_dir_all(theories.as_std_path()).unwrap();
    std::fs::write(
        theories.join("custom.theory").as_std_path(),
        "def double(n) = n + n\ndef poly(x) = derivative(x^2 + 3 * x, x)\n",
    )
    .unwrap();

    let out = proof_with(
        &api,
        &root,
        json!({
            "claim": { "kind": "Spec", "data": { "entry_id": A } },
            "spec": {
                "params": [{ "name": "x", "sort": { "sort": "int", "width": 32 } }],
                "pre": [{ "kind": "gt", "args": [
                    { "kind": "call", "args": { "name": "double", "args": [{ "kind": "var", "args": "x" }] } },
                    { "kind": "int", "args": 0 }
                ] }],
                "asserts": [{ "at": 4, "expr": { "kind": "ge", "args": [
                    { "kind": "call", "args": { "name": "poly", "args": [{ "kind": "var", "args": "x" }] } },
                    { "kind": "int", "args": 3 }
                ] } }]
            }
        }),
    )
    .await;

    let text = out.to_string();
    assert!(!text.contains("call expression was not expanded"), "{text}");
    assert!(!text.contains("unknown theory definition"), "{text}");
    // `poly` is a derivative call; an unsupported transform would surface its
    // description instead of expanding to 2*x + 3.
    assert!(!text.contains("derivative:"), "{text}");
    assert_eq!(out["spec"]["status"], "unknown");
}

#[tokio::test]
async fn proof_invalid_config_theory_is_rejected() {
    let (api, _dir, root) = api_with_call().await;
    // The config name is invalid even though the call supplies no spec.theories.
    write_proof_config(
        &root,
        "[proof]\nsolver = \"none\"\ntheories = [\"maths\"]\n",
    );
    let err = try_proof_with(&api, &root, implication_spec_args())
        .await
        .expect_err("unknown configured theory must be rejected");
    assert!(err.contains("unknown theory"), "{err}");
}

#[tokio::test]
async fn proof_missing_theory_file_is_rejected() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(
        &root,
        r#"
[proof]
solver = "none"
theory_files = ["theories/missing.theory"]
"#,
    );
    let err = try_proof_with(&api, &root, implication_spec_args())
        .await
        .expect_err("missing theory file must be rejected");
    assert!(err.contains("cannot read theory file"), "{err}");
}

#[tokio::test]
async fn proof_unknown_theory_set_is_rejected() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"none\"\n");
    let mut args = implication_spec_args();
    args["spec"]["theories"] = json!(["nope"]);
    let err = try_proof_with(&api, &root, args)
        .await
        .expect_err("unknown theory set must be rejected");
    assert!(
        err.contains("unknown theory") || err.contains("invalid spec"),
        "unexpected error: {err}"
    );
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
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\nreplay_mode = \"off\"\n");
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

// ── Phase 7b: sandbox-backed replay ──
// Outcomes are constructed directly so every mode branch is exercised
// deterministically; the solver only enters through the gated e2e test below.

use codegraph_core::{
    MARKER_BRANCH_END, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK,
    MARKER_RETURN,
};
use codegraph_extract::ReplayMode;
use codegraph_proof::solver::{Model, ModelValue};
use codegraph_proof::{
    Claim, CompletenessReport, ConvertedArg, PathStep, ProofOutput, ProofStatus, ProofStepKind,
    ReplayEvidence, ReplayStatus, SpecCounterexample, SpecProof, VcKind, VcNodeRef, VcOutcome,
};

fn replay_step(
    kind: ProofStepKind,
    chain_pos: usize,
    marker: Option<&str>,
    symbol_name: &str,
) -> PathStep {
    PathStep {
        step_kind: kind,
        chain_pos,
        symbol_id: 0,
        symbol_name: symbol_name.to_string(),
        file: "a.rs".to_string(),
        line: 1,
        marker: marker.map(str::to_string),
        condition: None,
    }
}

fn refuted_output(
    path: Vec<PathStep>,
    decisions: Vec<(usize, bool)>,
    model_values: &[(&str, ModelValue)],
    args: Vec<ConvertedArg>,
) -> ProofOutput {
    let model = Model {
        values: model_values
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    };
    ProofOutput {
        status: ProofStatus::Refuted,
        claim: Claim::Spec { entry_id: A },
        evidence: vec![],
        completeness: CompletenessReport::default(),
        counterexample: None,
        assumptions: vec![],
        unused_models: vec![],
        spec: Some(SpecProof {
            status: ProofStatus::Refuted,
            vcs: vec![],
            outcomes: vec![VcOutcome {
                kind: VcKind::Assertion,
                status: ProofStatus::Refuted,
                reason: None,
                at: VcNodeRef::at_pos(0),
                model: Some(model),
                child_of: None,
                replay: Some(SpecCounterexample {
                    args: Some(args),
                    status: ReplayStatus::StructuralOnly,
                    path,
                    branch_decisions: decisions,
                    evidence: None,
                    return_compared: None,
                }),
            }],
            unsupported: vec![],
            assumptions: vec![],
            completeness: CompletenessReport::default(),
            coverage: vec![],
        }),
        report: Some("report".into()),
    }
}

async fn replay_index(chain: Vec<u64>, calls: Vec<codegraph_core::CallRecord>) -> GraphIndex {
    let mut idx = GraphIndex::in_memory();
    idx.ingest(
        &[ParseResult {
            path: "a.rs".into(),
            language: "rust".into(),
            bytes: 0,
            lines: 1,
            symbols: vec![symbol(A, "entry")],
            chains: HashMap::from([(A, chain)]),
            calls,
            fn_ptr_assigns: Vec::new(),
            file_deps: None,
        }],
        None,
    )
    .await
    .unwrap();
    idx
}

fn write_mock(root: &Utf8Path, name: &str) {
    let dir = root.join("sandbox/mocks");
    std::fs::create_dir_all(dir.as_std_path()).unwrap();
    std::fs::write(
        dir.join(format!("{name}.rhai")).as_std_path(),
        format!("fn {name}(args) {{ 42 }}\n"),
    )
    .unwrap();
}

async fn apply_replay(
    output: &mut ProofOutput,
    idx: &GraphIndex,
    root: &Utf8Path,
    mode: ReplayMode,
) {
    crate::proof_replay::apply_sandbox_replay(output, idx, root, A, mode, "a.rs").await;
}

fn replay_of(output: &ProofOutput) -> &SpecCounterexample {
    output.spec.as_ref().unwrap().outcomes[0]
        .replay
        .as_ref()
        .unwrap()
}

/// `A: if { ext1 } return` — chain positions 0..4.
fn one_if_chain() -> (Vec<u64>, Vec<codegraph_core::CallRecord>, Vec<PathStep>) {
    let chain = vec![A, MARKER_IF_TRUE, 0, MARKER_BRANCH_END, MARKER_RETURN];
    let calls = vec![call_record(A, "ext1", 2)];
    let path = vec![
        replay_step(ProofStepKind::Enter, 0, None, ""),
        replay_step(ProofStepKind::Branch, 1, Some("IF_TRUE"), ""),
        replay_step(ProofStepKind::Call, 2, None, "ext1"),
        replay_step(ProofStepKind::Return, 4, Some("RETURN"), ""),
    ];
    (chain, calls, path)
}

/// `A: if {ext1} else {ext2}; if {ext3} else {ext4}; return` — positions 0..11.
fn two_if_chain() -> (Vec<u64>, Vec<codegraph_core::CallRecord>, Vec<PathStep>) {
    let chain = vec![
        A,
        MARKER_IF_TRUE,
        0,
        MARKER_IF_FALSE,
        0,
        MARKER_BRANCH_END,
        MARKER_IF_TRUE,
        0,
        MARKER_IF_FALSE,
        0,
        MARKER_BRANCH_END,
        MARKER_RETURN,
    ];
    let calls = vec![
        call_record(A, "ext1", 2),
        call_record(A, "ext2", 4),
        call_record(A, "ext3", 7),
        call_record(A, "ext4", 9),
    ];
    // Taken path: first if then-arm, second if else-arm.
    let path = vec![
        replay_step(ProofStepKind::Enter, 0, None, ""),
        replay_step(ProofStepKind::Branch, 1, Some("IF_TRUE"), ""),
        replay_step(ProofStepKind::Call, 2, None, "ext1"),
        replay_step(ProofStepKind::Branch, 6, Some("IF_TRUE"), ""),
        replay_step(ProofStepKind::Call, 9, None, "ext4"),
        replay_step(ProofStepKind::Return, 11, Some("RETURN"), ""),
    ];
    (chain, calls, path)
}

fn straight_chain() -> (Vec<u64>, Vec<codegraph_core::CallRecord>, Vec<PathStep>) {
    let chain = vec![A, 0, MARKER_RETURN];
    let calls = vec![call_record(A, "ext1", 1)];
    let path = vec![
        replay_step(ProofStepKind::Enter, 0, None, ""),
        replay_step(ProofStepKind::Call, 1, None, "ext1"),
        replay_step(ProofStepKind::Return, 2, Some("RETURN"), ""),
    ];
    (chain, calls, path)
}

#[tokio::test]
async fn replay_policy_uniform_validated_unsteered() {
    let (chain, calls, path) = one_if_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    write_mock(&root, "ext1");

    let mut out = refuted_output(path, vec![(1, true)], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Policy).await;

    let replay = replay_of(&out);
    assert_eq!(replay.status, ReplayStatus::Validated);
    assert_eq!(replay.evidence, Some(ReplayEvidence::Unsteered));
    let json = serde_json::to_value(replay).unwrap();
    assert_eq!(json["status"], "validated");
    assert_eq!(json["evidence"], "unsteered");
}

#[tokio::test]
async fn replay_policy_mixed_polarity_not_attempted() {
    let (chain, calls, path) = two_if_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    for name in ["ext1", "ext2", "ext3", "ext4"] {
        write_mock(&root, name);
    }

    let mut out = refuted_output(
        path,
        vec![(1, true), (6, false)],
        &[],
        vec![ConvertedArg::Int(5)],
    );
    apply_replay(&mut out, &idx, &root, ReplayMode::Policy).await;

    let replay = replay_of(&out);
    match &replay.status {
        ReplayStatus::NotAttempted { reason } => {
            assert_eq!(reason, "path mixes branch polarities");
        }
        other => panic!("expected NotAttempted, got {other:?}"),
    }
    assert_eq!(replay.evidence, None);
}

#[tokio::test]
async fn replay_policy_missing_mocks_not_attempted() {
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Policy).await;

    let replay = replay_of(&out);
    match &replay.status {
        ReplayStatus::NotAttempted { reason } => {
            assert!(reason.contains("missing mocks: ext1"), "{reason}");
        }
        other => panic!("expected NotAttempted, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_auto_missing_mocks_no_guided_fallback() {
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Auto).await;

    // Missing mocks must stay NotAttempted: auto never falls back to guided
    // (which would synthesize zero mocks and cover only marker lowering).
    let replay = replay_of(&out);
    match &replay.status {
        ReplayStatus::NotAttempted { reason } => {
            assert!(reason.contains("missing mocks: ext1"), "{reason}");
        }
        other => panic!("expected NotAttempted, got {other:?}"),
    }
    assert_eq!(replay.evidence, None);
}

#[tokio::test]
async fn replay_guided_straight_line_validated() {
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Guided).await;

    let replay = replay_of(&out);
    assert_eq!(replay.status, ReplayStatus::Validated);
    assert_eq!(replay.evidence, Some(ReplayEvidence::Guided));
}

#[tokio::test]
async fn replay_guided_loop_path_not_attempted() {
    let chain = vec![A, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN];
    let calls = vec![call_record(A, "ext1", 2)];
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let path = vec![
        replay_step(ProofStepKind::Enter, 0, None, ""),
        replay_step(ProofStepKind::Loop, 1, Some("LOOP"), ""),
        replay_step(ProofStepKind::Call, 2, None, "ext1"),
        replay_step(ProofStepKind::Return, 4, Some("RETURN"), ""),
    ];
    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Guided).await;

    match &replay_of(&out).status {
        ReplayStatus::NotAttempted { reason } => {
            assert!(reason.contains("LOOP"), "{reason}");
        }
        other => panic!("expected NotAttempted, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_auto_mixed_polarity_validated_guided() {
    let (chain, calls, path) = two_if_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    for name in ["ext1", "ext2", "ext3", "ext4"] {
        write_mock(&root, name);
    }

    let mut out = refuted_output(
        path,
        vec![(1, true), (6, false)],
        &[],
        vec![ConvertedArg::Int(5)],
    );
    apply_replay(&mut out, &idx, &root, ReplayMode::Auto).await;

    let replay = replay_of(&out);
    assert_eq!(replay.status, ReplayStatus::Validated);
    assert_eq!(replay.evidence, Some(ReplayEvidence::Guided));
}

#[tokio::test]
async fn replay_ret_compared_only_without_mock_events() {
    // No calls at all: the compiled entry returns 0, so $ret=42 must mismatch.
    let idx = replay_index(vec![A, MARKER_RETURN], vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    let path = vec![
        replay_step(ProofStepKind::Enter, 0, None, ""),
        replay_step(ProofStepKind::Return, 1, Some("RETURN"), ""),
    ];
    let mut out = refuted_output(path, vec![], &[("$ret", ModelValue::Int(42))], vec![]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Guided).await;
    assert!(matches!(
        replay_of(&out).status,
        ReplayStatus::Mismatch { .. }
    ));
    assert_eq!(replay_of(&out).return_compared, Some(true));
    let report = out.report.as_ref().expect("report regenerated");
    assert!(
        report.contains("Replay return: compared to $ret"),
        "{report}"
    );
    assert!(
        report.contains("Replay: validated=0, mismatch=1"),
        "{report}"
    );

    // With a mock event the return comparison is skipped (mock results are
    // not the real callees), so the same $ret no longer blocks validation.
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let mut out = refuted_output(
        path,
        vec![],
        &[("$ret", ModelValue::Int(42))],
        vec![ConvertedArg::Int(5)],
    );
    apply_replay(&mut out, &idx, &root, ReplayMode::Guided).await;
    let replay = replay_of(&out);
    assert_eq!(replay.status, ReplayStatus::Validated);
    assert_eq!(replay.evidence, Some(ReplayEvidence::Guided));
    assert_eq!(replay.return_compared, Some(false));
    let report = out.report.as_ref().expect("report regenerated");
    assert!(
        report.contains("Replay return: skipped (mock events present)"),
        "{report}"
    );
    assert!(
        report.contains("Replay: validated=1, mismatch=0"),
        "{report}"
    );
}

#[tokio::test]
async fn replay_mode_off_leaves_output_unchanged() {
    let (chain, calls, path) = one_if_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let mut out = refuted_output(path, vec![(1, true)], &[], vec![ConvertedArg::Int(5)]);
    let before = serde_json::to_string(&out).unwrap();
    apply_replay(&mut out, &idx, &root, ReplayMode::Off).await;
    let after = serde_json::to_string(&out).unwrap();
    assert_eq!(before, after);
    assert_eq!(replay_of(&out).status, ReplayStatus::StructuralOnly);
}

/// End-to-end: with `[proof] replay_mode` absent (default auto), a refuted
/// spec outcome runs policy replay and reports `not_attempted` because the
/// fixture has no configured mocks.
#[cfg(feature = "solver-z3")]
#[tokio::test]
async fn proof_replay_mode_absent_defaults_to_auto() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\n");
    let out = proof_with(&api, &root, refuted_spec_args()).await;
    let refuted = out["spec"]["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["status"] == "refuted")
        .expect("refuted outcome");
    assert_eq!(refuted["replay"]["status"], "not_attempted");
    assert!(refuted["replay"].get("evidence").is_none());
}

#[tokio::test]
async fn replay_no_eligible_outcomes_warns() {
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    // No refuted outcome carries replayable evidence (e.g. solver="none"
    // leaves every obligation `unknown`): mode on, but nothing to attempt.
    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    out.spec.as_mut().unwrap().outcomes[0].status = ProofStatus::Unknown;
    out.spec.as_mut().unwrap().outcomes[0].replay = None;
    apply_replay(&mut out, &idx, &root, ReplayMode::Policy).await;

    let assumptions = &out.spec.as_ref().unwrap().assumptions;
    assert_eq!(assumptions.len(), 1, "{assumptions:?}");
    assert!(
        assumptions[0]
            .description
            .contains("0 eligible refuted outcomes"),
        "{}",
        assumptions[0].description
    );
    assert!(!assumptions[0].affects_proof);
}

#[tokio::test]
async fn replay_eligible_outcomes_no_warning() {
    let (chain, calls, path) = straight_chain();
    let idx = replay_index(chain, calls).await;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();

    let mut out = refuted_output(path, vec![], &[], vec![ConvertedArg::Int(5)]);
    apply_replay(&mut out, &idx, &root, ReplayMode::Guided).await;

    assert_eq!(replay_of(&out).status, ReplayStatus::Validated);
    assert!(out.spec.as_ref().unwrap().assumptions.is_empty());
}

/// Per-call `replay_mode` overrides the config value for that call only:
/// config off + per-call "guided" → sandbox replay runs and validates.
#[cfg(feature = "solver-z3")]
#[tokio::test]
async fn proof_replay_mode_per_call_overrides_config_off() {
    let (api, _dir, root) = api_with_simple_call_chain().await;
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\n");
    let mut args = refuted_spec_args();
    args["replay_mode"] = json!("guided");
    let out = proof_with(&api, &root, args).await;
    let refuted = out["spec"]["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["status"] == "refuted")
        .expect("refuted outcome");
    assert_eq!(
        refuted["replay"]["status"], "validated",
        "{}",
        refuted["replay"]
    );
    assert_eq!(refuted["replay"]["evidence"], "guided");
}

/// Per-call "off" wins over a config that enables replay.
#[cfg(feature = "solver-z3")]
#[tokio::test]
async fn proof_replay_mode_per_call_off_overrides_config() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(
        &root,
        "[proof]\nsolver = \"z3\"\nreplay_mode = \"guided\"\n",
    );
    let mut args = refuted_spec_args();
    args["replay_mode"] = json!("off");
    let out = proof_with(&api, &root, args).await;
    let refuted = out["spec"]["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["status"] == "refuted")
        .expect("refuted outcome");
    assert_eq!(refuted["replay"]["status"], "structural_only");
    assert!(refuted["replay"].get("evidence").is_none());
}

/// An unknown per-call replay_mode is a call error, not a silent fallback.
#[cfg(feature = "solver-z3")]
#[tokio::test]
async fn proof_replay_mode_unknown_value_is_error() {
    let (api, _dir, root) = api_with_call().await;
    write_proof_config(&root, "[proof]\nsolver = \"z3\"\n");
    let mut args = refuted_spec_args();
    args["replay_mode"] = json!("sometimes");
    let err = dispatch_with_api(
        &api,
        &root,
        DetailLevel::Minimal,
        OutputStyle::Minimal,
        false,
        "codegraph_proof",
        args,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("unsupported proof replay_mode"),
        "{err}"
    );
}
