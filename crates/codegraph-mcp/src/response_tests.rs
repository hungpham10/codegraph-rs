use super::*;

fn text(output: ToolOutput) -> String {
    match output {
        ToolOutput::Text { text, .. } => text,
        ToolOutput::Error(error) => panic!("{error}"),
    }
}

fn symbol() -> Value {
    json!({"id":100,"name":"example","kind":"function","scope":"global",
        "scope_id":0,"type_ref":0,"type_name":null,"file":"/repo/a.rs","line":2,
        "end_line":9,"signature":"fn example()","doc":"Long documentation",
        "annotations":[],"language":"rust"})
}

#[test]
fn nested_symbols_respect_all_detail_and_format_combinations() {
    for (detail, size) in [
        (DetailLevel::Minimal, 5),
        (DetailLevel::Medium, 6),
        (DetailLevel::Verbose, 14),
    ] {
        for style in [OutputStyle::Minimal, OutputStyle::Medium] {
            let input = json!({"symbol":symbol(),"matches":[symbol()],"source":"fn example() {\n    false\n}"});
            let output =
                tools::format_response("/repo", &input.to_string(), detail, style).unwrap();
            let result: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(result["source"], input["source"]);
            if style == OutputStyle::Minimal {
                assert!(!output.contains('\n'));
                assert_eq!(result["symbol"].as_array().unwrap().len(), size);
                assert_eq!(result["matches"][0], result["symbol"]);
                assert_eq!(result["symbol"][if size == 14 { 7 } else { 3 }], "a.rs");
            } else {
                assert_eq!(result["symbol"]["file"], "a.rs");
                assert_eq!(
                    result["symbol"].get("doc").is_some(),
                    detail == DetailLevel::Verbose
                );
                assert_eq!(
                    result["symbol"].get("signature").is_some(),
                    detail != DetailLevel::Minimal
                );
            }
        }
    }
}

#[test]
fn repeated_records_are_smaller_and_decodable() {
    let records: Vec<_> = (0..30)
        .map(|i| json!({"path":"/repo/a.rs","language":"rust","bytes":i,"lines":0}))
        .collect();
    let input = json!({"files":records,"total":0,"resume":"cursor-1","chain":[0,100,101]});
    let compact = tools::format_response(
        "/repo",
        &input.to_string(),
        DetailLevel::Minimal,
        OutputStyle::Minimal,
    )
    .unwrap();
    let medium = tools::format_response(
        "/repo",
        &input.to_string(),
        DetailLevel::Minimal,
        OutputStyle::Medium,
    )
    .unwrap();
    let result: Value = serde_json::from_str(&compact).unwrap();
    assert_eq!(
        result["files"]["columns"],
        json!(["bytes", "language", "lines", "path"])
    );
    assert_eq!(result["files"]["rows"][0], json!([0, "rust", 0, "a.rs"]));
    assert_eq!(result["total"], 0);
    assert_eq!(result["resume"], "cursor-1");
    assert_eq!(result["chain"], input["chain"]);
    assert!(compact.len() < medium.len() / 2);
    println!(
        "Record fixture: compact={} bytes, medium={} bytes",
        compact.len(),
        medium.len()
    );
}

#[test]
fn api_emitted_payloads_keep_sentinels_through_the_formatter() {
    // Path thật: codegraph-api tools (diff/sandbox) → emit_value → MCP formatter.
    let full = json!({"symbols":[symbol()]});
    let raw = codegraph_api::tools::emit_value("/repo", full).unwrap();
    let out =
        tools::format_response("/repo", &raw, DetailLevel::Verbose, OutputStyle::Minimal).unwrap();
    let result: Value = serde_json::from_str(&out).unwrap();
    // Minimal dựng mảng 14 cell từ object-symbol (thứ tự theo symbol_json);
    // sentinel phải là số 0 / [] gốc, không phải null do prune xảy ra trước.
    let cells = result["symbols"][0].as_array().unwrap();
    assert_eq!(cells.len(), 14);
    assert_eq!(cells[7], "a.rs");
    assert_eq!(cells[4], json!(0));
    assert_eq!(cells[5], json!(0));
    assert_eq!(cells[9], json!(9));
    assert_eq!(cells[12], json!([]));
}

#[test]
fn document_values_and_annotation_args_are_preserved() {
    for value in [
        json!(false),
        json!(null),
        json!(""),
        json!([]),
        json!({"file":"/repo/literal","enabled":false}),
    ] {
        let input =
            json!({"value":value,"args":{"enabled":false,"empty":""},"path":"/repo/a.json"});
        for style in [OutputStyle::Minimal, OutputStyle::Medium] {
            let output =
                tools::format_response("/repo", &input.to_string(), DetailLevel::Minimal, style)
                    .unwrap();
            let result: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(result["value"], input["value"]);
            assert_eq!(result["args"], input["args"]);
            assert_eq!(result["path"], "a.json");
        }
    }
}

