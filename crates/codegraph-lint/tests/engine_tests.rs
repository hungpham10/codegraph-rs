//! End-to-end tests: build an in-memory CodeGraph from a fixture and evaluate
//! the policy. Fixtures live under `tests/fixtures/`.

use codegraph_graph::parse_unified_diff;
use codegraph_lint::coverage::measure;
use codegraph_lint::engine::{evaluate, CheckScope};
use codegraph_lint::index::build_index;
use codegraph_lint::packs::{self, Registry, SECURITY_PACK};
use codegraph_lint::policy;
use codegraph_lint::rhai::RhaiRuleLib;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

async fn index_for(name: &str) -> (PathBuf, codegraph_graph::GraphIndex) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let root_utf8 = camino::Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let idx = build_index(&root_utf8).await.unwrap();
    (root, idx)
}

/// Load a fixture's policy, failing loudly when the file is missing.
///
/// `.codegraph/` is gitignored at the repo root; without this assertion a
/// fixture policy that never got committed makes `load_policy` return defaults
/// and the tests fail with confusing "no violations" messages.
fn fixture_policy(root: &Path) -> policy::Policy {
    let (p, found) = policy::load_policy(root);
    assert!(
        found.is_some(),
        "fixture policy missing: {}/.codegraph/policy.toml (is it ignored by git?)",
        root.display()
    );
    p
}

fn rules_for(report: &codegraph_lint::engine::CheckReport, symbol: &str) -> HashSet<String> {
    report
        .violations
        .iter()
        .filter(|v| v.symbol == symbol)
        .map(|v| v.rule.clone())
        .collect()
}

