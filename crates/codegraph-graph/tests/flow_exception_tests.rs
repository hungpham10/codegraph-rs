//! Exception-flow tests: catch/finally ordering, normal completion, completion
//! semantics, and dedup versus value provenance.
//!
//! Assertions are ordered step sequences, not counts, so a wrong ordering fails.

use codegraph_core::{
    CallRecord, EffectType, MARKER_BRANCH_END, MARKER_CALL_ENTER, MARKER_CALL_EXIT,
    MARKER_CATCH_START, MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_RETURN, MARKER_THROW,
    MARKER_TRY_END, MARKER_TRY_START, SYMBOL_BASE, ScopeLevel, Symbol, SymbolKind,
};
use codegraph_graph::{
    FlowBudget as ExplorationBudget, FlowSlice as ExecutionSlice, FlowSliceStatus as SliceStatus,
    FlowStepKind as SliceStepKind, GraphIndex, ParseResult,
};
use std::collections::HashMap;

const MAIN: u64 = SYMBOL_BASE;
const CHILD: u64 = SYMBOL_BASE + 1;

fn sym(name: &str, id: u64, kind: SymbolKind) -> Symbol {
    Symbol {
        id,
        name: name.to_string(),
        kind,
        scope: ScopeLevel::Global,
        scope_id: 0,
        type_ref: 0,
        type_name: None,
        file: "t.java".to_string(),
        line: 1,
        end_line: 40,
        impl_trait: None,
        sig_key: None,
        module_path: None,
        signature: None,
        doc: None,
        annotations: Vec::new(),
        language: "java".to_string(),
    }
}

fn fn_sym(name: &str, id: u64) -> Symbol {
    sym(name, id, SymbolKind::Function)
}

fn call(caller: u64, name: &str, position: usize, line: u32) -> CallRecord {
    CallRecord {
        caller_id: caller,
        call_name: name.to_string(),
        position,
        arg_exprs: Vec::new(),
        line,
        condition: None,
        is_loop_body: false,
        effect: EffectType::None,
        effect_desc: None,
        target_class: None,
        target_method: None,
        into_var: None,
        is_new_var: false,
        ..Default::default()
    }
}

fn label(caller: u64, position: usize, text: &str, line: u32) -> CallRecord {
    let mut r = call(caller, "", position, line);
    r.condition = Some(text.to_string());
    r
}

