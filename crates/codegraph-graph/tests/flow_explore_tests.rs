//! Forward-exploration tests for the interprocedural flow engine.

use codegraph_core::{
    CallRecord, EffectType, MARKER_BRANCH_END, MARKER_CALL_ENTER, MARKER_CALL_EXIT,
    MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK, MARKER_RETURN, SYMBOL_BASE,
    ScopeLevel, Symbol, SymbolId, SymbolKind,
};
use codegraph_graph::{
    FlowBudget as ExplorationBudget, FlowPartialReason as PartialReason,
    FlowSlice as ExecutionSlice, FlowSliceStatus as SliceStatus, FlowStepKind as SliceStepKind,
};
use codegraph_graph::{GraphIndex, ParseResult};
use std::collections::HashMap;

const A: u64 = SYMBOL_BASE;
const B: u64 = A + 1;
const C: u64 = A + 2;
const D: u64 = A + 3;

fn sym(name: &str, id: u64) -> Symbol {
    Symbol {
        id,
        name: name.to_string(),
        kind: SymbolKind::Function,
        scope: ScopeLevel::Global,
        scope_id: 0,
        type_ref: 0,
        type_name: None,
        file: "t.java".to_string(),
        line: 1,
        end_line: 10,
        impl_trait: None,
        sig_key: None,
        module_path: None,
        signature: None,
        doc: None,
        annotations: Vec::new(),
        language: "java".to_string(),
    }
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
    let result = ParseResult {
        path: "t.java".to_string(),
        language: "java".to_string(),
        bytes: 0,
        lines: 0,
        symbols,
        chains,
        calls,
        fn_ptr_assigns: Vec::new(),
        file_deps: None,
    };
    idx.ingest(&[result], None).await.unwrap();
    idx
}

fn kinds(slice: &ExecutionSlice) -> Vec<SliceStepKind> {
    slice.steps.iter().map(|s| s.kind).collect()
}

fn symbols_of(slice: &ExecutionSlice) -> Vec<&str> {
    slice.steps.iter().map(|s| s.symbol_name.as_str()).collect()
}

#[tokio::test]
async fn explores_nested_calls_forward() {
    // a -> b -> c -> d, explored from a.
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, B, MARKER_RETURN],
        ),
        (
            C,
            vec![C, MARKER_CALL_ENTER, D, MARKER_CALL_EXIT, C, MARKER_RETURN],
        ),
        (D, vec![D, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 2, 20),
        call(B, "c", 2, 21),
        call(C, "d", 2, 22),
    ];
    let idx = build(
        vec![sym("a", A), sym("b", B), sym("c", C), sym("d", D)],
        chains,
        calls,
    )
    .await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);

    assert_eq!(slice.status, SliceStatus::Complete);
    let names = symbols_of(&slice);
    for expected in ["b", "c", "d"] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }
    // Depth grows with nesting.
    let d_depth = slice
        .steps
        .iter()
        .find(|s| s.symbol_name == "d")
        .map(|s| s.depth)
        .unwrap();
    assert_eq!(d_depth, 4, "d is four frames deep");
    // Return chain restores caller context.
    let returns: Vec<_> = slice
        .steps
        .iter()
        .filter(|s| s.kind == SliceStepKind::Return)
        .map(|s| s.symbol_name.as_str())
        .collect();
    assert!(returns.contains(&"d"), "returns: {returns:?}");
    assert!(returns.contains(&"a"), "returns: {returns:?}");
}

#[tokio::test]
async fn two_call_sites_keep_identity() {
    // a calls b twice at different positions and lines.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 2, 11), call(A, "b", 5, 12)];
    let idx = build(vec![sym("a", A), sym("b", B)], chains, calls).await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);
    let b_calls: Vec<_> = slice
        .steps
        .iter()
        .filter(|s| s.kind == SliceStepKind::Call && s.symbol == B)
        .collect();
    // Both sites appear in the ordered call chain (the slice records every call).
    assert_eq!(slice.calls.len(), 2, "calls: {:?}", slice.calls);
    let lines: Vec<u32> = slice.calls.iter().map(|c| c.line).collect();
    assert_eq!(lines, vec![11, 12], "call lines: {lines:?}");
    assert!(b_calls.len() >= 2, "b calls: {b_calls:?}");
}

#[tokio::test]
async fn value_dependencies_are_recorded() {
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let mut c = call(A, "b", 2, 7);
    c.arg_exprs = vec!["payload".to_string()];
    let idx = build(vec![sym("a", A), sym("b", B)], chains, vec![c]).await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);
    let evidence = slice
        .evidence
        .iter()
        .find(|e| e.kind == SliceStepKind::Call)
        .expect("call evidence");
    // `payload` is not a declared local in this synthetic index, so the engine
    // must not fabricate a binding: dependencies stay empty rather than guessed.
    assert!(evidence.data_dependencies.is_empty());
    assert_eq!(evidence.target, B);
}