#[tokio::test]
async fn rustshop_flags_every_rule_category() {
    let (root, idx) = index_for("rustshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();

    let place = rules_for(&report, "place_order");
    assert!(
        place.contains("architecture.boundary"),
        "expected boundary violation, got {place:?}"
    );
    assert!(
        place.contains("style.function.max_parameters"),
        "expected max_parameters violation, got {place:?}"
    );
    assert!(
        place.contains("style.naming"),
        "expected naming violation, got {place:?}"
    );

    assert!(rules_for(&report, "compute_big").contains("style.function.max_lines"));
    assert!(rules_for(&report, "unreached_logic").contains("testing.missing_test"));
}

#[tokio::test]
async fn rustshop_diff_scope_narrows_to_changed_file() {
    let (root, idx) = index_for("rustshop").await;
    let p = fixture_policy(&root);

    // A hunk covering only `compute_big` (lines 6..41) of price_service.rs.
    let diff = "\
diff --git a/src/services/price_service.rs b/src/services/price_service.rs
--- a/src/services/price_service.rs
+++ b/src/services/price_service.rs
@@ -6,36 +6,36 @@ impl PriceService {
+// edited
";
    let parsed = parse_unified_diff(diff).unwrap();
    let report = evaluate(&idx, &CheckScope::Diff(parsed), &p, &root)
        .await
        .unwrap();

    // Only `compute_big` overlaps the hunk; the controller's issues are out of scope.
    assert_eq!(report.violations.len(), 1, "got {:?}", report.violations);
    assert_eq!(report.violations[0].symbol, "compute_big");
    assert_eq!(report.violations[0].rule, "style.function.max_lines");
}

#[tokio::test]
async fn cleanshop_has_no_violations() {
    let (root, idx) = index_for("cleanshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    assert!(
        report.violations.is_empty(),
        "expected zero violations, got {:?}",
        report.violations
    );
}

#[tokio::test]
async fn secshop_flags_declarative_and_custom_rules() {
    let (root, idx) = index_for("secshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();

    // declarative deny_symbol (constant name pattern)
    assert!(
        rules_for(&report, "API_KEY").contains("security.deny_symbol"),
        "expected security.deny_symbol on API_KEY, got {:?}",
        rules_for(&report, "API_KEY")
    );
    // declarative deny_call (denied callee)
    assert!(
        rules_for(&report, "run_script").contains("security.deny_call"),
        "expected security.deny_call on run_script, got {:?}",
        rules_for(&report, "run_script")
    );
    // team-authored rhai rule template (custom rule)
    assert!(
        rules_for(&report, "may_panic").contains("team.no_panic"),
        "expected team.no_panic on may_panic, got {:?}",
        rules_for(&report, "may_panic")
    );
}

#[tokio::test]
async fn no_underscore_prefix_flags_parameters_and_variables() {
    let (root, idx) = index_for("undershop").await;
    let mut p = policy::Policy::default();
    p.rhai.rules.push(policy::RuleEntry {
        use_script: "style.no_underscore_prefix".to_string(),
        severity: Some(policy::Severity::Required),
        ..Default::default()
    });

    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    let flagged: Vec<&str> = report
        .violations
        .iter()
        .filter(|v| v.rule == "style.no_underscore_prefix")
        .map(|v| v.symbol.as_str())
        .collect();

    assert!(flagged.contains(&"_unused"), "flagged: {flagged:?}");
    assert!(flagged.contains(&"_guard"), "flagged: {flagged:?}");
    assert!(!flagged.contains(&"value"), "flagged: {flagged:?}");
}

#[tokio::test]
async fn no_underscore_prefix_is_opt_in() {
    let (root, idx) = index_for("undershop").await;
    let p = policy::Policy::default();
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    assert!(report
        .violations
        .iter()
        .all(|v| v.rule != "style.no_underscore_prefix"));
}

#[test]
fn pack_install_copies_files_and_is_idempotent_and_merges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // No policy yet, just install the pack.
    packs::add_pack(root, &SECURITY_PACK).unwrap();
    let rule = root.join(".codegraph/rules/security.dangerous_exec.rhai");
    let frag = root.join(".codegraph/packs/security.policy.toml");
    assert!(rule.exists(), "pack script not installed");
    assert!(frag.exists(), "pack fragment not installed");

    // Idempotent: second install must not overwrite (and must not error).
    let before = std::fs::read(&rule).unwrap();
    packs::add_pack(root, &SECURITY_PACK).unwrap();
    assert_eq!(
        std::fs::read(&rule).unwrap(),
        before,
        "pack install overwrote a file"
    );

    // With a minimal main policy, the fragment is merged and the pack scripts compile.
    std::fs::write(
        root.join(".codegraph/policy.toml"),
        "[rhai]\nrule_dirs = [\".codegraph/rules\"]\n",
    )
    .unwrap();
    let (p, found) = policy::load_policy(root);
    assert!(found.is_some(), "policy not found after pack install");
    let uses_security: Vec<&str> = p.rhai.rules.iter().map(|r| r.use_script.as_str()).collect();
    assert!(
        uses_security.contains(&"security.dangerous_exec"),
        "pack fragment rules not merged: {uses_security:?}"
    );

    // The pack's rhai scripts must compile as a rule library.
    let lib = RhaiRuleLib::load(root, &p.rhai.rule_dirs);
    assert!(
        lib.is_ok(),
        "pack scripts failed to compile: {:?}",
        lib.err()
    );
}

// A minimal rhai rule used by the include/registry tests.
const DEMO_RULE: &str = r#"
const ADVICE = "demo rule for testing includes";
fn check(sym) {
    if sym.name == "smell_me" {
        "found smell_me"
    }
}
"#;

/// `[[include]] path = "<pack>"` pulls a pack's fragment + rules into the
/// policy without copying files into the repo.
#[test]
fn include_local_path_pulls_pack_rules() {
    let reg = tempfile::tempdir().unwrap();
    let pack = reg.path().join("demo");
    std::fs::create_dir_all(pack.join("rules")).unwrap();
    std::fs::write(
        pack.join("policy.fragment.toml"),
        "[[rhai.rule]]\nuse = \"demo.smell\"\n",
    )
    .unwrap();
    std::fs::write(pack.join("rules/demo.smell.rhai"), DEMO_RULE).unwrap();

    let proj = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(proj.path().join(".codegraph")).unwrap();
    std::fs::write(
        proj.path().join(".codegraph/policy.toml"),
        format!(
            "version = 1\n\n[[include]]\npath = \"{}\"\n",
            pack.display()
        ),
    )
    .unwrap();

    let (mut policy, found) = policy::load_policy(proj.path());
    assert!(found.is_some(), "policy not found");
    packs::expand_includes(&mut policy, proj.path(), None).unwrap();

    assert!(
        policy
            .rhai
            .rules
            .iter()
            .any(|r| r.use_script == "demo.smell"),
        "pack fragment not merged into policy"
    );
    let lib = RhaiRuleLib::load(proj.path(), &policy.rhai.rule_dirs)
        .expect("rule library should compile");
    assert!(
        lib.instances(&policy)
            .iter()
            .any(|i| i.rule_id == "demo.smell"),
        "pack rule not instantiated"
    );
}

/// A `[[include]]` with `name` but no configured registry must error loudly.
#[test]
fn include_name_without_registry_errors() {
    let mut p = policy::Policy::default();
    p.includes.push(policy::IncludeEntry {
        name: Some("x".into()),
        ..Default::default()
    });
    let err = packs::expand_includes(&mut p, Path::new("."), None);
    assert!(err.is_err(), "expected error when registry is missing");
}

/// A git registry (here a local `file://` repo) is cloned into the cache by
/// `update_registry`, then resolved offline by `[[include]] name = ...`.
#[test]
fn include_from_git_registry_resolves_offline_after_update() {
    if Command::new("git").arg("--version").status().is_err() {
        eprintln!("git not available; skipping git registry test");
        return;
    }

    let work = tempfile::tempdir().unwrap();
    let src = work.path().join("srcrepo");
    std::fs::create_dir_all(src.join("demo/rules")).unwrap();
    std::fs::write(
        src.join("demo/policy.fragment.toml"),
        "[[rhai.rule]]\nuse = \"demo.smell\"\n",
    )
    .unwrap();
    std::fs::write(src.join("demo/rules/demo.smell.rhai"), DEMO_RULE).unwrap();
    std::fs::write(
        src.join("demo/pack.toml"),
        "name = \"demo\"\ndescription = \"demo pack\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(&src)
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {:?} failed", args);
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.email=test@test",
        "-c",
        "user.name=test",
        "add",
        "-A",
    ]);
    git(&[
        "-c",
        "user.email=test@test",
        "-c",
        "user.name=test",
        "commit",
        "-q",
        "-m",
        "add pack",
    ]);

    let url = format!("file://{}", src.canonicalize().unwrap().display());
    let cache = work.path().join("cache");
    let reg = Registry::git(url, cache.clone());

    packs::update_registry(&reg).unwrap();
    assert!(cache.join("demo").is_dir(), "pack not cloned into cache");

    let proj = work.path().join("proj");
    std::fs::create_dir_all(proj.join(".codegraph")).unwrap();
    std::fs::write(
        proj.join(".codegraph/policy.toml"),
        "version = 1\n\n[[include]]\nname = \"demo\"\n",
    )
    .unwrap();

    let (mut policy, found) = policy::load_policy(&proj);
    assert!(found.is_some());
    packs::expand_includes(&mut policy, &proj, Some(&reg)).unwrap();

    assert!(
        policy
            .rhai
            .rules
            .iter()
            .any(|r| r.use_script == "demo.smell"),
        "pack fragment not merged from git registry"
    );
    let lib = RhaiRuleLib::load(&proj, &policy.rhai.rule_dirs).expect("rule lib compiles");
    assert!(
        lib.instances(&policy)
            .iter()
            .any(|i| i.rule_id == "demo.smell"),
        "pack rule not instantiated from git registry"
    );

    let infos = packs::list_registry_packs(&reg).unwrap();
    assert!(
        infos
            .iter()
            .any(|p| p.name == "demo" && p.version.as_deref() == Some("0.1.0")),
        "pack metadata not listed: {infos:?}"
    );
}

#[tokio::test]
async fn rustshop_coverage_estimate_and_threshold_violation() {
    let (root, idx) = index_for("rustshop").await;
    let p = fixture_policy(&root);
    let cfg = p
        .testing
        .coverage
        .as_ref()
        .expect("fixture enables coverage");

    // Two logic functions in the service layer: compute_big (tested) and
    // unreached_logic (untested) -> 50%.
    let stats = measure(&idx, &CheckScope::All, cfg, &root).await;
    assert_eq!(stats.total, 2, "logic functions: {:?}", stats);
    assert_eq!(stats.covered, 1);
    assert_eq!(stats.percent, 50);
    assert!(!stats.met);
    assert_eq!(stats.uncovered.len(), 1);
    assert_eq!(stats.uncovered[0].symbol, "unreached_logic");

    // `check` turns the below-threshold estimate into one violation.
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    let cov: Vec<_> = report
        .violations
        .iter()
        .filter(|v| v.rule == "testing.coverage")
        .collect();
    assert_eq!(cov.len(), 1, "got {:?}", report.violations);
    assert_eq!(cov[0].severity, policy::Severity::Required);
    assert!(cov[0].message.contains("50% is below threshold 80%"));
    assert!(cov[0].fix_hint.contains("unreached_logic"));
}

#[tokio::test]
async fn rustshop_coverage_met_when_threshold_is_low() {
    let (root, idx) = index_for("rustshop").await;
    let p = fixture_policy(&root);
    let mut low = p.clone();
    low.testing.coverage.as_mut().unwrap().line = Some(50);

    let report = evaluate(&idx, &CheckScope::All, &low, &root).await.unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule == "testing.coverage"),
        "50% meets a threshold of 50"
    );
    // Stats still ride along on the report for tooling.
    let stats = report.coverage.expect("coverage stats present");
    assert_eq!(stats.percent, 50);
    assert!(stats.met);
}

