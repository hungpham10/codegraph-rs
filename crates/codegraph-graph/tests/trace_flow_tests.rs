//! Unit tests cho full-flow interpreter (`run_flow_sim`): if/else không cắt
//! path, switch path-per-case, loop break/max_iter, call/return frame stack,
//! throw → catch (khớp exception type, xuyên nhiều tầng callee).

use codegraph_core::{
    CallRecord, EffectType, MARKER_BRANCH_END, MARKER_BREAK, MARKER_CALL_ENTER, MARKER_CALL_EXIT,
    MARKER_CATCH_START, MARKER_CONTINUE, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP,
    MARKER_LOOP_BACK, MARKER_RETURN, MARKER_SWITCH_CASE, MARKER_SWITCH_CLOSE, MARKER_SWITCH_END,
    MARKER_SWITCH_START, MARKER_THROW, MARKER_TRY_END, MARKER_TRY_START, PathEnding, SYMBOL_BASE,
    ScopeLevel, Symbol, SymbolKind,
};
use codegraph_graph::{GraphIndex, ParseResult};
use std::collections::HashMap;

const A: u64 = SYMBOL_BASE;
const B: u64 = A + 1;
const C: u64 = A + 2;
const H: u64 = A + 3;
const D: u64 = A + 4;

fn sym(name: &str, id: u64) -> Symbol {
    Symbol {
        id,
        name: name.to_string(),
        kind: SymbolKind::Function,
        scope: ScopeLevel::Global,
        scope_id: 0,
        type_ref: 0,
        type_name: None,
        file: "t.py".to_string(),
        line: 1,
        end_line: 1,
        impl_trait: None,
        sig_key: None,
        signature: None,
        doc: None,
        annotations: Vec::new(),
        language: "python".to_string(),
    }
}

fn result(
    path: &str,
    symbols: Vec<Symbol>,
    chains: HashMap<u64, Vec<u64>>,
    calls: Vec<CallRecord>,
) -> ParseResult {
    ParseResult {
        path: path.to_string(),
        language: "python".to_string(),
        bytes: 0,
        lines: 0,
        symbols,
        chains,
        calls,
        fn_ptr_assigns: Vec::new(),
        file_deps: None,
    }
}

fn call(caller: u64, name: &str, position: usize) -> CallRecord {
    CallRecord {
        caller_id: caller,
        call_name: name.to_string(),
        position,
        arg_exprs: Vec::new(),
        line: 1,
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

/// Nhãn marker (branch label / exception type) — record rỗng call_name.
fn label(caller: u64, position: usize, text: &str) -> CallRecord {
    let mut r = call(caller, "", position);
    r.condition = Some(text.to_string());
    r
}

fn names(path: &codegraph_core::FullFlowPath) -> Vec<String> {
    path.steps.iter().map(|s| s.symbol_name.clone()).collect()
}

async fn build_idx(chains: HashMap<u64, Vec<u64>>, calls: Vec<CallRecord>) -> GraphIndex {
    let mut idx = GraphIndex::in_memory();
    // register() gán id tuần tự theo thứ tự symbols trong Vec — giữ đúng
    // thứ tự [a, b, c, handler] để id khớp với consts A/B/C/H.
    let symbols = vec![
        sym("a", A),
        sym("b", B),
        sym("c", C),
        sym("handler", H),
        sym("d", D),
    ];
    idx.ingest(&[result("t.py", symbols, chains, calls)], None)
        .await
        .unwrap();
    idx
}

#[tokio::test]
async fn if_else_paths_continue_after_block() {
    // Regression: true path không được cắt ở IF_FALSE/BRANCH_END — code sau
    // if/else (call d) phải xuất hiện trong MỌI path.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_IF_TRUE,
                B,
                MARKER_IF_FALSE,
                C,
                MARKER_BRANCH_END,
                D,
                MARKER_RETURN,
            ],
        ),
        (D, vec![D, MARKER_RETURN]),
        (B, vec![B, MARKER_RETURN]),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(paths.len() >= 2, "cần ≥2 path (true/false), got {paths:?}");
    eprintln!("DBG-TEST {paths:?}");
    for p in &paths {
        assert_eq!(p.ended_with, PathEnding::Returned);
        // Mọi path đều chạy code SAU if/else (gọi d) rồi return.
        assert!(
            names(p).contains(&"d".to_string()),
            "path bị cắt ở if/else: {:?}",
            names(p)
        );
        assert!(names(p).iter().any(|n| n == "b") || names(p).iter().any(|n| n == "c"));
    }
    let true_path = paths.iter().find(|p| names(p).contains(&"b".to_string()));
    let false_path = paths.iter().find(|p| names(p).contains(&"c".to_string()));
    assert!(true_path.is_some() && false_path.is_some());
}