#[tokio::test]
async fn recursion_terminates_and_stays_complete() {
    // a -> a
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, A, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let idx = build(vec![sym("a", A)], chains, vec![call(A, "a", 2, 3)]).await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);
    assert!(matches!(
        slice.status,
        SliceStatus::Complete | SliceStatus::Partial { .. }
    ));
    // The recursive call is recorded as a leaf, not re-descended.
    let a_calls = slice
        .steps
        .iter()
        .filter(|s| s.kind == SliceStepKind::Call && s.symbol == A)
        .count();
    assert_eq!(a_calls, 1, "recursive call must not re-descend");
}

#[tokio::test]
async fn branches_fork_and_both_arms_run() {
    // a: if (c) { b(); } else { d(); } return
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_IF_TRUE,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_IF_FALSE,
                MARKER_CALL_ENTER,
                D,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
        (D, vec![D, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 3, 5),
        call(A, "d", 7, 7),
        label(A, 1, "guard", 4),
    ];
    let idx = build(vec![sym("a", A), sym("b", B), sym("d", D)], chains, calls).await;

    let paths = idx.explore_flow(A, None, None).await.unwrap();
    assert!(paths.len() >= 2, "both arms must be explored: {paths:?}");
    let all_names: Vec<&str> = paths.iter().flat_map(symbols_of).collect();
    assert!(all_names.contains(&"b"), "true arm: {all_names:?}");
    assert!(all_names.contains(&"d"), "false arm: {all_names:?}");
    assert!(kinds(&paths[0]).contains(&SliceStepKind::Enter));
}

#[tokio::test]
async fn budget_exhaustion_marks_partial() {
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let idx = build(
        vec![sym("a", A), sym("b", B)],
        chains,
        vec![call(A, "b", 2, 2)],
    )
    .await;

    let tight = ExplorationBudget {
        max_states: 1,
        max_steps: 1,
        max_depth: 4,
        max_loop_iter: 1,
    };
    let slice = idx
        .explore_flow(A, Some(tight), Some(1))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        slice.status,
        SliceStatus::Partial {
            reason: PartialReason::Budget
        }
    );
    assert!(slice.stats.states_explored >= 1);
}

#[tokio::test]
async fn depth_limit_marks_partial() {
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 2, 2), call(B, "c", 2, 3)];
    let idx = build(vec![sym("a", A), sym("b", B), sym("c", C)], chains, calls).await;

    let shallow = ExplorationBudget {
        max_states: 1000,
        max_steps: 1000,
        max_depth: 1,
        max_loop_iter: 1,
    };
    let slice = idx
        .explore_flow(A, Some(shallow), Some(1))
        .await
        .unwrap()
        .remove(0);
    assert!(
        matches!(slice.status, SliceStatus::Partial { .. }),
        "status: {:?}",
        slice.status
    );
}

#[tokio::test]
async fn loop_iterations_are_capped() {
    let chains = HashMap::from([(
        A,
        vec![
            A,
            MARKER_LOOP,
            MARKER_CALL_ENTER,
            B,
            MARKER_CALL_EXIT,
            MARKER_LOOP_BACK,
            MARKER_RETURN,
        ],
    )]);
    let calls = vec![call(A, "b", 3, 4), label(A, 1, "i < n", 3)];
    let idx = build(vec![sym("a", A), sym("b", B)], chains, calls).await;

    let budget = ExplorationBudget {
        max_states: 500,
        max_steps: 500,
        max_depth: 8,
        max_loop_iter: 2,
    };
    let slice = idx
        .explore_flow(A, Some(budget), Some(1))
        .await
        .unwrap()
        .remove(0);
    let b_calls = slice
        .steps
        .iter()
        .filter(|s| s.symbol == B && s.kind == SliceStepKind::Call)
        .count();
    assert!(b_calls <= 3, "loop body must be capped: {b_calls}");
}

