//! End-to-end tests for `codegraph hook`.

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn hook_bin() -> &'static str {
    env!("CARGO_BIN_EXE_codegraph")
}

fn run_hook(dir: &Path, payload: &Value, agent: &str, explain: bool) -> String {
    run_hook_env(dir, payload, agent, explain, &[])
}

/// Like [`run_hook`], with extra environment for the child.
fn run_hook_env(
    dir: &Path,
    payload: &Value,
    agent: &str,
    explain: bool,
    envs: &[(&str, &str)],
) -> String {
    let mut cmd = Command::new(hook_bin());
    cmd.arg("hook")
        .arg("--agent")
        .arg(agent)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if explain {
        cmd.arg("--explain");
    }
    let mut child = cmd.spawn().expect("spawn codegraph hook");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write payload");
    let out = child.wait_with_output().expect("wait hook");
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_project(dir: &Path) {
    let status = Command::new(hook_bin())
        .arg("init")
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run codegraph init");
    assert!(status.success(), "codegraph init failed");
}

#[test]
fn pretooluse_normalizes_grep() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep foo src/" }
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(cmd.contains("-n"), "{cmd}");
    assert!(cmd.contains("-H"), "{cmd}");
    assert!(cmd.contains("--color=never"), "{cmd}");
    // Flags are in the option section, before the operands.
    let color = cmd.find("--color=never").unwrap();
    let pattern = cmd.find("foo").unwrap();
    assert!(color < pattern, "{cmd}");
}

#[test]
fn pretooluse_passes_through_unrelated_commands() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "sed -i 's/a/b/' file.txt" }
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

/// Pin `mode = "full"` for tests that assert block mechanics; the shipped
/// default is `adaptive`, which may skip or shorten the block.
fn pin_full_mode(root: &Path) {
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nmode = \"full\"\n",
    )
    .unwrap();
}

#[test]
fn posttooluse_enriches_real_grep_output() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    // A one-line hit is skipped by default; this pins the block itself.
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.starts_with("a.rs:1:fn foo() {"), "{updated}");
    assert!(updated.contains("-- codegraph enrichment --"), "{updated}");
    assert!(updated.contains("foo"), "{updated}");
    assert!(updated.contains("bar"), "{updated}");
}

#[test]
fn short_shell_grep_is_skipped_by_default() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {"
    });
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "a one-line shell hit should not carry a block"
    );

    let mut text = String::new();
    for entry in std::fs::read_dir(root.join(".codegraph/telemetry"))
        .expect("telemetry dir")
        .flatten()
    {
        text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    assert!(text.contains("\"trivial_shell_search\""), "{text}");
}

#[test]
fn short_shell_grep_in_a_test_file_still_enriches() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("tests/a.rs"),
        "fn check_closeness() {\n    assert!(true);\n}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    pin_full_mode(&root);

    // Mock/fixture/test hits are where a block changes the answer, so the
    // trivial-shell screen leaves them alone.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n check_closeness tests/a.rs" },
        "tool_result": "tests/a.rs:1:fn check_closeness() {"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("-- codegraph enrichment --"), "{updated}");
}

#[test]
fn posttooluse_skips_stale_index() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.rs");
    std::fs::write(&file, "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Edit after indexing → the stamp no longer matches.
    std::fs::write(&file, "fn foo() { /* changed */ }\n").unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() { /* changed */ }"
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

#[test]
fn native_grep_normalizes_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Grep",
        "cwd": root,
        "tool_input": { "pattern": "foo", "path": "a.rs" }
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let input = &v["hookSpecificOutput"]["updatedInput"];
    assert_eq!(input["output_mode"], "content");
    assert_eq!(input["-n"], true);
    assert_eq!(input["pattern"], "foo");
}

#[test]
fn native_grep_enriches_result() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    pin_full_mode(&root);
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Grep",
        "cwd": root,
        "tool_input": { "pattern": "foo", "path": "a.rs" },
        "tool_result": "a.rs:1:fn foo() {"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("codegraph enrichment"), "{updated}");
    assert!(updated.contains("bar"), "{updated}");
}

#[test]
fn find_enriches_source_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    pin_full_mode(&root);

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "find . -name 'a.rs'" },
        "tool_result": "./a.rs"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.starts_with("./a.rs"), "{updated}");
    assert!(updated.contains("foo"), "{updated}");
}

