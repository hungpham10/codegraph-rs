//! The shipped contract examples must parse and lower.
//!
//! Statuses live in the engine, but a breaking change to the surface shows up
//! here first: these fixtures are the syntax documented in
//! `docs/spec-language-design.md`, so they are worth keeping executable.

use codegraph_core::{BranchLabel, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK};
use codegraph_proof::{lower_contract, Expr, Param, Sort};

fn fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/contracts")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// `countUp`: two markers, one loop at position 1.
fn chain() -> Vec<u64> {
    vec![100, MARKER_LOOP, MARKER_IF_TRUE, MARKER_LOOP_BACK]
}

fn labels() -> Vec<BranchLabel> {
    vec![BranchLabel {
        position: 1,
        label: "i < n".to_string(),
    }]
}

fn params(names: &[&str]) -> Vec<Param> {
    names
        .iter()
        .map(|n| Param {
            name: (*n).to_string(),
            sort: Sort::Unknown,
        })
        .collect()
}

#[test]
fn good_fixture_lowers_to_a_spec() {
    let file = codegraph_proof::theory::parse_file(&fixture("good.theory")).expect("parses");
    assert_eq!(file.contracts.len(), 1);
    assert_eq!(
        file.obligations.len(),
        1,
        "BoundedCounter is an obligation macro"
    );

    let contract = &file.contracts[0];
    assert_eq!(contract.target.name(), "countUp");

    let spec = lower_contract(
        contract,
        &chain(),
        &labels(),
        &params(&["i", "n"]),
        &file.obligations,
    )
    .expect("lowers");

    // requires n >= 0
    assert_eq!(spec.pre.len(), 1);
    assert!(matches!(spec.pre[0], Expr::Ge(_, _)));

    // invariant loop(0) resolves to the LOOP marker at position 1.
    assert_eq!(spec.loops.len(), 1);
    assert_eq!(spec.loops[0].at, 1);
    // BoundedCounter(i, n) expands to `i <= n` plus `n - i`.
    match &spec.loops[0].invariant {
        Expr::Le(left, right) => {
            assert_eq!(**left, Expr::Var("i".into()));
            assert_eq!(**right, Expr::Var("n".into()));
        }
        other => panic!("unexpected invariant: {other:?}"),
    }
    assert!(matches!(spec.loops[0].decreases, Some(Expr::Sub(_, _))));

    // The loop guard comes from the index, not from the contract.
    assert_eq!(spec.loop_conditions.len(), 1);
    assert_eq!(spec.loop_conditions[0].at, 1);
    assert!(matches!(spec.loop_conditions[0].expr, Expr::Lt(_, _)));
}

#[test]
fn bad_fixture_lowers_to_a_refutable_invariant() {
    let file = codegraph_proof::theory::parse_file(&fixture("bad.theory")).expect("parses");
    let contract = &file.contracts[0];
    assert_eq!(contract.target.name(), "badContract");

    let spec =
        lower_contract(contract, &chain(), &labels(), &params(&["i", "n"]), &[]).expect("lowers");

    // `i > n` contradicts the guard `i < n` on entry.
    assert!(matches!(spec.loops[0].invariant, Expr::Gt(_, _)));
    assert!(spec.loops[0].decreases.is_none());
}

#[test]
fn fixtures_reject_unimplemented_primitives() {
    let file = codegraph_proof::theory::parse_file(&fixture("bad.theory")).expect("parses");
    let mut contract = file.contracts[0].clone();
    contract.ensures.push(Expr::Var("result".into()));

    let err = lower_contract(&contract, &chain(), &labels(), &params(&["i", "n"]), &[])
        .expect_err("result is not bound yet");
    assert!(
        err.message.contains("`result` is not bound"),
        "{}",
        err.message
    );
}