#[tokio::test]
async fn switch_paths_per_case() {
    // switch 2 case: mỗi case một path, tất cả đều chạy code sau switch (return).
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_SWITCH_START,
                MARKER_SWITCH_CASE,
                B,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CASE,
                C,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CLOSE,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(paths.len() >= 2, "mỗi case một path, got {paths:?}");
    assert!(paths.iter().any(|p| names(p).contains(&"b".to_string())));
    assert!(paths.iter().any(|p| names(p).contains(&"c".to_string())));
    for p in &paths {
        assert_eq!(p.ended_with, PathEnding::Returned);
        assert_eq!(names(p).last().unwrap(), "a"); // return sau switch
    }
}

#[tokio::test]
async fn loop_break_exits_then_continues() {
    // for { b(); break; } → d(); return: break thoát loop rồi vẫn chạy code sau.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_LOOP,
                B,
                MARKER_BREAK,
                MARKER_LOOP_BACK,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| names(p).contains(&"b".to_string())
            && names(p).last() == Some(&"a".to_string())
            && p.ended_with == PathEnding::Returned),
        "break path phải chạy tiếp code sau loop: {paths:?}"
    );
}

#[tokio::test]
async fn loop_max_iter_exits_and_continues() {
    // while { b(); } (không break) → path thoát qua max_iter rồi chạy code sau.
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_LOOP, B, MARKER_LOOP_BACK, A, MARKER_RETURN],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        paths
            .iter()
            .any(|p| p.ended_with == PathEnding::Returned
                && names(p).last() == Some(&"a".to_string())),
        "path phải thoát loop qua max_iter rồi return: {paths:?}"
    );
}

#[tokio::test]
async fn call_descends_and_returns_with_stack_depths() {
    // a → b → c: trace b phải descend vào c, stack_depth tăng/giảm đúng.
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, B, MARKER_RETURN],
        ),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| names(p).contains(&"c".to_string())),
        "phải descend vào c: {paths:?}"
    );
    let p = paths
        .iter()
        .find(|p| names(p).contains(&"c".to_string()))
        .unwrap();
    let depths: Vec<(String, usize, &str)> = p
        .steps
        .iter()
        .map(|s| (s.symbol_name.clone(), s.stack_depth, ""))
        .collect();
    // Call c ở depth 3 (base a=1, root b=2, c=3) — kiểm tra c được ghi depth 3.
    let c_call = p.steps.iter().find(|s| s.symbol_name == "c").unwrap();
    assert_eq!(c_call.action, codegraph_core::TraceAction::Call);
    assert_eq!(c_call.stack_depth, 3, "{depths:?}");
    // Return của c rồi return của b.
    let returns: Vec<&codegraph_core::FlowStep> =
        p.steps.iter().filter(|s| s.symbol_name == "c").collect();
    assert!(
        returns
            .iter()
            .any(|s| s.action == codegraph_core::TraceAction::Return)
    );
}

#[tokio::test]
async fn throw_unwinds_to_matching_catch() {
    // python: def a(): try: b() except ValueError: handler(); return
    // b raise ValueError → unwind về catch của a, chạy handler, return bình thường.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_TRY_START,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                H,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_THROW]),
        (H, vec![H, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 2),
        call(A, "handler", 7),
        label(B, 1, "throw ValueError"),
        label(A, 6, "catch ValueError"),
    ];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| {
            p.ended_with == PathEnding::Returned
                && p.steps
                    .iter()
                    .any(|s| s.action == codegraph_core::TraceAction::Throw)
                && names(p).contains(&"handler".to_string())
        }),
        "throw phải unwind về catch rồi chạy handler: {paths:?}"
    );
}