#[test]
fn find_exec_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "find . -name 'a.rs' -exec cat {} +" },
        "tool_result": "fn foo() {}"
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

#[test]
fn sed_enriches_read_only_range() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    pin_full_mode(&root);

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "sed -n '1p' a.rs" },
        "tool_result": "fn foo() {"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("codegraph enrichment"), "{updated}");
    assert!(updated.contains("foo"), "{updated}");
}

#[test]
fn sed_in_place_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "sed -i 's/a/b/' a.rs" },
        "tool_result": ""
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

#[test]
fn posttooluse_skips_non_code_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.md"), "# hello\nfoo\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n foo notes.md" },
        "tool_result": "notes.md:2:foo\n"
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(
        out.trim().is_empty(),
        "non-code file should not enrich: {out}"
    );
}

#[test]
fn posttooluse_enriches_top_level_const() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "const FOO: u32 = 42;\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    // One hit: the file-level block is what this covers, so turn the
    // trivial-shell skip off explicitly.
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n const a.rs" },
        "tool_result": "a.rs:1:const FOO: u32 = 42;\n"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(
        updated.contains("-- codegraph enrichment --"),
        "code file without enclosing symbol should still enrich: {updated}"
    );
}

#[test]
fn posttooluse_ambiguous_suffix_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("pkg/a")).unwrap();
    std::fs::create_dir_all(dir.path().join("pkg/b")).unwrap();
    std::fs::write(dir.path().join("pkg/a/mod.rs"), "fn foo() {}\n").unwrap();
    std::fs::write(dir.path().join("pkg/b/mod.rs"), "fn bar() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n fn mod.rs" },
        "tool_result": "mod.rs:1:fn foo() {}\n"
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(
        out.trim().is_empty(),
        "ambiguous suffix should not enrich: {out}"
    );
}

#[test]
fn pretooluse_normalizes_compound_cd_grep() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "cd src && grep -n foo ." }
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(
        cmd.contains("cd src && command grep"),
        "grep segment should be normalized past shell functions and spacing preserved: {cmd}"
    );
    assert!(cmd.contains("-n"), "{cmd}");
    assert!(cmd.contains("-H"), "{cmd}");
    assert!(cmd.contains("--color=never"), "{cmd}");
}

#[test]
fn posttooluse_semicolon_echo_produces_no_enrichment() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep foo; echo done" },
        "tool_result": "done\n"
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

#[test]
fn read_file_appends_symbol_summary() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {\n    bar();\n}\n\nfn bar() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs" },
        "tool_result": content
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    // Real content stays first; the block only appends.
    assert!(updated.starts_with(content), "{updated}");
    assert!(updated.contains("-- codegraph enrichment --"), "{updated}");
    assert!(updated.contains("foo"), "{updated}");
    assert!(updated.contains("bar"), "{updated}");
}

#[test]
fn read_window_keeps_only_intersecting_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {\n    bar();\n}\n\nfn bar() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Lines 1-3 only: `bar` starts at line 5 and is outside what was read.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs", "offset": 1, "limit": 3 },
        "tool_result": "fn foo() {\n    bar();\n}\n"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("foo"), "{updated}");
    assert!(
        !updated.contains("a.rs:5-5"),
        "symbol outside the read window should not be summarized: {updated}"
    );
}

#[test]
fn adaptive_read_emits_block() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {\n    bar();\n}\n\nfn bar() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    std::fs::write(
        dir.path().join(".codegraph/config.toml"),
        "[hooks]\nenabled = true\nmode = \"adaptive\"\n",
    )
    .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs" },
        "tool_result": content
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(
        out.contains("-- codegraph enrichment --"),
        "adaptive read must still emit a block: {out}"
    );
    // No empty JSON body: the block must carry symbol text, not `"sym":[]`.
    assert!(
        !out.contains("\"sym\":[]"),
        "empty evidence block leaked: {out}"
    );
}

#[test]
fn adaptive_grep_multi_match_emits_block() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {}\nfn bar() {}\nfn baz() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    std::fs::write(
        dir.path().join(".codegraph/config.toml"),
        "[hooks]\nenabled = true\nmode = \"adaptive\"\nskip_trivial_shell = false\n",
    )
    .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n \"fn \" a.rs" },
        "tool_result": "a.rs:1:fn foo() {}\na.rs:2:fn bar() {}\na.rs:3:fn baz() {}\n"
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(
        out.contains("-- codegraph enrichment --"),
        "adaptive grep with symbols must emit a block: {out}"
    );
    assert!(
        !out.contains("\"sym\":[]"),
        "empty evidence block leaked: {out}"
    );
}