#[tokio::test]
async fn cleanshop_coverage_is_full() {
    let (root, idx) = index_for("cleanshop").await;
    let p = fixture_policy(&root);
    let cfg = p
        .testing
        .coverage
        .as_ref()
        .expect("fixture enables coverage");

    let stats = measure(&idx, &CheckScope::All, cfg, &root).await;
    assert_eq!(stats.percent, 100, "uncovered: {:?}", stats.uncovered);
    assert!(stats.met);

    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    assert!(!report
        .violations
        .iter()
        .any(|v| v.rule == "testing.coverage"));
}

/// Directory rules (`check_dir`): entrypoint layout, package test files, and
/// test-file contents. The `goshop` fixture mirrors a Go workspace with
/// `cmd/<name>/` programs over `pkgs/<pkg>/` shared code.
#[tokio::test]
async fn goshop_flags_entrypoints_packages_and_test_contents() {
    let (root, idx) = index_for("goshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();

    let hits: Vec<(String, String)> = report
        .violations
        .iter()
        .map(|v| (v.rule.clone(), v.file.replace('\\', "/")))
        .collect();

    let has = |rule: &str, file_suffix: &str| {
        hits.iter()
            .any(|(r, f)| r == rule && f.ends_with(file_suffix))
    };

    // cmd/server has one main → clean; cmd/broken has none; cmd/two has two.
    assert!(
        has("architecture.entrypoint.main", "cmd/broken/util.go"),
        "missing main not flagged: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|(r, f)| r == "architecture.entrypoint.main" && f.starts_with("cmd/two/")),
        "duplicate main not flagged: {hits:?}"
    );
    assert!(
        !hits
            .iter()
            .any(|(r, f)| r == "architecture.entrypoint.main" && f.contains("cmd/server")),
        "cmd/server has exactly one main: {hits:?}"
    );

    // Shared packages must not define main.
    assert!(
        has("architecture.entrypoint.no_main", "pkgs/withmain/main.go"),
        "main in package not flagged: {hits:?}"
    );

    // pkgs/notests has no test file; pkgs/ok does.
    assert!(
        has("testing.package.has_test", "pkgs/notests/lib.go"),
        "package without tests not flagged: {hits:?}"
    );
    assert!(
        !hits
            .iter()
            .any(|(r, f)| r == "testing.package.has_test" && f.contains("pkgs/ok")),
        "pkgs/ok has a test file: {hits:?}"
    );

    // Exported helper + method in a test file flag; unexported helpers do not.
    let test_file_flagged = report
        .violations
        .iter()
        .any(|v| v.rule == "testing.file.only_tests" && v.file.ends_with("pkgs/index/idx_test.go"));
    assert!(
        test_file_flagged,
        "test-file contents not flagged: {hits:?}"
    );
    let flagged_symbols: Vec<&str> = report
        .violations
        .iter()
        .filter(|v| v.rule == "testing.file.only_tests")
        .map(|v| v.symbol.as_str())
        .collect();
    assert!(
        flagged_symbols.contains(&"ExportedHelper") && flagged_symbols.contains(&"Reset"),
        "expected exported helper + method, got {flagged_symbols:?}"
    );
    assert!(
        !flagged_symbols.contains(&"helper") && !flagged_symbols.contains(&"TestHelper"),
        "unexported helper and test funcs are allowed: {flagged_symbols:?}"
    );

    // Methods on types declared in a test file are implementation detail of a
    // test helper, not production surface — regardless of the type's name.
    assert!(
        !flagged_symbols.contains(&"Close")
            && !flagged_symbols.contains(&"Begin")
            && !flagged_symbols.contains(&"Prepare"),
        "methods on test-declared types must not be flagged: {flagged_symbols:?}"
    );
    // `cursor` is declared in idx.go, so `Reset` adds a method to a production
    // type from a test file: still a violation.
    assert!(
        flagged_symbols.contains(&"Reset"),
        "method on a production type still reported: {flagged_symbols:?}"
    );
}

/// `--diff` scoping still sees a directory's whole file list, so an unchanged
/// test file keeps a package from being reported as untested.
#[tokio::test]
async fn goshop_diff_scope_keeps_unchanged_test_files_in_view() {
    let (root, idx) = index_for("goshop").await;
    let p = fixture_policy(&root);
    let diff = parse_unified_diff(
        "--- a/pkgs/ok/ok.go\n+++ b/pkgs/ok/ok.go\n@@ -1,3 +1,4 @@\n package ok\n \n func Helper() int {\n+\t// touched\n",
    )
    .unwrap();

    let report = evaluate(&idx, &CheckScope::Diff(diff), &p, &root)
        .await
        .unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule == "testing.package.has_test" && v.file.ends_with("pkgs/ok/ok.go")),
        "unchanged ok_test.go still counts: {:?}",
        report.violations
    );
}