#[tokio::test]
async fn throw_wrong_type_unwinds_through() {
    // raise TypeError nhưng handler chỉ catch ValueError → không catch, path Threw.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_TRY_START,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                H,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_THROW]),
        (H, vec![H, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 2),
        call(A, "handler", 7),
        label(B, 1, "throw TypeError"),
        label(A, 6, "catch ValueError"),
    ];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| p.ended_with == PathEnding::Threw),
        "type không khớp phải unwind hết: {paths:?}"
    );
    assert!(
        !paths
            .iter()
            .any(|p| names(p).contains(&"handler".to_string())),
        "handler không được chạy khi type không khớp: {paths:?}"
    );
}

#[tokio::test]
async fn throw_crosses_two_frames_to_catch() {
    // a → b → c, c raise ValueError, try chỉ bọc quanh call b của a:
    // throw phải xuyên qua b về catch của a.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_TRY_START,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                MARKER_CALL_ENTER,
                H,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT]),
        (C, vec![C, MARKER_THROW]),
    ]);
    let calls = vec![
        call(A, "b", 2),
        call(A, "handler", 7),
        call(B, "c", 1),
        label(C, 1, "throw ValueError"),
        label(A, 6, "catch ValueError"),
    ];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(C, 5, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| {
            p.ended_with == PathEnding::Returned && names(p).contains(&"handler".to_string())
        }),
        "throw xuyên 2 tầng phải về catch ở a: {paths:?}"
    );
}

#[tokio::test]
async fn no_double_return_after_leaf_call() {
    // call leaf ngay trước RETURN của hàm: chỉ MỘT step Return của a
    // (CALL_EXIT không ghi nữa khi phần tử kế là RETURN).
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "c", 2)];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    for p in &paths {
        let a_returns = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Return)
            .count();
        assert_eq!(a_returns, 1, "double return: {paths:?}");
    }
}

#[tokio::test]
async fn max_depth_one_still_returns_direct_caller_path() {
    // max_depth=1 (caller hops): path caller→target dài 2 vẫn phải được trace.
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(B, 1, 50, 1).await.unwrap();
    assert!(
        paths.iter().any(|p| names(p).contains(&"a".to_string())),
        "max_depth=1 phải trả path qua direct caller: {paths:?}"
    );
}

#[tokio::test]
async fn continue_heavy_loop_bounded_by_loop_cap() {
    // while { if (skip) { i++; continue; } i++; } — continue không được phép
    // mở rộng loop vô hạn: cap (mặc định 1) phải kết thúc loop.
    let chains = HashMap::from([(
        A,
        vec![
            A,
            MARKER_LOOP,
            MARKER_IF_TRUE,
            MARKER_CONTINUE,
            MARKER_BRANCH_END,
            A,
            MARKER_LOOP_BACK,
            A,
            MARKER_RETURN,
        ],
    )]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        paths
            .iter()
            .any(|p| p.ended_with == PathEnding::Returned
                && names(p).last() == Some(&"a".to_string())),
        "continue phải thoát loop theo cap rồi return: {paths:?}"
    );
    for p in &paths {
        let loop_steps = p
            .steps
            .iter()
            .filter(|s| s.action == codegraph_core::TraceAction::Loop)
            .count();
        assert!(
            loop_steps <= 4,
            "loop không được mở rộng quá cap: {loop_steps}"
        );
    }
}

/// H1: resume-position re-descent.
/// After callee frame pops, caller pos is at the callee element itself (pos+1 from descend).
/// If we don't advance past it, the same call re-enters on the next loop.
#[tokio::test]
async fn h1_no_resume_redescent() {
    // a -> b -> c: trace b. b calls c at pos 1.
    // After c frame pops, b should advance past CALL_EXIT (pos 3), not re-enter c.
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, B, MARKER_RETURN],
        ),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let idx = build_idx(chains, vec![]).await;
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty(), "need at least one path");
    for p in &paths {
        // Exactly one Call step for 'c' — no re-entry cycle
        let c_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "c" && s.action == codegraph_core::TraceAction::Call)
            .count();
        assert_eq!(
            c_calls, 1,
            "c must be called exactly once, got {c_calls}: {p:?}"
        );
        // Path must complete
        assert_eq!(
            p.ended_with,
            PathEnding::Returned,
            "path must end Returned: {p:?}"
        );
    }
}