#[test]
fn grep_in_unindexed_file_emits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // No symbols match, so the L2 body would be empty; hook must emit nothing.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n \"zzz_nonexistent_symbol\" a.rs" },
        "tool_result": ""
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(
        out.trim().is_empty(),
        "empty grep result produces no block: {out}"
    );
}

#[test]
fn empty_search_result_is_recorded_as_a_decision() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n \"into_data\\|try_into_data\" a.rs" },
        "tool_result": ""
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());

    let mut text = String::new();
    for entry in std::fs::read_dir(root.join(".codegraph/telemetry"))
        .expect("telemetry dir")
        .flatten()
    {
        text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    assert!(text.contains("\"reasons\":[\"empty_result\"]"), "{text}");
    assert!(text.contains("\"hits\":0"), "{text}");
}

#[test]
fn read_accepts_claude_file_path_key() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Read",
        "cwd": root,
        "tool_input": { "file_path": "a.rs" },
        "tool_result": content
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("-- codegraph enrichment --"), "{updated}");
}

#[test]
fn read_skips_non_code_file() {
    let dir = tempfile::tempdir().unwrap();
    let content = "# hello\nfoo\n";
    std::fs::write(dir.path().join("notes.md"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "notes.md" },
        "tool_result": content
    });
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "non-code file should not enrich a read"
    );
}

#[test]
fn read_skips_stale_index() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.rs");
    std::fs::write(&file, "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Edit after indexing → the stamp no longer matches.
    std::fs::write(&file, "fn foo() { /* changed */ }\n").unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs" },
        "tool_result": "fn foo() { /* changed */ }"
    });
    assert!(run_hook(&root, &payload, "claude", false).trim().is_empty());
}

#[test]
fn grok_read_sends_additional_context_not_updated_output() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {\n    bar();\n}\n\nfn bar() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Grok sends toolResult as an object (camelCase keys).
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "toolName": "Read",
        "toolInput": { "filePath": "a.rs" },
        "toolResult": {
            "type": "Read",
            "filePath": "a.rs",
            "content": content,
        },
    });
    let out = run_hook(&root, &payload, "grok", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let hso = v["hookSpecificOutput"]
        .as_object()
        .expect("hookSpecificOutput");

    // Grok Read must not get updatedToolOutput — the enrichment goes to
    // additionalContext instead so Grok's object schema stays valid.
    assert!(!hso.contains_key("updatedToolOutput"), "{out}");
    let ctx = hso
        .get("additionalContext")
        .and_then(|v| v.as_str())
        .expect("additionalContext for grok Read: {out}");
    assert!(ctx.contains("-- codegraph enrichment --"), "{ctx}");
    assert!(ctx.contains("foo"), "{ctx}");
    assert!(ctx.contains("bar"), "{ctx}");
}

#[test]
fn grok_read_truncated_sends_additional_context() {
    let dir = tempfile::tempdir().unwrap();
    let content = "fn foo() {}\n";
    std::fs::write(dir.path().join("a.rs"), content).unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "toolName": "Read",
        "toolInput": { "filePath": "a.rs" },
        "toolResult": {
            "type": "Read",
            "filePath": "a.rs",
            "content": content,
        },
        "toolResultTruncated": true,
    });
    let out = run_hook(&root, &payload, "grok", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let hso = v["hookSpecificOutput"]
        .as_object()
        .expect("hookSpecificOutput");
    let ctx = hso
        .get("additionalContext")
        .and_then(|v| v.as_str())
        .expect("additionalContext for truncated grok Read: {out}");
    assert!(ctx.contains("-- codegraph enrichment --"), "{ctx}");
    assert!(!hso.contains_key("updatedToolOutput"), "{out}");
}

#[test]
fn grok_grep_still_uses_updated_output() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    // This covers the Grok output shape, which needs a block to replace.
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": { "type": "Bash", "exit_code": 0, "output_for_prompt": "a.rs:1:fn foo() {" },
    });
    let out = run_hook(&root, &payload, "grok", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = &v["hookSpecificOutput"]["updatedToolOutput"];
    assert_eq!(updated["type"].as_str(), Some("Bash"), "{updated}");
    let prompt = updated["output_for_prompt"]
        .as_str()
        .expect("output_for_prompt for grok grep: {updated}");
    assert!(prompt.starts_with("a.rs:1:fn foo() {"), "{prompt}");
    assert!(prompt.contains("-- codegraph enrichment --"), "{prompt}");
    assert!(prompt.contains("bar"), "{prompt}");
}