#[test]
fn minimal_format_name_round_trips() {
    assert_eq!(OutputStyle::parse("minimal"), Some(OutputStyle::Minimal));
    assert_eq!(OutputStyle::Minimal.as_str(), "minimal");
    assert_eq!(OutputStyle::default(), OutputStyle::Minimal);
    assert_eq!(OutputStyle::parse("medium"), Some(OutputStyle::Medium));
    assert_eq!(OutputStyle::Medium.as_str(), "medium");
}

#[test]
fn every_registered_tool_advertises_output_controls() {
    let tools = tools::rmcp_tools();
    // 39 visible tools: one merged flow tool, no hidden aliases,
    // `codegraph_proof`, and `codegraph_file_symbols`.
    assert_eq!(tools.len(), 39);
    for tool in tools {
        let props = &tool.input_schema["properties"];
        assert!(props.get("detail").is_some(), "{}", tool.name);
        let key = if tool.name == "codegraph_graphdoc_ingest" {
            "output_format"
        } else {
            "format"
        };
        assert_eq!(
            props[key]["enum"],
            json!(["minimal", "medium"]),
            "{}",
            tool.name
        );
        if tool.name == "codegraph_graphdoc_ingest" {
            assert_eq!(
                props["format"]["enum"],
                json!(["hcl", "yaml", "json", "toml", "nginx", "markdown"])
            );
        }
    }
}