/// H2: call-site identity loss.
/// One caller calls the same callee at two different chain positions with different lines.
/// Both call sites must appear as distinct Call steps across different paths with their
/// own line/position. We trace the CALLEE (B) to see its callers (A) with their call-site lines.
#[tokio::test]
async fn h2_call_site_identity_preserved() {
    // a calls b twice: chain has B at positions 2 and 6 (after MARKER_CALL_ENTER at 1 and 5)
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                A, // some stmt
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    // CallRecord.position must be the chain index of the callee element (B at 2 and 6)
    let calls = vec![call(A, "b", 2), call(A, "b", 6)];
    // Override lines in call records
    let mut calls = calls;
    calls[0].line = 10;
    calls[1].line = 20;
    let idx = build_idx(chains, calls).await;
    // Trace B to see caller A's call sites to B - we should get multiple paths
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    // Collect all caller prefix lines across ALL paths
    let mut all_a_lines = Vec::new();
    for p in &paths {
        for s in &p.steps {
            if s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call {
                all_a_lines.push(s.line);
            }
        }
    }
    assert!(
        all_a_lines.contains(&10) && all_a_lines.contains(&20),
        "across all paths, call sites must have distinct lines 10 and 20, got {all_a_lines:?}: {paths:?}"
    );
}

/// H3: dedup collision between states with same frame pos but different loop_iters.
/// A loop with an if inside. Two states can have same (func_id, pos) and step count
/// but different loop iteration counts. The current state_key ignores loop_iters.
#[tokio::test]
async fn h3_dedup_respects_loop_iters() {
    // a: loop { if (cond) { b(); } else { c(); } }
    // Both branches call different functions. At loop back, iteration count differs.
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_LOOP,
                MARKER_IF_TRUE,
                B,
                MARKER_IF_FALSE,
                C,
                MARKER_BRANCH_END,
                MARKER_LOOP_BACK,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let calls = vec![
        call(A, "b", 2),
        call(A, "c", 4),
        label(A, 1, "i < 2"),
        label(A, 2, "i < 2"),
    ];
    let idx = build_idx(chains, calls).await;
    // max_loop_iter = 2: loop runs twice, so we should get paths with b and c in each iteration
    let paths = idx.trace_full_flow(A, 5, 50, 2).await.unwrap();
    assert!(!paths.is_empty());
    // With max_loop_iter=2, we should see at least paths that visited both branches
    // across the two iterations. The exact count depends on path fork behavior.
    // Key assertion: no state silently dropped such that a branch vanishes entirely.
    let all_names: Vec<String> = paths.iter().flat_map(names).collect();
    assert!(
        all_names.contains(&"b".to_string()),
        "branch b must appear: {paths:?}"
    );
    assert!(
        all_names.contains(&"c".to_string()),
        "branch c must appear: {paths:?}"
    );
}

/// H4: recursion behaviour — self and mutual recursion terminate with bounded steps.
#[tokio::test]
async fn h4_self_recursion_bounded() {
    // a -> a (direct recursion): chain[0]=A, CALL_ENTER, callee A at pos 2, CALL_EXIT, RETURN
    let chains = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, A, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let calls = vec![call(A, "a", 2)]; // callee A at chain position 2
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        !paths.is_empty(),
        "recursion must produce at least one path"
    );
    for p in &paths {
        // Should terminate (Returned or DepthLimit, not infinite)
        assert!(
            matches!(p.ended_with, PathEnding::Returned | PathEnding::DepthLimit),
            "recursive path must end bounded: {p:?}"
        );
        // Steps should be bounded
        assert!(
            p.steps.len() <= 800,
            "steps bounded by MAX_PATH_STEPS: {p:?}"
        );
        // Call 'a' appears: root Call (depth 1) + leaf recursive Call (depth 2)
        // The cycle guard prevents DESCEND into the recursive call, so it becomes a leaf.
        // We should see exactly 2 Call steps for 'a': root + leaf (no infinite descent).
        let a_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call)
            .count();
        assert_eq!(
            a_calls, 2,
            "self-recursion must show root + leaf, no re-descend: {a_calls}: {p:?}"
        );
        // No Return step for 'a' at depth 2 (leaf call doesn't get Return)
        let a_returns = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Return)
            .count();
        assert_eq!(
            a_returns, 1,
            "only root 'a' should have Return: {a_returns}: {p:?}"
        );
    }
}