#[test]
fn native_grep_disabled_by_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn foo() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\n[modules.native-grep]\nkind = \"tool\"\nenabled = false\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Grep",
        "cwd": root,
        "tool_input": { "pattern": "foo", "path": "a.rs" },
        "tool_result": "a.rs:1:fn foo() {}"
    });
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "native-grep enabled=false should suppress native enrichment"
    );
}

#[test]
fn grep_programs_setting_limits_routing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\n[modules.grep.settings]\nprograms = [\"egrep\"]\n",
    )
    .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();

    let grep = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep foo src/" }
    });
    assert!(
        run_hook(&root, &grep, "claude", false).trim().is_empty(),
        "grep is not in programs and should not normalize"
    );

    let egrep = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "egrep foo src/" }
    });
    let out = run_hook(&root, &egrep, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(cmd.contains("--color=never"), "{cmd}");
}

#[test]
fn posttooluse_adaptive_skips_unique_low_fan_in() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nmode = \"adaptive\"\n[intel]\nepsilon = 0\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {}"
    });
    // unique hit + low fan-in → L0 → no enrichment
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "adaptive L0 should skip enrichment"
    );
}

#[test]
fn posttooluse_adaptive_shadow_emits_full_and_logs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nmode = \"shadow\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {}"
    });
    let out = run_hook(&root, &payload, "claude", false);
    // shadow emits like full
    assert!(out.contains("-- codegraph enrichment --"), "{out}");
    assert!(out.contains("bar"), "{out}");
    // telemetry event should exist somewhere under .codegraph/telemetry
    // (hook writes to root/.codegraph/telemetry where root = payload.cwd;
    //   but root may be canonicalized while dir.path() may not)
    let candidates = [root, dir.path().to_path_buf()];
    let mut found = false;
    for cand in &candidates {
        // candidate 1: cand/.codegraph/telemetry
        // candidate 2: cand/.codegraph/.codegraph/telemetry (legacy double join)
        for tr in [
            cand.join(".codegraph").join("telemetry"),
            cand.join(".codegraph").join(".codegraph").join("telemetry"),
        ] {
            if let Ok(entries) = std::fs::read_dir(&tr) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("events-") && name.ends_with(".jsonl") {
                        if let Ok(content) = std::fs::read_to_string(entry.path()) {
                            if content.contains("enrichment_decision") {
                                found = true;
                                break;
                            }
                        }
                    }
                }
            }
            if found {
                break;
            }
        }
    }
    assert!(
        found,
        "shadow should log enrichment_decision under .codegraph/telemetry"
    );
}

#[test]
fn posttooluse_minimal_emits_pointer_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nmode = \"minimal\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {}"
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(out.contains("-- codegraph enrichment --"), "{out}");
    assert!(out.contains("a.rs:1"), "{out}");
}

#[test]
fn posttooluse_off_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    std::fs::write(
        dir.path().join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nmode = \"off\"\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {}"
    });
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "mode off should pass through"
    );
}

/// Write a big function whose body produces many grep hits on distinct lines.
/// Line 1 is an import (no symbol), so a hit there must block hijack.
fn write_big_fn(dir: &Path) {
    let mut src = String::from("use std::fmt;\n\nfn big() {\n");
    for i in 0..60 {
        src.push_str(&format!("    let value_{i} = compute({i});\n"));
    }
    src.push_str("}\n\nfn compute(n: u32) -> u32 {\n    n + 1\n}\n");
    std::fs::write(dir.join("big.rs"), src).unwrap();
}

/// `[hooks]` thresholds plus the per-module action that actually enables hijack.
fn hijack_config(dir: &Path, action: &str, extra: &str) {
    std::fs::write(
        dir.join(".codegraph").join("config.toml"),
        format!(
            "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\nhijack_min_bytes = 100\nhijack_max_bytes = 4000\nhijack_excerpt_lines = 3\n{extra}\n[modules.grep]\nkind = \"tool\"\n[modules.grep.settings]\naction = \"{action}\"\n"
        ),
    )
    .unwrap();
}