#[test]
fn skill_tool_references_exist_in_registry() {
    // Collect all tool names referenced in skills/**/SKILL.md
    let skill_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("skills");
    let mut referenced = std::collections::HashSet::new();
    for entry in std::fs::read_dir(&skill_dir).expect("skills dir") {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            let skill_file = entry.path().join("SKILL.md");
            if skill_file.exists() {
                let content = std::fs::read_to_string(&skill_file).unwrap();
                for line in content.lines() {
                    // Match codegraph_<tool_name> patterns that look like tool calls
                    // Use a simple regex to find tool references
                    if let Some(start) = line.find("codegraph_") {
                        let rest = &line[start..];
                        // Find the word boundary after codegraph_xxx_yyy (at least two underscores)
                        let end = rest
                            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .unwrap_or(rest.len());
                        let candidate = &rest[..end];
                        // Only add if it looks like a full tool name (contains at least two underscores after codegraph_)
                        // e.g., codegraph_graphbin_list, codegraph_graphdoc_search
                        // This excludes generic references like codegraph_graphdoc_* or codegraph_graphbin_*
                        if candidate.matches('_').count() >= 2 {
                            // Exclude wildcard/family references
                            if !candidate.ends_with('_') && !candidate.ends_with("*") {
                                referenced.insert(candidate.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    // Collect all registered tool names from tool_defs() (without codegraph__ prefix)
    let tool_defs = tools::tool_defs();
    let registered: std::collections::HashSet<_> = tool_defs.iter().map(|d| d.name).collect();

    // Check that every referenced tool exists in the registry
    for tool in &referenced {
        if !registered.contains(tool.as_str()) {
            panic!("Skill references unknown tool: {tool} (registered: {registered:?})");
        }
    }

    // Also check the reverse: tools that are in registry but not documented in any skill (optional warning)
    // We don't fail on this, but it's useful info
    let mut undocumented = Vec::new();
    for tool in &registered {
        if !referenced.contains(*tool) {
            undocumented.push((*tool).to_string());
        }
    }
    if !undocumented.is_empty() {
        eprintln!("Tools not referenced in any skill: {undocumented:?}");
    }
}

#[tokio::test]
async fn server_routes_share_formatting_and_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let server = CodegraphServer::new();
    let init = text(
        server
            .run_tool(
                "codegraph_init",
                json!({"path":dir.path(),"index":false,"detail":"minimal","format":"minimal"}),
            )
            .await
            .unwrap(),
    );
    assert!(!init.contains('\n'));
    assert_eq!(server.session.detail().await, DetailLevel::Minimal);
    for name in ["codegraph_status", "codegraph_query_usage_report"] {
        let compact = text(server.run_tool(name, json!({})).await.unwrap());
        assert!(!compact.contains('\n'), "{name}: {compact}");
        serde_json::from_str::<Value>(&compact).unwrap();
        let medium = text(
            server
                .run_tool(name, json!({"format":"medium"}))
                .await
                .unwrap(),
        );
        assert!(medium.contains('\n'), "{name}: {medium}");
    }
    let context = text(
        server
            .run_tool("codegraph_context", json!({"query":"missing"}))
            .await
            .unwrap(),
    );
    assert_eq!(
        serde_json::from_str::<Value>(&context).unwrap()["query"],
        "missing"
    );
    let path = server.session.root().await.unwrap().join("data.json");
    std::fs::write(&path, r#"{"enabled":false,"empty":""}"#).unwrap();
    let ingest = text(
        server
            .run_tool(
                "codegraph_graphdoc_ingest",
                json!({"path":path,"format":"json","output_format":"medium"}),
            )
            .await
            .unwrap(),
    );
    assert!(ingest.contains('\n'));
    let ingest: Value = serde_json::from_str(&ingest).unwrap();
    assert_eq!(ingest["path"], "data.json");
    let listed = text(
        server
            .run_tool("codegraph_graphdoc_list", json!({}))
            .await
            .unwrap(),
    );
    assert!(!listed.contains('\n'));
    let search = text(
        server
            .run_tool("codegraph_graphdoc_search", json!({"pattern":"enabled"}))
            .await
            .unwrap(),
    );
    assert!(search.contains("false"), "{search}");
    let removed = text(
        server
            .run_tool(
                "codegraph_graphdoc_remove",
                json!({"doc_id":ingest["doc_id"]}),
            )
            .await
            .unwrap(),
    );
    assert!(!removed.contains('\n'));
    let deinit = text(
        server
            .run_tool("codegraph_deinit", json!({}))
            .await
            .unwrap(),
    );
    assert!(!deinit.contains('\n'));
    assert!(matches!(
        server
            .run_tool("codegraph_graphcode_stats", json!({}))
            .await
            .unwrap(),
        ToolOutput::Error(_)
    ));
}

/// Completeness metadata must survive both output styles: a capped result
/// reports `complete: false` plus its reasons, and an uncapped one says true.
#[test]
fn completeness_survives_formatting() {
    for style in [OutputStyle::Minimal, OutputStyle::Medium] {
        let capped = json!({
            "entry": 100,
            "status": {"Partial": {"reason": "PathCap"}},
            "completeness": {
                "limits": {"max_states": 10, "max_steps": 20, "max_depth": 4, "max_loop_iter": 1, "max_paths": 1, "hit": ["PathCap"]},
                "complete": false,
                "reasons": ["PathCap"]
            }
        });
        let out = tools::format_response("/repo", &capped.to_string(), DetailLevel::Minimal, style)
            .unwrap();
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            result["completeness"]["complete"],
            json!(false),
            "style {style:?}"
        );
        assert_eq!(result["completeness"]["reasons"], json!(["PathCap"]));
        assert_eq!(result["completeness"]["limits"]["max_paths"], json!(1));

        let full = json!({
            "entry": 100,
            "completeness": {"limits": {"max_paths": 0}, "complete": true, "reasons": []}
        });
        let out = tools::format_response("/repo", &full.to_string(), DetailLevel::Minimal, style)
            .unwrap();
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            result["completeness"]["complete"],
            json!(true),
            "style {style:?}"
        );
    }
}

#[test]
fn replay_evidence_survives_formatting() {
    for style in [OutputStyle::Minimal, OutputStyle::Medium] {
        let input = json!({
            "status": "refuted",
            "claim": {"kind": "Spec", "data": {"entry_id": 100}},
            "evidence": [],
            "completeness": {
                "fully_explored": true,
                "budget_exhausted": false,
                "reasons": [],
                "paths_examined": 1,
                "states_examined": 1
            },
            "counterexample": null,
            "spec": {
                "status": "refuted",
                "vcs": [],
                "outcomes": [{
                    "kind": "assertion",
                    "status": "refuted",
                    "at": {"chain_pos": 4, "line": 3},
                    "model": {"values": {"x": {"kind": "int", "value": 0}}},
                    "replay": {
                        "args": [{"kind": "int", "value": 0}],
                        "status": "structural_only",
                        "path": [{
                            "step_kind": "call",
                            "chain_pos": 2,
                            "symbol_id": 200,
                            "symbol_name": "target",
                            "file": "/repo/a.rs",
                            "line": 2,
                            "marker": null,
                            "condition": null
                        }]
                    }
                }],
                "unsupported": [],
                "assumptions": [],
                "completeness": {
                    "fully_explored": true,
                    "budget_exhausted": false,
                    "reasons": [],
                    "paths_examined": 1,
                    "states_examined": 1
                }
            },
            "report": "Proof Report: structural_only"
        });
        let out = tools::format_response("/repo", &input.to_string(), DetailLevel::Minimal, style)
            .unwrap();
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            result["spec"]["outcomes"][0]["replay"]["status"], "structural_only",
            "style {style:?}"
        );
        assert_eq!(
            result["spec"]["outcomes"][0]["replay"]["args"][0]["value"],
            json!(0)
        );
        assert_eq!(
            result["spec"]["outcomes"][0]["replay"]["path"][0]["symbol_name"],
            "target"
        );
        assert_eq!(result["report"], "Proof Report: structural_only");
    }
}
