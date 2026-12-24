//! End-to-end tests for `codegraph hook`.

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn hook_bin() -> &'static str {
    env!("CARGO_BIN_EXE_codegraph")
}

fn run_hook(dir: &Path, payload: &Value, explain: bool) -> String {
    let mut cmd = Command::new(hook_bin());
    cmd.arg("hook")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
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
    let out = run_hook(&root, &payload, false);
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -nH foo a.rs" },
        "tool_result": "a.rs:1:fn foo() {"
    });
    let out = run_hook(&root, &payload, false);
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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
    let out = run_hook(&root, &payload, false);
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
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Grep",
        "cwd": root,
        "tool_input": { "pattern": "foo", "path": "a.rs" },
        "tool_result": "a.rs:1:fn foo() {"
    });
    let out = run_hook(&root, &payload, false);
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

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "find . -name 'a.rs'" },
        "tool_result": "./a.rs"
    });
    let out = run_hook(&root, &payload, false);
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "sed -n '1p' a.rs" },
        "tool_result": "fn foo() {"
    });
    let out = run_hook(&root, &payload, false);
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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
    let out = run_hook(&root, &payload, false);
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

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "grep -n const a.rs" },
        "tool_result": "a.rs:1:const FOO: u32 = 42;\n"
    });
    let out = run_hook(&root, &payload, false);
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
    let out = run_hook(&root, &payload, false);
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
    let out = run_hook(&root, &payload, false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(
        cmd.contains("cd src && grep"),
        "grep segment should be normalized and spacing preserved: {cmd}"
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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
    let out = run_hook(&root, &payload, false);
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
    let out = run_hook(&root, &payload, false);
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
        run_hook(&root, &payload, false).trim().is_empty(),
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
    assert!(run_hook(&root, &payload, false).trim().is_empty());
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
        run_hook(&root, &payload, false).trim().is_empty(),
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
        run_hook(&root, &grep, false).trim().is_empty(),
        "grep is not in programs and should not normalize"
    );

    let egrep = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "run_terminal_command",
        "cwd": root,
        "tool_input": { "command": "egrep foo src/" }
    });
    let out = run_hook(&root, &egrep, false);
    let v: Value = serde_json::from_str(out.trim()).expect("hook JSON");
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .expect("updated command");
    assert!(cmd.contains("--color=never"), "{cmd}");
}