#[test]
fn posttooluse_hijacks_large_grep_output() {
    let dir = tempfile::tempdir().unwrap();
    write_big_fn(dir.path());
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    hijack_config(&root, "hijack", "");

    // 60 hits, all inside `big`, so every line resolves to a symbol.
    let mut output = String::new();
    for i in 4..=63 {
        output.push_str(&format!(
            "big.rs:{i}:    let value_{} = compute({});\n",
            i - 4,
            i - 4
        ));
    }
    let orig_len = output.len();
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH value big.rs" },
        "tool_result": output
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.starts_with("CodeGraph replaced"), "{updated}");
    assert!(updated.contains("big"), "{updated}");
    assert!(updated.contains("Full text"), "{updated}");
    assert!(
        updated.len() < orig_len,
        "replacement {} should be shorter than {orig_len}:\n{updated}",
        updated.len()
    );
}

#[test]
fn posttooluse_hijack_keeps_an_unmapped_hit_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    write_big_fn(dir.path());
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    hijack_config(&root, "hijack", "");

    // A hit on the `use` line maps to no symbol, so hijack must not drop it.
    let mut output = String::from("big.rs:1:use std::fmt;\n");
    for i in 4..=63 {
        output.push_str(&format!(
            "big.rs:{i}:    let value_{} = compute({});\n",
            i - 4,
            i - 4
        ));
    }
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH value big.rs" },
        "tool_result": output
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("CodeGraph replaced"), "{updated}");
    assert!(updated.contains("Unmapped matches"), "{updated}");
    assert!(updated.contains("use std::fmt;"), "{updated}");
}

#[test]
fn posttooluse_hijack_is_off_by_default() {
    let dir = tempfile::tempdir().unwrap();
    write_big_fn(dir.path());
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    // Default action is enrich; keep the block shape (not the adaptive level)
    // so the assertion is about hijack, not about the router.
    pin_full_mode(&root);

    let mut output = String::new();
    for i in 4..=63 {
        output.push_str(&format!(
            "big.rs:{i}:    let value_{} = compute({});\n",
            i - 4,
            i - 4
        ));
    }
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH value big.rs" },
        "tool_result": output
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(out.contains("-- codegraph enrichment --"), "{out}");
    assert!(!out.contains("CodeGraph replaced"), "{out}");
}

#[test]
fn read_block_is_a_compact_pointer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    pin_full_mode(&root);

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs" },
        "tool_result": "fn foo() {\n    bar();\n}\n\nfn bar() {}\n"
    });
    let out = run_hook(&root, &payload, "grok", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    // Grok read results are objects; the block arrives as context.
    let block = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext");
    assert!(block.contains("-- codegraph enrichment --"), "{block}");
    // Pointer form: counts inline, no caller/callee name list.
    assert!(block.contains("callers("), "{block}");
    assert!(!block.contains("  callers ("), "{block}");
    assert!(
        block.len() < 400,
        "pointer block grew to {} bytes:\n{block}",
        block.len()
    );
}

#[test]
fn posttooluse_block_is_capped() {
    let dir = tempfile::tempdir().unwrap();
    write_big_fn(dir.path());
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\nmax_block_bytes = 300\n",
    )
    .unwrap();

    let mut output = String::new();
    for i in 4..=63 {
        output.push_str(&format!(
            "big.rs:{i}:    let value_{} = compute({});\n",
            i - 4,
            i - 4
        ));
    }
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH value big.rs" },
        "tool_result": output
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    assert!(updated.contains("block truncated"), "{updated}");
    // The original grep output stays; only the appended block is capped.
    assert!(
        updated.len() < 3000,
        "output + block grew to {} bytes",
        updated.len()
    );
}

#[test]
fn posttooluse_shadow_records_would_hijack_without_replacing() {
    let dir = tempfile::tempdir().unwrap();
    write_big_fn(dir.path());
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    hijack_config(&root, "enrich", "");

    let mut output = String::new();
    for i in 4..=63 {
        output.push_str(&format!(
            "big.rs:{i}:    let value_{} = compute({});\n",
            i - 4,
            i - 4
        ));
    }
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH value big.rs" },
        "tool_result": output
    });
    let out = run_hook(&root, &payload, "claude", false);
    assert!(out.contains("-- codegraph enrichment --"), "{out}");
    assert!(!out.contains("CodeGraph replaced"), "{out}");

    let mut text = String::new();
    for entry in std::fs::read_dir(root.join(".codegraph/telemetry"))
        .expect("telemetry dir")
        .flatten()
    {
        text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    assert!(text.contains("shadow_would_hijack"), "{text}");
    assert!(text.contains("shadow_orig_bytes"), "{text}");
}

