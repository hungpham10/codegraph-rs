//! Benchmark the interprocedural flow explorer.
//!
//! Reports wall time per shape plus the exploration statistics the engine
//! produces (states explored, deduplicated states, peak frame depth), because
//! the interesting cost of this engine is state growth rather than raw calls.
//!
//! ```bash
//! cargo bench -p codegraph-graph --bench flow_explore
//! ```

use codegraph_core::{
    CallRecord, EffectType, MARKER_BRANCH_END, MARKER_CALL_ENTER, MARKER_CALL_EXIT,
    MARKER_CATCH_START, MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_IF_FALSE, MARKER_IF_TRUE,
    MARKER_RETURN, MARKER_THROW, MARKER_TRY_END, MARKER_TRY_START, SYMBOL_BASE, ScopeLevel, Symbol,
    SymbolKind,
};
use codegraph_graph::{GraphIndex, ParseResult};
use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use std::collections::HashMap;

fn symbol(name: &str, id: u64) -> Symbol {
    Symbol {
        id,
        name: name.to_string(),
        kind: SymbolKind::Function,
        scope: ScopeLevel::Global,
        scope_id: 0,
        type_ref: 0,
        type_name: None,
        file: "bench.java".to_string(),
        line: 1,
        end_line: 50,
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

/// A linear call chain `depth` functions deep.
fn linear_chain(depth: usize) -> (Vec<Symbol>, HashMap<u64, Vec<u64>>, Vec<CallRecord>) {
    let mut symbols = Vec::new();
    let mut chains = HashMap::new();
    let mut calls = Vec::new();
    for i in 0..depth {
        let id = SYMBOL_BASE + i as u64;
        symbols.push(symbol(&format!("fn{i}"), id));
        if i + 1 < depth {
            let next = id + 1;
            chains.insert(
                id,
                vec![id, MARKER_CALL_ENTER, next, MARKER_CALL_EXIT, MARKER_RETURN],
            );
            calls.push(call(id, &format!("fn{}", i + 1), 2, i as u32 + 2));
        } else {
            chains.insert(id, vec![id, MARKER_RETURN]);
        }
    }
    (symbols, chains, calls)
}

/// One function with `branches` independent if/else pairs.
fn branchy(branches: usize) -> (Vec<Symbol>, HashMap<u64, Vec<u64>>, Vec<CallRecord>) {
    let entry = SYMBOL_BASE;
    let mut chain = vec![entry];
    let mut calls = Vec::new();
    let mut symbols = vec![symbol("entry", entry)];
    for b in 0..branches {
        let left = SYMBOL_BASE + (2 * b) as u64 + 1;
        let right = left + 1;
        symbols.push(symbol(&format!("left{b}"), left));
        symbols.push(symbol(&format!("right{b}"), right));
        let if_pos = chain.len();
        chain.push(MARKER_IF_TRUE);
        chain.push(MARKER_CALL_ENTER);
        chain.push(left);
        chain.push(MARKER_CALL_EXIT);
        chain.push(MARKER_IF_FALSE);
        chain.push(MARKER_CALL_ENTER);
        chain.push(right);
        chain.push(MARKER_CALL_EXIT);
        chain.push(MARKER_BRANCH_END);
        calls.push(label(entry, if_pos, &format!("cond{b}"), b as u32 + 2));
        calls.push(call(entry, &format!("left{b}"), if_pos + 2, b as u32 + 3));
        calls.push(call(entry, &format!("right{b}"), if_pos + 6, b as u32 + 4));
    }
    chain.push(MARKER_RETURN);
    let mut chains = HashMap::from([(entry, chain)]);
    for sym in symbols.iter().skip(1) {
        let id = sym.id;
        chains.insert(id, vec![id, MARKER_RETURN]);
    }
    (symbols, chains, calls)
}

/// A try/catch/finally body, matching the exception shapes from the tests.
fn exception_flow() -> (Vec<Symbol>, HashMap<u64, Vec<u64>>, Vec<CallRecord>) {
    let entry = SYMBOL_BASE;
    let handler = SYMBOL_BASE + 1;
    let cleanup = SYMBOL_BASE + 2;
    let chain = vec![
        entry,
        MARKER_TRY_START,
        MARKER_THROW,
        MARKER_TRY_END,
        MARKER_CATCH_START,
        MARKER_CALL_ENTER,
        handler,
        MARKER_CALL_EXIT,
        MARKER_BRANCH_END,
        MARKER_FINALLY_START,
        MARKER_CALL_ENTER,
        cleanup,
        MARKER_CALL_EXIT,
        MARKER_FINALLY_END,
        MARKER_RETURN,
    ];
    let chains = HashMap::from([
        (entry, chain),
        (handler, vec![handler, MARKER_RETURN]),
        (cleanup, vec![cleanup, MARKER_RETURN]),
    ]);
    let calls = vec![
        label(entry, 2, "throw IOException", 3),
        label(entry, 4, "catch IOException", 4),
        call(entry, "recover", 6, 5),
        call(entry, "cleanup", 11, 7),
    ];
    (
        vec![
            symbol("entry", entry),
            symbol("recover", handler),
            symbol("cleanup", cleanup),
        ],
        chains,
        calls,
    )
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

fn index(
    rt: &tokio::runtime::Runtime,
    symbols: Vec<Symbol>,
    chains: HashMap<u64, Vec<u64>>,
    calls: Vec<CallRecord>,
) -> GraphIndex {
    rt.block_on(async {
        let mut idx = GraphIndex::in_memory();
        idx.ingest(
            &[ParseResult {
                path: "bench.java".to_string(),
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
    })
}

fn bench_linear(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("flow_explore_linear");
    for depth in [1usize, 2, 4, 8, 16] {
        let (symbols, chains, calls) = linear_chain(depth);
        let idx = index(&rt, symbols, chains, calls);
        group.bench_with_input(BenchmarkId::from_parameter(depth), &depth, |b, _| {
            b.iter(|| {
                let slice = rt.block_on(async {
                    idx.explore_flow(SYMBOL_BASE, None, Some(1))
                        .await
                        .unwrap()
                        .remove(0)
                });
                black_box(slice)
            });
        });
    }
    group.finish();
}

fn bench_branchy(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("flow_explore_branches");
    for branches in [1usize, 3, 5, 6] {
        let (symbols, chains, calls) = branchy(branches);
        let idx = index(&rt, symbols, chains, calls);
        group.bench_with_input(BenchmarkId::from_parameter(branches), &branches, |b, _| {
            b.iter(|| {
                let paths =
                    rt.block_on(async { idx.explore_flow(SYMBOL_BASE, None, None).await.unwrap() });
                black_box(paths)
            });
        });
    }
    group.finish();
}

fn bench_exception(c: &mut Criterion) {
    let rt = runtime();
    let (symbols, chains, calls) = exception_flow();
    let idx = index(&rt, symbols, chains, calls);
    let mut group = c.benchmark_group("flow_explore_exception");
    group.bench_function("throw_catch_finally", |b| {
        b.iter(|| {
            let paths =
                rt.block_on(async { idx.explore_flow(SYMBOL_BASE, None, None).await.unwrap() });
            black_box(paths)
        });
    });
    group.finish();
}

/// Prints the stats the engine reports, so a run shows state growth next to time.
fn report_budgets(_c: &mut Criterion) {
    let rt = runtime();
    let (symbols, chains, calls) = branchy(6);
    let idx = index(&rt, symbols, chains, calls);
    let slices = rt.block_on(async { idx.explore_flow(SYMBOL_BASE, None, None).await.unwrap() });
    let stats = slices.first().map(|s| s.stats).unwrap_or_default();
    eprintln!(
        "flow_explore stats: paths={} states={} deduped={} steps={} peak_frames={}",
        slices.len(),
        stats.states_explored,
        stats.states_deduped,
        stats.steps_total,
        stats.frames_peak
    );

    let (symbols, chains, calls) = linear_chain(16);
    let idx = index(&rt, symbols, chains, calls);
    let slice = rt.block_on(async {
        idx.explore_flow(SYMBOL_BASE, None, Some(1))
            .await
            .unwrap()
            .remove(0)
    });
    eprintln!(
        "flow_explore linear16: steps={} peak_frames={} calls={}",
        slice.stats.steps_total,
        slice.stats.frames_peak,
        slice.calls.len()
    );
}

criterion_group!(
    benches,
    bench_linear,
    bench_branchy,
    bench_exception,
    report_budgets
);
criterion_main!(benches);