/// A hierarchy fan-out call site leaves the chain slot at `0` and stores the
/// implementers in the call record's `candidates`. The explorer must fork over
/// them instead of treating the call as a leaf named by a placeholder.
#[tokio::test]
async fn hierarchy_fan_out_forks_over_candidates() {
    let impl_a = B;
    let impl_b = C;
    // entry: CALL_ENTER, 0 (fan-out placeholder), CALL_EXIT, RETURN
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (impl_a, vec![impl_a, MARKER_RETURN]),
        (impl_b, vec![impl_b, MARKER_RETURN]),
    ]);
    let mut call = call(A, "render", 2, 9);
    call.candidates = vec![impl_a, impl_b];
    call.resolved_via = codegraph_core::ResolutionKind::HierarchyFanOut;

    let idx = build(
        vec![
            sym("entry", A),
            sym("render_a", impl_a),
            sym("render_b", impl_b),
        ],
        chains,
        vec![call],
    )
    .await;

    let paths = idx.explore_flow(A, None, None).await.unwrap();
    let names: Vec<&str> = paths.iter().flat_map(symbols_of).collect();
    assert!(
        names.contains(&"render_a"),
        "first implementer must be explored: {names:?}"
    );
    assert!(
        names.contains(&"render_b"),
        "second implementer must be explored: {names:?}"
    );

    // Each arm descends into its own callee, so the call is not a leaf.
    for path in &paths {
        let calls: Vec<SymbolId> = path
            .steps
            .iter()
            .filter(|s| s.kind == SliceStepKind::Call)
            .map(|s| s.symbol)
            .collect();
        assert!(
            calls.contains(&impl_a) || calls.contains(&impl_b),
            "a fan-out arm must name an implementer: {calls:?}"
        );
    }
}

/// `HierarchyFanOut` / `UnresolvedDynamic` with no candidates means the
/// implementers are unknown. The slice must say so instead of claiming Complete.
#[tokio::test]
async fn unresolved_dynamic_dispatch_is_partial() {
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let mut call = call(A, "render", 2, 9);
    call.resolved_via = codegraph_core::ResolutionKind::UnresolvedDynamic;

    let idx = build(vec![sym("entry", A)], chains, vec![call]).await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);
    assert_eq!(
        slice.status,
        SliceStatus::Partial {
            reason: PartialReason::UnresolvedDispatch
        },
        "unresolved dynamic dispatch must not be reported complete"
    );
}

/// A plain unresolved library call (no dispatch metadata) stays a leaf and does
/// not downgrade the slice, otherwise nearly every real slice would be partial.
#[tokio::test]
async fn plain_unresolved_library_call_stays_complete() {
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let idx = build(
        vec![sym("entry", A)],
        chains,
        vec![call(A, "println", 2, 9)],
    )
    .await;

    let slice = idx.explore_flow(A, None, Some(1)).await.unwrap().remove(0);
    assert_eq!(slice.status, SliceStatus::Complete);
}

/// Truncating the path list must be visible: the kept slices are not the whole
/// exploration, so they carry `PathCap` rather than claiming completeness.
#[tokio::test]
async fn path_cap_is_reported_when_truncating() {
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_IF_TRUE,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_IF_FALSE,
                MARKER_CALL_ENTER,
                D,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
        (D, vec![D, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 3, 5),
        call(A, "d", 7, 7),
        label(A, 1, "guard", 4),
    ];
    let idx = build(vec![sym("a", A), sym("b", B), sym("d", D)], chains, calls).await;

    let capped = idx.explore_flow(A, None, Some(1)).await.unwrap();
    assert_eq!(capped.len(), 1);
    let kept = &capped[0];
    assert!(
        !kept.completeness.complete,
        "dropped paths must not look complete"
    );
    assert_eq!(kept.completeness.limits.max_paths, 1);
    assert!(
        kept.completeness.reasons.contains(&PartialReason::PathCap),
        "reasons: {:?}",
        kept.completeness.reasons
    );

    let all = idx.explore_flow(A, None, None).await.unwrap();
    assert!(all.len() >= 2, "both arms: {}", all.len());
    for slice in &all {
        assert!(slice.completeness.complete, "no cap means complete");
        assert!(!slice.completeness.reasons.contains(&PartialReason::PathCap));
    }
}

/// Exhausted budget marks the slice partial and echoes the configured limits.
#[tokio::test]
async fn budget_partial_echoes_limits() {
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let idx = build(
        vec![sym("a", A), sym("b", B)],
        chains,
        vec![call(A, "b", 2, 2)],
    )
    .await;

    let tight = ExplorationBudget {
        max_states: 1,
        max_steps: 1,
        max_depth: 4,
        max_loop_iter: 1,
    };
    let slice = idx
        .explore_flow(A, Some(tight), Some(1))
        .await
        .unwrap()
        .remove(0);

    assert_eq!(
        slice.status,
        SliceStatus::Partial {
            reason: PartialReason::Budget
        }
    );
    assert!(!slice.completeness.complete);
    assert_eq!(slice.completeness.limits.max_states, 1);
    assert_eq!(slice.completeness.limits.max_steps, 1);
    assert!(slice.completeness.reasons.contains(&PartialReason::Budget));
}