/// Phase 1: nested calls a -> b -> c -> d with exact Call counts per symbol.
#[tokio::test]
async fn phase1_nested_calls_exact_counts() {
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
    let calls = vec![call(A, "b", 1), call(B, "c", 1), call(C, "d", 1)];
    let idx = build_idx(chains, calls).await;
    // Trace B (target) to get caller A + internal B->C->D
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    let p = paths
        .iter()
        .find(|p| names(p).contains(&"d".to_string()))
        .unwrap();
    // b is root frame at depth 2 (caller a at depth 1)
    // b calls c at depth 3, c calls d at depth 4
    let b_call = p
        .steps
        .iter()
        .find(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Call)
        .unwrap();
    assert_eq!(b_call.stack_depth, 2, "b is root frame at depth 2");
    let c_call = p
        .steps
        .iter()
        .find(|s| s.symbol_name == "c" && s.action == codegraph_core::TraceAction::Call)
        .unwrap();
    assert_eq!(c_call.stack_depth, 3);
    let d_call = p
        .steps
        .iter()
        .find(|s| s.symbol_name == "d" && s.action == codegraph_core::TraceAction::Call)
        .unwrap();
    assert_eq!(d_call.stack_depth, 4);
    // Each returns
    assert!(
        p.steps
            .iter()
            .any(|s| s.symbol_name == "d" && s.action == codegraph_core::TraceAction::Return)
    );
    assert!(
        p.steps
            .iter()
            .any(|s| s.symbol_name == "c" && s.action == codegraph_core::TraceAction::Return)
    );
    assert!(
        p.steps
            .iter()
            .any(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Return)
    );
}

/// Phase 1: multiple call sites from one caller, distinct call_pos and lines.
#[tokio::test]
async fn phase1_multiple_call_sites_distinct() {
    // a calls b twice at different positions with different lines and into_var
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                A,
                MARKER_CALL_ENTER,
                B,
                MARKER_CALL_EXIT,
                A,
                MARKER_RETURN,
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 2), call(A, "b", 6)];
    let mut calls = calls;
    calls[0].line = 10;
    calls[1].line = 20;
    calls[0].into_var = Some("x".to_string());
    calls[1].into_var = Some("y".to_string());
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(B, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    // Collect all 'a' Call steps across paths
    let mut a_calls = Vec::new();
    for p in &paths {
        for s in &p.steps {
            if s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call {
                a_calls.push(s);
            }
        }
    }
    assert_eq!(a_calls.len(), 2, "must have 2 distinct call sites");
    let lines: Vec<_> = a_calls.iter().map(|s| s.line).collect();
    let into_vars: Vec<_> = a_calls.iter().map(|s| s.into_var.clone()).collect();
    let call_poses: Vec<_> = a_calls.iter().map(|s| s.call_pos).collect();
    assert!(
        lines.contains(&10) && lines.contains(&20),
        "lines distinct: {lines:?}"
    );
    assert!(
        into_vars.contains(&Some("x".to_string())) && into_vars.contains(&Some("y".to_string())),
        "into_vars distinct: {into_vars:?}"
    );
    assert!(
        call_poses.contains(&Some(2)) && call_poses.contains(&Some(6)),
        "call_pos distinct: {call_poses:?}"
    );
}