#[test]
fn posttooluse_points_at_the_graph_when_a_search_binary_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    for (output, bin) in [
        ("zsh: command not found: rg", "rg"),
        ("bash: rg: command not found", "rg"),
        ("/bin/sh: 1: fd: not found", "fd"),
    ] {
        let payload = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "run_terminal_command",
            "cwd": root,
            "tool_input": { "command": format!("{bin} foo src") },
            "tool_result": output
        });
        let out = run_hook(&root, &payload, "grok", false);
        let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
        let note = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_else(|| panic!("no note for {output}"));
        assert!(note.contains(bin), "{note}");
        assert!(
            note.contains("codegraph_") || note.contains("command find"),
            "{note}"
        );
        if bin == "rg" {
            assert!(note.contains("grep -rFn"), "{note}");
            assert!(note.contains("grep -rEn"), "{note}");
        }
    }

    // Prose that quotes the wording must not trigger the note either.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n 'not found' docs/hooks.md" },
        "tool_result": "234:found: rg`, `rg: not found`) and never on a path that merely contains \"not"
    });
    let out = run_hook(&root, &payload, "grok", false);
    assert!(!out.contains("is not installed"), "{out}");

    // A path that merely contains "not found" must not trigger the note.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -rn foo ." },
        "tool_result": "src/not found.txt:3:foo"
    });
    let out = run_hook(&root, &payload, "grok", false);
    assert!(!out.contains("is not installed"), "{out}");
}

#[test]
fn pretooluse_rewrites_rg_to_grep_when_enabled() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nrewrite_rg = true\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "rg -n foo crates/" }
    });
    let out = run_hook_env(&root, &payload, "grok", false, &[("CODEGRAPH_NO_RG", "1")]);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(cmd.starts_with("command grep -r -H -n -F"), "{cmd}");
    assert!(cmd.contains("--exclude-dir"), "{cmd}");
    assert!(cmd.contains("-- foo crates/"), "{cmd}");

    // Regex metachar: left untouched so the shell reports `command not found`
    // clearly instead of silently returning zero lines.
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "rg -n 'a|b' crates/" }
    });
    let out = run_hook_env(&root, &payload, "grok", false, &[("CODEGRAPH_NO_RG", "1")]);
    assert!(!out.contains("grep -r"), "{out}");

    // rg-only flag: left alone for the missing-binary note to explain.
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "rg --type rust foo" }
    });
    let out = run_hook_env(&root, &payload, "grok", false, &[("CODEGRAPH_NO_RG", "1")]);
    assert!(!out.contains("grep -r"), "{out}");
}

#[test]
fn pretooluse_leaves_rg_alone_when_rg_exists() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nrewrite_rg = true\n",
    )
    .unwrap();

    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "rg -n foo crates/" }
    });
    // CODEGRAPH_NO_RG=0 claims rg is installed: the command must keep using rg.
    let out = run_hook_env(&root, &payload, "grok", false, &[("CODEGRAPH_NO_RG", "0")]);
    assert!(!out.contains("command grep"), "{out}");
}

#[test]
fn pretooluse_leaves_rg_alone_without_the_option() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "rg -n foo crates/" }
    });
    let out = run_hook(&root, &payload, "grok", false);
    assert!(!out.contains("grep -r"), "{out}");
}

#[test]
fn posttooluse_enriches_unchanged_files_after_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn alpha() {}\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn beta() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Edit only a.rs: its hits are stale, b.rs is still indexed exactly.
    std::fs::write(root.join("a.rs"), "fn alpha() { /* edited */ }\n").unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -rn 'fn' ." },
        "tool_result": "a.rs:1:fn alpha() { /* edited */ }\nb.rs:1:fn beta() {}"
    });
    let out = run_hook(&root, &payload, "claude", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let updated = v["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .expect("updated output");
    let block = updated
        .split("-- codegraph enrichment --")
        .nth(1)
        .unwrap_or_else(|| panic!("no block added: {updated}"));
    assert!(block.contains("b.rs"), "{block}");
    assert!(!block.contains("a.rs"), "{block}");
}

#[test]
fn read_of_an_unchanged_file_still_enriches_after_another_edit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn alpha() {}\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn beta() {}\n").unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("a.rs"), "fn alpha() { /* edited */ }\n").unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "b.rs" },
        "tool_result": "fn beta() {}\n"
    });
    let out = run_hook(&root, &payload, "grok", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let block = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext");
    assert!(block.contains("beta"), "{block}");

    // The edited file itself gets no block.
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "cwd": root,
        "tool_input": { "target_file": "a.rs" },
        "tool_result": "fn alpha() { /* edited */ }\n"
    });
    assert!(run_hook(&root, &payload, "grok", false).trim().is_empty());
}