#[tokio::test]
async fn specshop_requires_a_contract_per_function() {
    let (root, idx) = index_for("specshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();

    let uncovered = rules_for(&report, "uncoveredFunc");
    assert!(
        uncovered.contains("proof.missing_spec"),
        "expected missing_spec, got {uncovered:?}"
    );

    assert!(
        !rules_for(&report, "coveredFunc").contains("proof.missing_spec"),
        "a function with a contract must not be flagged"
    );

    // Test files need no contract.
    let test_fn = rules_for(&report, "TestUncovered");
    assert!(
        !test_fn.contains("proof.missing_spec"),
        "test functions must not be flagged, got {test_fn:?}"
    );
}

#[tokio::test]
async fn vacuousshop_flags_vacuous_contracts() {
    let (root, idx) = index_for("vacuousshop").await;
    let p = fixture_policy(&root);
    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();

    // trueFunc: all `true` clauses → flagged.
    assert!(
        rules_for(&report, "trueFunc").contains("proof.vacuous_spec"),
        "expected vacuous_spec for trueFunc, got {report:?}"
    );
    // emptyFunc: no clauses → flagged.
    assert!(
        rules_for(&report, "emptyFunc").contains("proof.vacuous_spec"),
        "expected vacuous_spec for emptyFunc, got {report:?}"
    );
    // loopFunc: has a loop but no invariant → flagged.
    assert!(
        rules_for(&report, "loopFunc").contains("proof.vacuous_spec"),
        "expected vacuous_spec for loopFunc, got {report:?}"
    );

    // realFunc: meaningful requires/ensures → clean.
    assert!(
        !rules_for(&report, "realFunc").contains("proof.vacuous_spec"),
        "realFunc should not be vacuous, got {report:?}"
    );

    // noParamFunc: skip_no_params skips 0-param functions → clean.
    assert!(
        !rules_for(&report, "noParamFunc").contains("proof.vacuous_spec"),
        "noParamFunc should be skipped, got {report:?}"
    );

    // `missing_spec` stays silent for realFunc (has a contract).
    assert!(
        !rules_for(&report, "realFunc").contains("proof.missing_spec"),
        "realFunc has a contract, got {report:?}"
    );
}

#[tokio::test]
async fn missing_spec_rule_is_silent_without_theory_files() {
    // goshop configures no `[proof] theory_files`, so the engine publishes no
    // `has_spec` field and the rule stays quiet instead of flagging everything.
    let (root, idx) = index_for("goshop").await;
    let mut p = fixture_policy(&root);
    p.rhai.rules.push(codegraph_lint::policy::RuleEntry {
        use_script: "proof.missing_spec".to_string(),
        paths: vec!["**/*.go".to_string()],
        ..Default::default()
    });

    let report = evaluate(&idx, &CheckScope::All, &p, &root).await.unwrap();
    assert!(
        !report
            .violations
            .iter()
            .any(|v| v.rule == "proof.missing_spec"),
        "rule must not fire when no theory files are configured"
    );
}

#[tokio::test]
async fn modules_no_public_flags_rust_pub_mod() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join(".codegraph")).unwrap();
    std::fs::write(
        root.join(".codegraph/policy.toml"),
        "version = 1\n\n[[rhai.rule]]\nuse = \"modules.no_public\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub mod api;\nmod internal;\npub fn exposed() {}\npub struct PublicType;\nstruct PrivateType;\n",
    )
    .unwrap();

    let root_utf8 = camino::Utf8PathBuf::from_path_buf(root.to_path_buf()).unwrap();
    let idx = build_index(&root_utf8).await.unwrap();
    let (p, found) = policy::load_policy(root);
    assert!(found.is_some());
    let report = evaluate(&idx, &CheckScope::All, &p, root).await.unwrap();

    let flagged: HashSet<_> = report
        .violations
        .iter()
        .filter(|v| v.rule == "modules.no_public")
        .map(|v| v.symbol.as_str())
        .collect();
    assert!(
        flagged.contains("api"),
        "pub mod must be flagged: {flagged:?}"
    );
    assert!(
        !flagged.contains("exposed"),
        "pub fn must pass: {flagged:?}"
    );
    assert!(
        !flagged.contains("PublicType"),
        "pub struct must pass: {flagged:?}"
    );
    assert!(
        !flagged.contains("internal"),
        "private mod must pass: {flagged:?}"
    );
    assert!(
        !flagged.contains("PrivateType"),
        "private struct must pass: {flagged:?}"
    );
}