/// Phase 1: multiple callers of one target, each prefix at its own call-site line.
#[tokio::test]
async fn phase1_multiple_callers_distinct_prefixes() {
    // c1 -> t, c2 -> t (two callers of target t) - use existing consts A, B, C as c1, c2, t
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, C, MARKER_CALL_EXIT, B, MARKER_RETURN],
        ),
        (C, vec![C, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "c", 2), call(B, "c", 2)];
    let mut calls = calls;
    calls[0].line = 100;
    calls[1].line = 200;
    calls[0].into_var = Some("r1".to_string());
    calls[1].into_var = Some("r2".to_string());

    let idx = build_idx(chains, calls).await;

    let paths = idx.trace_full_flow(C, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    // Collect all caller Call steps across paths
    let mut caller_calls = Vec::new();
    for p in &paths {
        for s in &p.steps {
            if (s.symbol_name == "a" || s.symbol_name == "b")
                && s.action == codegraph_core::TraceAction::Call
            {
                caller_calls.push(s);
            }
        }
    }
    assert_eq!(
        caller_calls.len(),
        2,
        "must have 2 distinct caller call sites"
    );
    let lines: Vec<_> = caller_calls.iter().map(|s| s.line).collect();
    let into_vars: Vec<_> = caller_calls.iter().map(|s| s.into_var.clone()).collect();
    assert!(
        lines.contains(&100) && lines.contains(&200),
        "caller lines distinct: {lines:?}"
    );
    assert!(
        into_vars.contains(&Some("r1".to_string())) && into_vars.contains(&Some("r2".to_string())),
        "caller into_vars distinct: {into_vars:?}"
    );
}

/// Phase 1: conditional returns, early and late, both endings present.
#[tokio::test]
async fn phase1_conditional_returns_both_endings() {
    // a: if (cond) { return; } b(); return;
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_IF_TRUE,
                MARKER_RETURN, // early return inside if
                MARKER_IF_FALSE,
                MARKER_CALL_ENTER, // call b
                B,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN, // late return after if
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 4)];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        paths.len() >= 2,
        "need at least 2 paths (early/late return), got {paths:?}"
    );
    // One path ends at early return (inside if, before b)
    let early = paths.iter().find(|p| !names(p).contains(&"b".to_string()));
    assert!(
        early.is_some(),
        "must have early-return path without b: {paths:?}"
    );
    assert_eq!(early.unwrap().ended_with, PathEnding::Returned);
    // One path runs b then late return
    let late = paths
        .iter()
        .find(|p| names(p).contains(&"b".to_string()) && names(p).last() == Some(&"a".to_string()));
    assert!(
        late.is_some(),
        "must have late-return path with b then a return: {paths:?}"
    );
    assert_eq!(late.unwrap().ended_with, PathEnding::Returned);
}

/// Phase 1: recursion, self and mutual, terminates with bounded steps.
#[tokio::test]
async fn phase1_recursion_self_and_mutual_bounded() {
    // Self recursion
    let chains1 = HashMap::from([(
        A,
        vec![A, MARKER_CALL_ENTER, A, MARKER_CALL_EXIT, MARKER_RETURN],
    )]);
    let calls1 = vec![call(A, "a", 2)];
    let idx1 = build_idx(chains1, calls1).await;
    let paths1 = idx1.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(!paths1.is_empty());
    for p in &paths1 {
        assert!(matches!(
            p.ended_with,
            PathEnding::Returned | PathEnding::DepthLimit
        ));
        assert!(p.steps.len() <= 800);
        let a_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call)
            .count();
        assert_eq!(a_calls, 2); // root + leaf
    }

    // Mutual recursion: A -> B -> A
    let chains2 = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, A, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
    ]);
    let calls2 = vec![call(A, "b", 2), call(B, "a", 2)];
    let idx2 = build_idx(chains2, calls2).await;
    let paths2 = idx2.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(!paths2.is_empty());
    for p in &paths2 {
        assert!(matches!(
            p.ended_with,
            PathEnding::Returned | PathEnding::DepthLimit
        ));
        assert!(p.steps.len() <= 800);
        let a_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call)
            .count();
        let b_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Call)
            .count();
        assert_eq!(a_calls, 2); // root A + leaf A
        assert_eq!(b_calls, 2); // root B + leaf B
    }
}