fn indexed_grep_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn foo() {\n    bar();\n}\n\nfn bar() {}\n",
    )
    .unwrap();
    init_project(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join(".codegraph").join("config.toml"),
        "[hooks]\nenabled = true\nskip_trivial_shell = false\nmode = \"full\"\n",
    )
    .unwrap();
    (dir, root)
}

#[test]
fn antigravity_pretooluse_overwrites_commandline() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hookEventName": "PreToolUse",
        "toolCall": {
            "id": "toolu_1",
            "name": "run_command",
            "args": { "CommandLine": "grep foo a.rs" }
        },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "antigravity", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    assert_eq!(v["decision"], "allow");
    let cmd = v["overwrite"]["CommandLine"].as_str().expect("CommandLine");
    assert!(cmd.contains("-n") && cmd.contains("-H"), "{cmd}");
}

#[test]
fn codex_pretooluse_allows_with_updated_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "grep foo a.rs" },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "codex", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(cmd.contains("-n"), "{cmd}");
}

#[test]
fn cursor_pretooluse_returns_permission_and_updated_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "preToolUse",
        "tool_name": "Shell",
        "tool_input": { "command": "grep foo a.rs" },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "cursor", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    assert_eq!(v["hookSpecificOutput"]["permission"], "allow");
    assert!(v["hookSpecificOutput"]["updated_input"]["command"]
        .as_str()
        .unwrap()
        .contains("-n"));
}

#[test]
fn codex_posttooluse_uses_additional_context() {
    let (_dir, root) = indexed_grep_fixture();
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_response": { "output": "a.rs:1:fn foo() {" },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "codex", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let block = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext");
    assert!(block.contains("-- codegraph enrichment --"), "{block}");
    assert!(v["hookSpecificOutput"].get("updatedToolOutput").is_none());
}

#[test]
fn antigravity_posttooluse_replaces_result() {
    let (_dir, root) = indexed_grep_fixture();
    let payload = json!({
        "hookEventName": "PostToolUse",
        "toolCall": {
            "id": "toolu_2",
            "name": "run_command",
            "args": { "CommandLine": "grep -nH foo a.rs" }
        },
        "result": "a.rs:1:fn foo() {",
        "cwd": root
    });
    let out = run_hook(&root, &payload, "antigravity", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let replaced = v["overwriteResult"].as_str().expect("overwriteResult");
    assert!(replaced.starts_with("a.rs:1:fn foo() {"), "{replaced}");
    assert!(
        replaced.contains("-- codegraph enrichment --"),
        "{replaced}"
    );
}

#[test]
fn auto_agent_uses_grok_shape_for_pascal_events() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "grep foo a.rs" },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "auto", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    assert!(v["hookSpecificOutput"]["updatedInput"]["command"].is_string());
    assert!(v.get("overwrite").is_none());
}

#[test]
fn auto_agent_uses_cursor_shape_for_camel_events() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "preToolUse",
        "tool_name": "Shell",
        "tool_input": { "command": "grep foo a.rs" },
        "cwd": root
    });
    let out = run_hook(&root, &payload, "auto", false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    assert_eq!(v["hookSpecificOutput"]["permission"], "allow");
    assert!(v["hookSpecificOutput"]["updated_input"]["command"].is_string());
}

#[test]
fn duplicate_tool_call_is_claimed_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "tool_input": { "command": "grep foo a.rs" },
        "tool_call_id": "tu-dup",
        "session_id": "s-dup",
        "cwd": root
    });
    assert!(!run_hook(&root, &payload, "claude", false).trim().is_empty());
    assert!(
        run_hook(&root, &payload, "claude", false).trim().is_empty(),
        "second delivery of the same tool call must be suppressed"
    );
}