async fn build(
    symbols: Vec<Symbol>,
    chains: HashMap<u64, Vec<u64>>,
    calls: Vec<CallRecord>,
) -> GraphIndex {
    let mut idx = GraphIndex::in_memory();
    idx.ingest(
        &[ParseResult {
            path: "t.java".to_string(),
            language: "java".to_string(),
            bytes: 0,
            lines: 0,
            symbols,
            chains,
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

/// Ordered (kind, symbol name) pairs, the form every assertion uses.
fn sequence(slice: &ExecutionSlice) -> Vec<(SliceStepKind, String)> {
    slice
        .steps
        .iter()
        .map(|s| (s.kind, s.symbol_name.clone()))
        .collect()
}

fn position_of(seq: &[(SliceStepKind, String)], kind: SliceStepKind, name: &str) -> Option<usize> {
    seq.iter().position(|(k, n)| *k == kind && n == name)
}

#[tokio::test]
async fn catch_runs_before_finally_of_same_try() {
    // try { risky(); } catch (IOException e) { recover(); } finally { cleanup(); }
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_FINALLY_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(MAIN, 2, "throw IOException", 3),
        label(MAIN, 4, "catch IOException", 4),
        call(MAIN, "recover", 6, 5),
        call(MAIN, "cleanup", 11, 7),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("recover", CHILD),
            fn_sym("cleanup", CHILD + 1),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let with_catch = paths
        .iter()
        .find(|p| sequence(p).iter().any(|(k, _)| *k == SliceStepKind::Catch))
        .expect("a path enters the catch clause");
    let seq = sequence(with_catch);

    let catch_at = position_of(&seq, SliceStepKind::Catch, "main").expect("catch step");
    let recover_at = position_of(&seq, SliceStepKind::Call, "recover").expect("recover call");
    let finally_at = position_of(&seq, SliceStepKind::FinallyEnter, "main").expect("finally enter");
    let cleanup_at = position_of(&seq, SliceStepKind::Call, "cleanup").expect("cleanup call");

    assert!(
        catch_at < recover_at,
        "catch body runs before anything else: {seq:?}"
    );
    assert!(
        recover_at < finally_at,
        "catch body finishes before finally of the same try: {seq:?}"
    );
    assert!(
        finally_at < cleanup_at,
        "finally body runs after entering the region: {seq:?}"
    );
}

#[tokio::test]
async fn inner_finally_runs_before_outer_catch() {
    // outer try { inner try { throw } finally { cleanup() } } catch (E) { handle() }
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_FINALLY_END,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(MAIN, 3, "throw IOException", 4),
        call(MAIN, "cleanup", 7, 6),
        label(MAIN, 11, "catch IOException", 8),
        call(MAIN, "handle", 13, 9),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("cleanup", CHILD),
            fn_sym("handle", CHILD + 1),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let with_catch = paths
        .iter()
        .find(|p| sequence(p).iter().any(|(k, _)| *k == SliceStepKind::Catch))
        .expect("outer catch reached");
    let seq = sequence(with_catch);

    let cleanup_at = position_of(&seq, SliceStepKind::Call, "cleanup").expect("inner cleanup");
    let catch_at = position_of(&seq, SliceStepKind::Catch, "main").expect("outer catch");
    let handle_at = position_of(&seq, SliceStepKind::Call, "handle").expect("outer handler");
    assert!(
        cleanup_at < catch_at,
        "inner finally precedes outer catch: {seq:?}"
    );
    assert!(catch_at < handle_at, "outer handler runs: {seq:?}");
}

#[tokio::test]
async fn normal_completion_still_runs_finally() {
    // try { work(); } finally { cleanup(); } next();
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_FINALLY_END,
                MARKER_CALL_ENTER,
                CHILD + 2,
                MARKER_CALL_EXIT,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
        (CHILD + 2, vec![CHILD + 2, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(MAIN, "work", 3, 3),
        call(MAIN, "cleanup", 8, 5),
        call(MAIN, "next", 12, 6),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("work", CHILD),
            fn_sym("cleanup", CHILD + 1),
            fn_sym("next", CHILD + 2),
        ],
        chains,
        calls,
    )
    .await;

    let slice = idx
        .explore_flow(MAIN, None, Some(1))
        .await
        .unwrap()
        .remove(0);
    let seq = sequence(&slice);

    let work_at = position_of(&seq, SliceStepKind::Call, "work").expect("work");
    let finally_at = position_of(&seq, SliceStepKind::FinallyEnter, "main").expect("finally");
    let cleanup_at = position_of(&seq, SliceStepKind::Call, "cleanup").expect("cleanup");
    let next_at = position_of(&seq, SliceStepKind::Call, "next").expect("next");

    assert!(work_at < finally_at, "finally after the try body: {seq:?}");
    assert!(finally_at < cleanup_at, "cleanup inside finally: {seq:?}");
    assert!(
        cleanup_at < next_at,
        "finally completes before the following statement: {seq:?}"
    );
}

#[tokio::test]
async fn return_inside_try_runs_finally_first() {
    // try { return; } finally { cleanup(); }
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_RETURN,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
    ]);
    let calls = vec![call(MAIN, "cleanup", 6, 4)];
    let idx = build(
        vec![fn_sym("main", MAIN), fn_sym("cleanup", CHILD)],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let with_finally = paths
        .iter()
        .find(|p| sequence(p).iter().any(|(k, _)| *k == SliceStepKind::Call))
        .expect("finally body must run on return");
    let seq = sequence(with_finally);
    let finally_at =
        position_of(&seq, SliceStepKind::FinallyEnter, "main").expect("finally entered");
    let cleanup_at = position_of(&seq, SliceStepKind::Call, "cleanup").expect("cleanup ran");
    let exit_at = position_of(&seq, SliceStepKind::FinallyExit, "main").expect("finally exited");
    assert!(
        finally_at < cleanup_at && cleanup_at < exit_at,
        "finally runs between enter and exit: {seq:?}"
    );
    // The function still returns after the finally completes.
    assert_eq!(
        seq.last().map(|(k, n)| (*k, n.as_str())),
        Some((SliceStepKind::Return, "main")),
        "return completes after finally: {seq:?}"
    );
}

#[tokio::test]
async fn exception_in_nested_callee_unwinds_and_is_caught() {
    // main: try { child() } catch (E) { handle() }; child: throw E
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_THROW, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(MAIN, "explode", 3, 3),
        label(MAIN, 6, "catch IOException", 5),
        label(CHILD, 1, "throw IOException", 20),
        call(MAIN, "handle", 8, 6),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("explode", CHILD),
            fn_sym("handle", CHILD + 1),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let caught = paths
        .iter()
        .find(|p| {
            sequence(p)
                .iter()
                .any(|(k, n)| *k == SliceStepKind::Catch && n == "main")
        })
        .unwrap_or_else(|| panic!("exception must be caught in main: {paths:?}"));
    let seq = sequence(caught);
    let throw_at = seq
        .iter()
        .position(|(k, _)| *k == SliceStepKind::Throw)
        .expect("throw recorded");
    let unwind_at = seq
        .iter()
        .position(|(k, n)| *k == SliceStepKind::Unwind && n == "explode")
        .expect("callee unwound");
    let catch_at = position_of(&seq, SliceStepKind::Catch, "main").expect("catch in main");
    assert!(throw_at < unwind_at, "throw then unwind: {seq:?}");
    assert!(unwind_at < catch_at, "unwind then catch: {seq:?}");

    let record = &caught.exceptions[0];
    assert_eq!(record.origin.symbol, CHILD, "origin is the callee");
    assert!(!record.propagation.is_empty(), "propagation recorded");
}

#[tokio::test]
async fn uncaught_exception_terminates_path() {
    let chains = HashMap::from([(MAIN, vec![MAIN, MARKER_THROW, MARKER_RETURN])]);
    let calls = vec![label(MAIN, 1, "throw IllegalState", 2)];
    let idx = build(vec![fn_sym("main", MAIN)], chains, calls).await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let uncaught = paths
        .iter()
        .find(|p| {
            sequence(p)
                .iter()
                .any(|(k, _)| *k == SliceStepKind::Uncaught)
        })
        .expect("uncaught termination recorded");
    assert_eq!(uncaught.exceptions.len(), 1);
    assert_eq!(
        uncaught.exceptions[0].ty,
        codegraph_graph::FlowExceptionType::Named("IllegalState".to_string())
    );
}

#[tokio::test]
async fn multiple_catch_clauses_pick_the_matching_one() {
    // catch (IOException) {...} catch (IllegalState) {...}; throw IllegalState
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(MAIN, 2, "throw IllegalState", 3),
        label(MAIN, 4, "catch IOException", 4),
        call(MAIN, "io_handler", 6, 5),
        label(MAIN, 9, "catch IllegalState", 6),
        call(MAIN, "state_handler", 11, 7),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("io_handler", CHILD),
            fn_sym("state_handler", CHILD + 1),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let caught = paths
        .iter()
        .find(|p| sequence(p).iter().any(|(k, _)| *k == SliceStepKind::Catch))
        .expect("a clause catches");
    let names: Vec<&str> = caught
        .steps
        .iter()
        .map(|s| s.symbol_name.as_str())
        .collect();
    assert!(
        names.contains(&"state_handler"),
        "second clause must handle IllegalState: {names:?}"
    );
    assert!(
        !names.contains(&"io_handler"),
        "first clause must not handle IllegalState: {names:?}"
    );
}

#[tokio::test]
async fn subtype_matches_superclass_clause() {
    // throw FileNotFound, catch (IOException) must match via hierarchy.
    let class = |name: &str, id: u64, super_name: Option<&str>| {
        let mut s = sym(name, id, SymbolKind::Class);
        s.impl_trait = super_name.map(str::to_string);
        s
    };
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(MAIN, 2, "throw FileNotFoundException", 3),
        label(MAIN, 4, "catch IOException", 4),
        call(MAIN, "handle", 6, 5),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("handle", CHILD),
            class("FileNotFoundException", CHILD + 2, Some("IOException")),
            class("IOException", CHILD + 3, Some("Exception")),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    let caught = paths
        .iter()
        .find(|p| sequence(p).iter().any(|(k, _)| *k == SliceStepKind::Catch));
    assert!(
        caught.is_some(),
        "FileNotFoundException must match catch (IOException): {paths:?}"
    );
}

#[tokio::test]
async fn dedup_keeps_states_with_different_provenance() {
    // Two arms converge on the same call site; a value-blind dedup would drop one.
    let chains = HashMap::from([
        (
            MAIN,
            vec![
                MAIN,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                CHILD,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_FINALLY_START,
                MARKER_CALL_ENTER,
                CHILD + 1,
                MARKER_CALL_EXIT,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
        ),
        (CHILD, vec![CHILD, MARKER_RETURN]),
        (CHILD + 1, vec![CHILD + 1, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(MAIN, 2, "throw E", 3),
        label(MAIN, 4, "catch E", 4),
        call(MAIN, "recover", 6, 5),
        call(MAIN, "cleanup", 11, 7),
    ];
    let idx = build(
        vec![
            fn_sym("main", MAIN),
            fn_sym("recover", CHILD),
            fn_sym("cleanup", CHILD + 1),
        ],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    // The catch path survives in full: exception, catch, finally all present.
    let full = paths
        .iter()
        .find(|p| {
            let seq = sequence(p);
            position_of(&seq, SliceStepKind::Catch, "main").is_some()
                && position_of(&seq, SliceStepKind::Call, "cleanup").is_some()
        })
        .expect("catch + finally path kept");
    let seq = sequence(full);
    assert!(
        position_of(&seq, SliceStepKind::Throw, "main").is_some(),
        "throw retained: {seq:?}"
    );
    assert_eq!(full.status, SliceStatus::Complete);
}

#[tokio::test]
async fn exploration_is_bounded_on_exception_heavy_flow() {
    let chains = HashMap::from([(
        MAIN,
        vec![
            MAIN,
            MARKER_TRY_START,
            MARKER_THROW,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            MARKER_THROW,
            MARKER_BRANCH_END,
            MARKER_FINALLY_START,
            MARKER_THROW,
            MARKER_FINALLY_END,
            MARKER_RETURN,
        ],
    )]);
    let calls = vec![
        label(MAIN, 2, "throw A", 3),
        label(MAIN, 4, "catch A", 4),
        label(MAIN, 5, "throw B", 5),
        label(MAIN, 8, "throw C", 7),
    ];
    let idx = build(vec![fn_sym("main", MAIN)], chains, calls).await;

    let budget = ExplorationBudget {
        max_states: 64,
        max_steps: 256,
        max_depth: 8,
        max_loop_iter: 1,
    };
    let paths = idx.explore_flow(MAIN, Some(budget), None).await.unwrap();
    assert!(!paths.is_empty(), "always yields at least one slice");
    assert!(
        paths.len() <= 64,
        "path count bounded by state budget: {}",
        paths.len()
    );
}

#[tokio::test]
async fn indeterminate_handler_is_never_complete() {
    // Thrown type is a variable, so no clause can be proven to match.
    let chains = HashMap::from([(
        MAIN,
        vec![
            MAIN,
            MARKER_TRY_START,
            MARKER_THROW,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            MARKER_CALL_ENTER,
            CHILD,
            MARKER_CALL_EXIT,
            MARKER_BRANCH_END,
            MARKER_RETURN,
        ],
    )]);
    let calls = vec![
        label(MAIN, 2, "throw", 3),
        label(MAIN, 4, "catch SpecificException", 4),
        call(MAIN, "handle", 6, 5),
    ];
    let idx = build(
        vec![fn_sym("main", MAIN), fn_sym("handle", CHILD)],
        chains,
        calls,
    )
    .await;

    let paths = idx.explore_flow(MAIN, None, None).await.unwrap();
    for path in &paths {
        let unresolved = path
            .exceptions
            .iter()
            .any(|e| matches!(e.ty, codegraph_graph::FlowExceptionType::Unknown { .. }));
        if unresolved
            && sequence(path)
                .iter()
                .any(|(k, _)| *k == SliceStepKind::Catch)
        {
            assert_ne!(
                path.status,
                SliceStatus::Complete,
                "unknown thrown type must not be reported complete: {path:?}"
            );
        }
    }
}

/// End-to-end: real Java source → chain → explorer.
///
/// Guards the agreement between the extractor's marker layout
/// (`TRY_START/TRY_END/CATCH_START/FINALLY_START/FINALLY_END`) and the
/// region model built from it. Synthetic chains cannot catch that drift.
#[tokio::test]
async fn java_source_catch_and_finally_ordering() {
    use codegraph_extract::languages::flows;
    use codegraph_extract::registry;

    flows::install_current(None);
    let source = r#"
class Loader {
    void run(String name) {
        try {
            open(name);
        } catch (IOException e) {
            recover(name);
        } finally {
            close(name);
        }
    }
    void open(String n) {}
    void recover(String n) {}
    void close(String n) {}
}
"#;
    let parser = registry()
        .into_iter()
        .find(|p| p.name() == "java")
        .expect("java parser");
    let parsed = parser.parse_file("Loader.java", source).expect("parse");

    // `run` is the only method whose chain contains a finally region; a single
    // file ingest keeps its ids.
    let entry = parsed
        .symbols
        .iter()
        .find(|s| s.name == "run")
        .map(|s| s.id)
        .expect("run symbol");

    let mut idx = GraphIndex::in_memory();
    idx.ingest(&[parsed], None).await.unwrap();
    let slice = idx
        .explore_flow(entry, None, Some(1))
        .await
        .unwrap()
        .remove(0);

    let seq = sequence(&slice);
    // Chain-driven exploration must reach the finally body that the entry
    // function itself contains (callees are separate functions here).
    let finally_at = seq
        .iter()
        .position(|(k, _)| *k == SliceStepKind::FinallyEnter)
        .unwrap_or_else(|| panic!("finally region must be entered: {seq:?}"));
    let exit_at = seq
        .iter()
        .position(|(k, _)| *k == SliceStepKind::FinallyExit)
        .unwrap_or_else(|| panic!("finally region must be exited: {seq:?}"));
    assert!(finally_at < exit_at, "finally enter before exit: {seq:?}");

    // The chain records the region's finally span, which is what makes the
    // ordering above possible.
    let flow = idx.flow(entry).await.unwrap();
    let start = flow
        .chain
        .iter()
        .position(|&e| e == MARKER_FINALLY_START)
        .expect("FINALLY_START in chain");
    let end = flow
        .chain
        .iter()
        .position(|&e| e == MARKER_FINALLY_END)
        .expect("FINALLY_END in chain");
    assert!(start < end, "finally span is well formed");
    assert_eq!(slice.status, SliceStatus::Complete);
}