/// Phase 1: into_var binding present on Call steps where fixtures set it.
#[tokio::test]
async fn phase1_into_var_binding_on_calls() {
    // a -> b with into_var = "result"
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, A, MARKER_RETURN],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 2)];
    let mut calls = calls;
    calls[0].into_var = Some("result".to_string());
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(!paths.is_empty());
    for p in &paths {
        let b_calls: Vec<_> = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Call)
            .collect();
        assert_eq!(b_calls.len(), 1);
        assert_eq!(
            b_calls[0].into_var,
            Some("result".to_string()),
            "into_var must be bound: {p:?}"
        );
    }
}

#[tokio::test]
async fn h4_mutual_recursion_bounded() {
    // a -> b -> a (mutual recursion): chain has callee at pos 2
    // Trace target=A -> caller B is root frame.
    // B calls A (descend), A calls B (leaf, cycle), A returns, B returns.
    // B: Call (root), Call (leaf from A), Return (root) = 2 Calls, 1 Return
    // A: Call (from B), Call (leaf B from A), Return = 2 Calls, 1 Return
    let chains = HashMap::from([
        (
            A,
            vec![A, MARKER_CALL_ENTER, B, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
        (
            B,
            vec![B, MARKER_CALL_ENTER, A, MARKER_CALL_EXIT, MARKER_RETURN],
        ),
    ]);
    let calls = vec![call(A, "b", 2), call(B, "a", 2)];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        !paths.is_empty(),
        "mutual recursion must produce at least one path"
    );
    for p in &paths {
        assert!(
            matches!(p.ended_with, PathEnding::Returned | PathEnding::DepthLimit),
            "mutual recursive path must end bounded: {p:?}"
        );
        assert!(p.steps.len() <= 800, "steps bounded: {p:?}");
        let a_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Call)
            .count();
        let b_calls = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Call)
            .count();
        let a_returns = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "a" && s.action == codegraph_core::TraceAction::Return)
            .count();
        let b_returns = p
            .steps
            .iter()
            .filter(|s| s.symbol_name == "b" && s.action == codegraph_core::TraceAction::Return)
            .count();
        // B is root (target's caller), A descends, mutual leaf calls
        assert_eq!(
            a_calls, 2,
            "mutual recursion: a has root call + leaf: {a_calls}: {p:?}"
        );
        assert_eq!(
            b_calls, 2,
            "mutual recursion: b has root call + leaf: {b_calls}: {p:?}"
        );
        assert_eq!(a_returns, 1, "a has one Return: {a_returns}: {p:?}");
        assert_eq!(b_returns, 1, "b has one Return: {b_returns}: {p:?}");
    }
}

/// H5: conditional returns — early RETURN inside a branch and late RETURN after branch.
/// Both return sites must appear as distinct path endings with branch condition steps intact.
#[tokio::test]
async fn h5_conditional_returns_both_endings() {
    // a: if (cond) { return; } b(); return;
    // Two paths: one ends at early return inside if, one runs b() then late return
    let chains = HashMap::from([
        (
            A,
            vec![
                A,
                MARKER_IF_TRUE,
                MARKER_RETURN, // early return inside if
                MARKER_IF_FALSE,
                MARKER_CALL_ENTER, // call b
                B,
                MARKER_CALL_EXIT,
                MARKER_BRANCH_END,
                MARKER_RETURN, // late return after if
            ],
        ),
        (B, vec![B, MARKER_RETURN]),
    ]);
    let calls = vec![call(A, "b", 4)];
    let idx = build_idx(chains, calls).await;
    let paths = idx.trace_full_flow(A, 5, 50, 1).await.unwrap();
    assert!(
        paths.len() >= 2,
        "need at least 2 paths (early/late return), got {paths:?}"
    );
    // One path ends at early return (inside if, before b)
    let early = paths.iter().find(|p| !names(p).contains(&"b".to_string()));
    assert!(
        early.is_some(),
        "must have early-return path without b: {paths:?}"
    );
    assert_eq!(early.unwrap().ended_with, PathEnding::Returned);
    // One path runs b then late return
    let late = paths
        .iter()
        .find(|p| names(p).contains(&"b".to_string()) && names(p).last() == Some(&"a".to_string()));
    assert!(
        late.is_some(),
        "must have late-return path with b then a return: {paths:?}"
    );
    assert_eq!(late.unwrap().ended_with, PathEnding::Returned);
}
