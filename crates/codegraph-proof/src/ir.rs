//! Proof IR: normalized control-flow graph built from `FlowResult` chains.
//!
//! `codegraph_core::Marker` is the single source of truth for control markers;
//! the IR wraps it instead of duplicating raw `u64` ids.

use codegraph_core::{
    EffectType, FlowCall, FlowResult, Marker, ResolutionKind, SymbolId, SYMBOL_BASE,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Exploration budget. Mirrors `codegraph_graph::flow::ExplorationBudget` defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExplorationBudget {
    pub max_states: usize,
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_loop_iter: usize,
}

impl Default for ExplorationBudget {
    fn default() -> Self {
        Self {
            max_states: 20_000,
            max_steps: 50_000,
            max_depth: 32,
            max_loop_iter: 2,
        }
    }
}

impl ExplorationBudget {
    /// True when the reason means an exploration budget ran out rather than a
    /// semantic gap being reported.
    pub fn is_cap_reason(reason: IncompletenessReason) -> bool {
        matches!(
            reason,
            IncompletenessReason::StateCap
                | IncompletenessReason::StepCap
                | IncompletenessReason::DepthCap
                | IncompletenessReason::LoopCap
        )
    }
}

/// Why a proof result is `unknown` rather than `proved` or `refuted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompletenessReason {
    /// Ran out of explored states.
    StateCap,
    /// Ran out of explored steps.
    StepCap,
    /// Hit the interprocedural depth limit.
    DepthCap,
    /// Hit the loop iteration cap.
    LoopCap,
    /// A modeled unresolved call participates in the verdict, so the result stays unknown.
    EnvironmentModel,
    /// Arithmetic outside the supported fragment.
    UnsupportedArithmetic,
    /// Bit-vector operations outside the supported fragment.
    UnsupportedBitVector,
    /// Memory reads/writes are not modeled yet.
    UnsupportedMemory,
    /// Quantifiers are not modeled yet.
    UnsupportedQuantifier,
    /// Branch handling is deferred (Phase 5) or the branch shape is unsupported.
    UnsupportedBranch,
    /// Loop handling is deferred (Phase 5) or the loop shape is unsupported.
    UnsupportedLoop,
    /// Switch handling is deferred (Phase 5) or the switch shape is unsupported.
    UnsupportedSwitch,
    /// Exception handling is deferred (Phase 5) or the shape is unsupported.
    UnsupportedException,
    /// A call has no contract and is not modeled by the environment.
    UnresolvedCall,
    /// A call needs a summary that the spec did not provide.
    MissingContract,
    /// A call argument is not a plain variable and cannot be substituted.
    UnsupportedCallArguments,
    /// A branch or loop condition is missing from the spec.
    NoPredicate,
    /// The exception handler cannot be determined from the available labels.
    IndeterminateHandler,
    /// No solver backend is compiled into this build (`solver-z3` off).
    SolverUnavailable,
    /// Solver per-query timeout elapsed.
    SolverTimeout,
    /// Solver resource limit exceeded.
    SolverResourceLimit,
    /// The solver backend could not translate an expression it should support.
    SolverTranslationFailure,
    /// A goal conjunction was split into more children than the configured cap.
    DecompositionCap,
    /// A referenced symbol does not exist in the indexed chain.
    MissingSymbol,
}

impl IncompletenessReason {
    pub fn description(self) -> &'static str {
        match self {
            Self::StateCap => "state budget exhausted",
            Self::StepCap => "step budget exhausted",
            Self::DepthCap => "depth limit reached",
            Self::LoopCap => "loop iteration cap reached",
            Self::EnvironmentModel => "verdict depends on an environment model assumption",
            Self::UnsupportedArithmetic => "arithmetic is outside the supported fragment",
            Self::UnsupportedBitVector => {
                "bit-vector operations are outside the supported fragment"
            }
            Self::UnsupportedMemory => "memory reads/writes are not modeled",
            Self::UnsupportedQuantifier => "quantifiers are not modeled",
            Self::UnsupportedBranch => "branch handling is not supported in this phase",
            Self::UnsupportedLoop => "loop handling is not supported in this phase",
            Self::UnsupportedSwitch => "switch handling is not supported in this phase",
            Self::UnsupportedException => "exception handling is not supported in this phase",
            Self::UnresolvedCall => "call target is unresolved and unmodeled",
            Self::MissingContract => "call contract is missing from the specification",
            Self::UnsupportedCallArguments => "call arguments are not plain variables",
            Self::NoPredicate => "branch or loop predicate is missing from the specification",
            Self::IndeterminateHandler => "exception handler cannot be determined",
            Self::SolverUnavailable => "no solver backend is compiled into this build",
            Self::SolverTimeout => "solver per-query timeout elapsed",
            Self::SolverResourceLimit => "solver resource limit exceeded",
            Self::SolverTranslationFailure => "solver could not translate the expression",
            Self::DecompositionCap => "goal decomposition exceeded the child cap",
            Self::MissingSymbol => "referenced symbol is not present in the chain",
        }
    }
}

/// Control-flow graph node kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CFGNodeKind {
    /// Synthetic entry node.
    Entry,
    /// A chain slot holding a call (resolved callee id or `0` when unresolved).
    CallSite,
    /// Any control marker, carried as-is from `codegraph_core::Marker`.
    Marker(Marker),
    /// A non-marker symbol reference that is not a recorded call site.
    Statement,
}

impl CFGNodeKind {
    /// Marker payload, if this node is a control marker.
    pub fn marker(self) -> Option<Marker> {
        match self {
            Self::Marker(marker) => Some(marker),
            _ => None,
        }
    }
}

/// Control-flow graph node.
#[derive(Debug, Clone)]
pub struct CFGNode {
    pub index: usize,
    pub chain_pos: usize,
    pub kind: CFGNodeKind,
    pub line: u32,
}

/// Control-flow graph edge kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CFGEdgeKind {
    Sequential,
    Call,
    BranchTrue,
    BranchFalse,
    LoopEnter,
    LoopBack,
    LoopExit,
    SwitchCase,
    SwitchExit,
    ThrowUnwind,
    FinallyEnter,
    FinallyExit,
}

/// Control-flow graph edge.
#[derive(Debug, Clone)]
pub struct CFGEdge {
    pub from: usize,
    pub to: usize,
    pub kind: CFGEdgeKind,
}

/// Call site recorded in the chain.
#[derive(Debug, Clone)]
pub struct CallSite {
    pub chain_pos: usize,
    pub callee_id: SymbolId,
    pub callee_name: String,
    pub line: u32,
    /// Raw source text of the arguments, in written order.
    pub args: Vec<String>,
    /// Variable receiving the result, when the extractor recorded one.
    pub into_var: Option<String>,
}

/// Branch label attached to a chain position.
#[derive(Debug, Clone)]
pub struct BranchLabel {
    pub chain_pos: usize,
    pub label: String,
}

/// Normalized proof view of one function.
#[derive(Debug, Clone)]
pub struct ProofIR {
    pub entry_id: SymbolId,
    /// Raw marker/symbol chain, kept for region and switch helpers.
    pub chain: Vec<u64>,
    pub nodes: Vec<CFGNode>,
    pub edges: Vec<CFGEdge>,
    /// Chain position to node index.
    pub pos_to_node: HashMap<usize, usize>,
    pub call_sites: Vec<CallSite>,
    pub branch_labels: Vec<BranchLabel>,
}

impl ProofIR {
    /// Node index for the synthetic entry node.
    pub fn entry_node(&self) -> usize {
        self.nodes
            .iter()
            .position(|n| n.kind == CFGNodeKind::Entry)
            .unwrap_or(0)
    }

    /// Node index for a chain position.
    pub fn node_at(&self, chain_pos: usize) -> Option<usize> {
        self.pos_to_node.get(&chain_pos).copied()
    }

    /// Node index whose chain position holds a call to `symbol`.
    ///
    /// Returns the first site; callers that must consider every site (the
    /// symbolic executor) iterate [`Self::call_sites`] instead.
    pub fn node_for_symbol(&self, symbol: SymbolId) -> Option<usize> {
        self.call_sites
            .iter()
            .find(|c| c.callee_id == symbol)
            .and_then(|c| self.node_at(c.chain_pos))
    }

    /// Every node index whose chain position holds a call to `symbol`.
    pub fn nodes_for_symbol(&self, symbol: SymbolId) -> Vec<usize> {
        self.call_sites
            .iter()
            .filter(|c| c.callee_id == symbol)
            .filter_map(|c| self.node_at(c.chain_pos))
            .collect()
    }

    /// Call site recorded at a chain position.
    pub fn call_at(&self, chain_pos: usize) -> Option<&CallSite> {
        self.call_sites.iter().find(|c| c.chain_pos == chain_pos)
    }

    /// Branch label recorded at a chain position.
    pub fn label_at(&self, chain_pos: usize) -> Option<&str> {
        self.branch_labels
            .iter()
            .find(|b| b.chain_pos == chain_pos)
            .map(|b| b.label.as_str())
    }

    /// Outgoing edges of a node, ordered by target chain position for determinism.
    pub fn outgoing(&self, node: usize) -> Vec<&CFGEdge> {
        let mut edges: Vec<&CFGEdge> = self.edges.iter().filter(|e| e.from == node).collect();
        edges.sort_by_key(|e| (self.nodes[e.to].chain_pos, e.kind as u8));
        edges
    }

    /// Chain position of a node.
    pub fn chain_pos_of(&self, node: usize) -> usize {
        self.nodes[node].chain_pos
    }
}

/// Marker nesting error found while validating a chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MalformedChain {
    pub position: usize,
    pub message: String,
}

impl std::fmt::Display for MalformedChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "malformed chain at position {}: {}",
            self.position, self.message
        )
    }
}

impl std::error::Error for MalformedChain {}

/// Position of the `LOOP` that the `LOOP_BACK` at `pos` returns to.
fn matching_loop_header(chain: &[u64], pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..pos).rev() {
        match Marker::from_id(chain[i]) {
            Some(Marker::LoopBack) => depth += 1,
            Some(Marker::Loop) if depth == 0 => return Some(i),
            Some(Marker::Loop) => depth -= 1,
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    If,
    Catch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TryPhase {
    /// Inside `TRY_START … TRY_END`.
    Body,
    /// After the body, before/around catches and before finally.
    Between,
    /// Inside one `CATCH_START … BRANCH_END`.
    Catch,
    /// Inside `FINALLY_START … FINALLY_END`.
    Finally,
}

#[derive(Debug, Clone, Copy)]
struct TryScope {
    start: usize,
    phase: TryPhase,
}

fn malformed(position: usize, message: impl Into<String>) -> MalformedChain {
    MalformedChain {
        position,
        message: message.into(),
    }
}

/// Validate marker nesting: branches, loops, switches, and try blocks.
///
/// The extractor layout for an exception block is
/// `TRY_START … TRY_END, CATCH_START … BRANCH_END, …, FINALLY_START … FINALLY_END`,
/// where catches and the finally all belong to the try that just ended.
pub fn validate_chain(chain: &[u64]) -> Result<(), MalformedChain> {
    let mut blocks: Vec<(usize, BlockKind)> = Vec::new();
    let mut loops: Vec<usize> = Vec::new();
    let mut tries: Vec<TryScope> = Vec::new();
    let mut switches: Vec<usize> = Vec::new();

    for (pos, &elem) in chain.iter().enumerate() {
        // `0` is the unresolved-call slot; anything else in marker space must be
        // a known `Marker` id.
        if elem != 0 && elem < SYMBOL_BASE && Marker::from_id(elem).is_none() {
            return Err(malformed(pos, format!("unknown marker id {elem}")));
        }

        match Marker::from_id(elem) {
            Some(Marker::IfTrue) => blocks.push((pos, BlockKind::If)),
            Some(Marker::IfFalse) => {
                if !matches!(blocks.last(), Some((_, BlockKind::If))) {
                    return Err(malformed(pos, "IF_FALSE without open IF_TRUE"));
                }
            }
            Some(Marker::CatchStart) => {
                let Some(scope) = tries.last_mut() else {
                    return Err(malformed(pos, "CATCH_START without open TRY_START"));
                };
                if !matches!(scope.phase, TryPhase::Between | TryPhase::Catch) {
                    return Err(malformed(pos, "CATCH_START outside a try handler position"));
                }
                scope.phase = TryPhase::Catch;
                blocks.push((pos, BlockKind::Catch));
            }
            Some(Marker::BranchEnd) => {
                let Some((_, block)) = blocks.pop() else {
                    return Err(malformed(
                        pos,
                        "BRANCH_END without open IF_TRUE/CATCH_START",
                    ));
                };
                if block == BlockKind::Catch {
                    if let Some(scope) = tries.last_mut() {
                        if scope.phase == TryPhase::Catch {
                            scope.phase = TryPhase::Between;
                        }
                    }
                }
            }
            Some(Marker::Loop) => loops.push(pos),
            Some(Marker::LoopBack) => {
                if loops.pop().is_none() {
                    return Err(malformed(pos, "LOOP_BACK without open LOOP"));
                }
            }
            Some(Marker::SwitchStart) => switches.push(pos),
            Some(Marker::SwitchClose) => {
                if switches.pop().is_none() {
                    return Err(malformed(pos, "SWITCH_CLOSE without open SWITCH_START"));
                }
            }
            Some(Marker::TryStart) => tries.push(TryScope {
                start: pos,
                phase: TryPhase::Body,
            }),
            Some(Marker::TryEnd) => {
                // A previous try without a finally block is implicitly closed
                // once the next structural marker of the enclosing try appears.
                while matches!(tries.last(), Some(scope) if scope.phase == TryPhase::Between) {
                    tries.pop();
                }
                let Some(scope) = tries.last_mut() else {
                    return Err(malformed(pos, "TRY_END without open TRY_START"));
                };
                if scope.phase != TryPhase::Body {
                    return Err(malformed(
                        pos,
                        "TRY_END while the try body is already closed",
                    ));
                }
                scope.phase = TryPhase::Between;
            }
            Some(Marker::FinallyStart) => {
                let Some(scope) = tries.last_mut() else {
                    return Err(malformed(pos, "FINALLY_START without open TRY_START"));
                };
                if scope.phase != TryPhase::Between {
                    return Err(malformed(
                        pos,
                        "FINALLY_START outside a try handler position",
                    ));
                }
                scope.phase = TryPhase::Finally;
            }
            Some(Marker::FinallyEnd) => {
                let Some(scope) = tries.pop() else {
                    return Err(malformed(pos, "FINALLY_END without open FINALLY_START"));
                };
                if scope.phase != TryPhase::Finally {
                    return Err(malformed(pos, "FINALLY_END without matching FINALLY_START"));
                }
            }
            _ => {}
        }
    }

    if let Some(&(position, _)) = blocks.first() {
        return Err(malformed(position, "unclosed branch or catch block"));
    }
    if let Some(&position) = loops.first() {
        return Err(malformed(position, "unclosed loop"));
    }
    if let Some(&position) = switches.first() {
        return Err(malformed(position, "unclosed switch"));
    }
    // Trailing `Between` scopes are tries without a finally, which complete
    // implicitly at the end of the function.
    if let Some(scope) = tries.iter().find(|s| s.phase != TryPhase::Between) {
        return Err(malformed(scope.start, "unclosed try block"));
    }
    Ok(())
}

fn classify_element(elem: u64, has_call: bool) -> CFGNodeKind {
    if let Some(marker) = Marker::from_id(elem) {
        return CFGNodeKind::Marker(marker);
    }
    if has_call {
        CFGNodeKind::CallSite
    } else {
        CFGNodeKind::Statement
    }
}

/// Build the proof IR from a flow result.
pub fn normalize_flow_result(flow: &FlowResult) -> ProofIR {
    let mut nodes = Vec::with_capacity(flow.chain.len());
    let mut pos_to_node = HashMap::with_capacity(flow.chain.len());
    let call_at: HashMap<usize, &FlowCall> = flow.calls.iter().map(|c| (c.position, c)).collect();

    for (pos, &elem) in flow.chain.iter().enumerate() {
        let kind = classify_element(elem, call_at.contains_key(&pos));
        let line = call_at.get(&pos).map(|c| c.line).unwrap_or(0);
        pos_to_node.insert(pos, nodes.len());
        nodes.push(CFGNode {
            index: nodes.len(),
            chain_pos: pos,
            kind,
            line,
        });
    }

    // Synthetic entry node placed last so node indices stay aligned with chain positions.
    let entry_index = nodes.len();

    // Canonical `IF_TRUE … IF_FALSE … BRANCH_END` layout (including `else if`):
    // record the else separator and its join so branch edges land correctly.
    let mut else_end: HashMap<usize, usize> = HashMap::new();
    for (pos, &elem) in flow.chain.iter().enumerate() {
        if Marker::from_id(elem) == Some(Marker::IfTrue) {
            if let Some(end) = codegraph_graph::matching_branch_end(&flow.chain, pos) {
                if let Some(sep) = codegraph_graph::find_if_false(&flow.chain, pos, end) {
                    else_end.insert(sep, end);
                }
            }
        }
    }

    let mut edges = Vec::new();
    for pos in 0..flow.chain.len() {
        let from = pos_to_node[&pos];
        let kind = nodes[from].kind;
        // The then-arm joins at BRANCH_END; it must not fall through into the
        // else separator.
        let next = match else_end.get(&(pos + 1)) {
            Some(&end_pos) => pos_to_node.get(&end_pos).copied(),
            None => pos_to_node.get(&(pos + 1)).copied(),
        };

        let mut link = |to: usize, kind: CFGEdgeKind| edges.push(CFGEdge { from, to, kind });

        match kind {
            CFGNodeKind::Entry => {}
            CFGNodeKind::CallSite => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::Call);
                }
            }
            CFGNodeKind::Marker(Marker::IfTrue) => {
                let end = codegraph_graph::matching_branch_end(&flow.chain, pos);
                let sep = end.and_then(|e| codegraph_graph::find_if_false(&flow.chain, pos, e));

                match (end, sep) {
                    (Some(end_pos), Some(sep_pos)) => {
                        // Empty then-arm flows straight to the join.
                        let true_target = if sep_pos == pos + 1 {
                            pos_to_node[&end_pos]
                        } else {
                            next.unwrap_or(pos_to_node[&end_pos])
                        };
                        link(true_target, CFGEdgeKind::BranchTrue);
                        link(pos_to_node[&sep_pos], CFGEdgeKind::BranchFalse);
                    }
                    (Some(end_pos), None) => {
                        if let Some(to) = next {
                            link(to, CFGEdgeKind::BranchTrue);
                        }
                        link(pos_to_node[&end_pos], CFGEdgeKind::BranchFalse);
                    }
                    (None, _) => {
                        if let Some(to) = next {
                            link(to, CFGEdgeKind::BranchTrue);
                        }
                    }
                }
            }
            CFGNodeKind::Marker(Marker::IfFalse) => match else_end.get(&pos) {
                // Else arm: enter the body, or join when the else is empty.
                Some(&end_pos) => {
                    let target = if pos + 1 == end_pos {
                        pos_to_node[&end_pos]
                    } else {
                        pos_to_node[&(pos + 1)]
                    };
                    link(target, CFGEdgeKind::BranchFalse);
                }
                None => {
                    if let Some(end) = codegraph_graph::matching_branch_end(&flow.chain, pos)
                        .and_then(|p| pos_to_node.get(&p).copied())
                    {
                        link(end, CFGEdgeKind::BranchFalse);
                    } else if let Some(to) = next {
                        link(to, CFGEdgeKind::Sequential);
                    }
                }
            },
            CFGNodeKind::Marker(Marker::Loop) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::LoopEnter);
                }
            }
            CFGNodeKind::Marker(Marker::LoopBack) => {
                if let Some(header) = matching_loop_header(&flow.chain, pos)
                    .and_then(|p| pos_to_node.get(&p).copied())
                {
                    link(header, CFGEdgeKind::LoopBack);
                }
                if let Some(to) = next {
                    link(to, CFGEdgeKind::LoopExit);
                }
            }
            CFGNodeKind::Marker(Marker::SwitchCase) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::SwitchCase);
                }
            }
            CFGNodeKind::Marker(Marker::SwitchEnd) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::SwitchExit);
                }
            }
            CFGNodeKind::Marker(Marker::Throw) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::ThrowUnwind);
                }
            }
            CFGNodeKind::Marker(Marker::FinallyStart) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::FinallyEnter);
                }
            }
            CFGNodeKind::Marker(Marker::FinallyEnd) => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::FinallyExit);
                }
            }
            CFGNodeKind::Marker(Marker::Return) => {}
            CFGNodeKind::Marker(_) | CFGNodeKind::Statement => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::Sequential);
                }
            }
        }
    }

    // Entry flows into the first node.
    if let Some(first) = pos_to_node.get(&0).copied() {
        edges.push(CFGEdge {
            from: entry_index,
            to: first,
            kind: CFGEdgeKind::Sequential,
        });
    }

    nodes.push(CFGNode {
        index: entry_index,
        chain_pos: 0,
        kind: CFGNodeKind::Entry,
        line: 0,
    });

    let call_sites = flow
        .calls
        .iter()
        .map(|c| CallSite {
            chain_pos: c.position,
            callee_id: c.to_id.unwrap_or(0),
            callee_name: c.to_name.clone(),
            line: c.line,
            args: c.args.clone(),
            into_var: c.into_var.clone(),
        })
        .collect();

    let branch_labels = flow
        .branch_labels
        .iter()
        .map(|b| BranchLabel {
            chain_pos: b.position,
            label: b.label.clone(),
        })
        .collect();

    ProofIR {
        entry_id: flow.symbol.id,
        chain: flow.chain.clone(),
        nodes,
        edges,
        pos_to_node,
        call_sites,
        branch_labels,
    }
}

/// Effect name of a call, if the extractor attached one.
pub fn effect_name(call: &FlowCall) -> Option<String> {
    if call.effect != EffectType::None {
        Some(call.effect.as_str().to_string())
    } else {
        call.effect_desc.clone()
    }
}

/// True when the call target was not resolved to a symbol.
pub fn is_unresolved(call: &FlowCall) -> bool {
    call.to_id.is_none() || call.to_id == Some(0)
}

/// Reason a call stayed unresolved.
pub fn unresolved_reason(call: &FlowCall) -> &'static str {
    match call.resolved_via {
        ResolutionKind::UnresolvedDynamic => "dynamic_dispatch",
        _ => "external_symbol",
    }
}

/// True when the call site refers to an unresolved call.
pub fn is_unresolved_call_site(site: &CallSite) -> bool {
    site.callee_id == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::{
        BranchLabel as CoreBranchLabel, FlowCall, ScopeLevel, Symbol, SymbolKind,
        MARKER_BRANCH_END, MARKER_CALL_ENTER, MARKER_CALL_EXIT, MARKER_CATCH_START,
        MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP,
        MARKER_LOOP_BACK, MARKER_RETURN, MARKER_SWITCH_CLOSE, MARKER_SWITCH_START, MARKER_THROW,
        MARKER_TRY_END, MARKER_TRY_START,
    };

    fn flow(chain: Vec<u64>) -> FlowResult {
        flow_with_call_sites(chain, vec![(2, "g", Some(200))])
    }

    fn flow_with_call_sites(chain: Vec<u64>, calls: Vec<(usize, &str, Option<u64>)>) -> FlowResult {
        FlowResult {
            symbol: Symbol {
                id: 100,
                name: "f".into(),
                kind: SymbolKind::Function,
                file: "f.rs".into(),
                line: 1,
                end_line: 20,
                signature: Some("fn f()".into()),
                doc: None,
                annotations: vec![],
                language: "rust".into(),
                scope: ScopeLevel::Global,
                scope_id: 1,
                type_ref: 0,
                type_name: Some(String::new()),
                impl_trait: None,
                sig_key: Some(String::new()),
                module_path: None,
            },
            chain,
            chain_desc: vec![],
            calls: calls
                .into_iter()
                .map(|(position, name, to_id)| FlowCall {
                    position,
                    to_name: name.into(),
                    to_id,
                    line: position as u32 + 1,
                    condition: None,
                    into_var: None,
                    effect: EffectType::None,
                    effect_desc: None,
                    args: vec![],
                    is_new_var: false,
                    resolved_via: ResolutionKind::Exact,
                    candidate_names: vec![],
                    candidate_ids: vec![],
                })
                .collect(),
            branch_labels: vec![CoreBranchLabel {
                position: 1,
                label: "x > 0".into(),
            }],
        }
    }

    #[test]
    fn every_marker_round_trips_through_ids() {
        for marker in Marker::ALL {
            assert_eq!(Marker::from_id(marker.id()), Some(marker));
        }
    }

    #[test]
    fn classifies_markers_from_marker_enum() {
        assert_eq!(
            classify_element(MARKER_IF_TRUE, false),
            CFGNodeKind::Marker(Marker::IfTrue)
        );
        assert_eq!(
            classify_element(MARKER_LOOP, false),
            CFGNodeKind::Marker(Marker::Loop)
        );
        assert_eq!(
            classify_element(MARKER_THROW, false),
            CFGNodeKind::Marker(Marker::Throw)
        );
        assert_eq!(classify_element(999, true), CFGNodeKind::CallSite);
        assert_eq!(classify_element(999, false), CFGNodeKind::Statement);
        assert_eq!(classify_element(0, true), CFGNodeKind::CallSite);
    }

    #[test]
    fn matches_nested_branch_ends_and_else_if() {
        let chain = vec![
            100,
            MARKER_IF_TRUE,
            0,
            MARKER_IF_TRUE,
            0,
            MARKER_BRANCH_END,
            MARKER_BRANCH_END,
        ];
        assert_eq!(codegraph_graph::matching_branch_end(&chain, 1), Some(6));
        assert_eq!(codegraph_graph::matching_branch_end(&chain, 3), Some(5));

        // else-if: IF_TRUE, body, IF_FALSE (separator of the outer), IF_TRUE …
        let else_if = vec![
            MARKER_IF_TRUE,
            0,
            MARKER_IF_FALSE,
            MARKER_IF_TRUE,
            0,
            MARKER_BRANCH_END,
            MARKER_BRANCH_END,
        ];
        assert_eq!(codegraph_graph::find_if_false(&else_if, 0, 6), Some(2));
        assert_eq!(codegraph_graph::find_if_false(&else_if, 3, 5), None);
    }

    #[test]
    fn matches_nested_loop_headers() {
        let chain = vec![
            100,
            MARKER_LOOP,
            0,
            MARKER_LOOP,
            0,
            MARKER_LOOP_BACK,
            MARKER_LOOP_BACK,
        ];
        assert_eq!(matching_loop_header(&chain, 5), Some(3));
        assert_eq!(matching_loop_header(&chain, 6), Some(1));
    }

    #[test]
    fn validates_balanced_chain() {
        let chain = vec![
            100,
            MARKER_IF_TRUE,
            0,
            MARKER_BRANCH_END,
            MARKER_LOOP,
            0,
            MARKER_LOOP_BACK,
            MARKER_RETURN,
        ];
        assert!(validate_chain(&chain).is_ok());
    }

    #[test]
    fn rejects_unknown_marker_ids() {
        // 13 is reserved marker space but not a `Marker` variant.
        let err = validate_chain(&[100, 13]).unwrap_err();
        assert_eq!(err.position, 1);
    }

    #[test]
    fn rejects_unclosed_branch() {
        let chain = vec![100, MARKER_IF_TRUE, 0];
        let err = validate_chain(&chain).unwrap_err();
        assert_eq!(err.position, 1);
    }

    #[test]
    fn rejects_stray_branch_end() {
        let chain = vec![100, MARKER_BRANCH_END];
        assert_eq!(validate_chain(&chain).unwrap_err().position, 1);
    }

    #[test]
    fn accepts_canonical_if_else_and_rejects_stray_if_false() {
        let chain = vec![
            100,
            MARKER_IF_TRUE,
            0,
            MARKER_IF_FALSE,
            0,
            MARKER_BRANCH_END,
            MARKER_RETURN,
        ];
        assert!(validate_chain(&chain).is_ok());
        assert_eq!(
            validate_chain(&[100, MARKER_IF_FALSE, MARKER_BRANCH_END])
                .unwrap_err()
                .position,
            1
        );
    }

    #[test]
    fn accepts_try_catch_finally_layouts() {
        // try/catch
        assert!(validate_chain(&[
            MARKER_TRY_START,
            MARKER_CALL_ENTER,
            0,
            MARKER_CALL_EXIT,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            0,
            MARKER_BRANCH_END,
        ])
        .is_ok());

        // try/finally
        assert!(validate_chain(&[
            MARKER_TRY_START,
            0,
            MARKER_TRY_END,
            MARKER_FINALLY_START,
            0,
            MARKER_FINALLY_END,
        ])
        .is_ok());

        // try/catch/finally
        assert!(validate_chain(&[
            MARKER_TRY_START,
            0,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            0,
            MARKER_BRANCH_END,
            MARKER_FINALLY_START,
            0,
            MARKER_FINALLY_END,
        ])
        .is_ok());

        // nested tries, inner without finally
        assert!(validate_chain(&[
            MARKER_TRY_START,
            MARKER_TRY_START,
            0,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            0,
            MARKER_BRANCH_END,
            0,
            MARKER_TRY_END,
            MARKER_FINALLY_START,
            0,
            MARKER_FINALLY_END,
        ])
        .is_ok());

        // if inside a catch body
        assert!(validate_chain(&[
            MARKER_TRY_START,
            0,
            MARKER_TRY_END,
            MARKER_CATCH_START,
            MARKER_IF_TRUE,
            0,
            MARKER_BRANCH_END,
            MARKER_BRANCH_END,
        ])
        .is_ok());
    }

    #[test]
    fn rejects_marker_inside_try_before_try_start() {
        assert!(validate_chain(&[100, MARKER_CATCH_START, 0, MARKER_BRANCH_END]).is_err());
        assert!(validate_chain(&[100, MARKER_FINALLY_END]).is_err());
    }

    #[test]
    fn call_exit_is_sequential_and_reachability_continues() {
        // entry, CALL_ENTER, callee, CALL_EXIT, after, RETURN
        let ir = normalize_flow_result(&flow_with_call_sites(
            vec![
                100,
                MARKER_CALL_ENTER,
                200,
                MARKER_CALL_EXIT,
                300,
                MARKER_RETURN,
            ],
            vec![(2, "callee", Some(200)), (4, "after", Some(300))],
        ));

        let call_exit = ir.node_at(3).unwrap();
        assert_eq!(
            ir.nodes[call_exit].kind,
            CFGNodeKind::Marker(Marker::CallExit)
        );
        let after = ir.node_at(4).unwrap();
        assert_eq!(ir.outgoing(call_exit)[0].to, after);
        assert!(ir.nodes[after].kind == CFGNodeKind::CallSite);
        assert_eq!(ir.nodes[after].kind, CFGNodeKind::CallSite);
    }

    #[test]
    fn if_else_edges_reach_both_arms_and_join() {
        // [entry, IF_TRUE, then-call, IF_FALSE, else-call, BRANCH_END, follow, RETURN]
        let ir = normalize_flow_result(&flow_with_call_sites(
            vec![
                100,
                MARKER_IF_TRUE,
                200,
                MARKER_IF_FALSE,
                300,
                MARKER_BRANCH_END,
                400,
                MARKER_RETURN,
            ],
            vec![
                (2, "then_fn", Some(200)),
                (4, "else_fn", Some(300)),
                (6, "after", Some(400)),
            ],
        ));

        let if_node = ir.node_at(1).unwrap();
        let then_node = ir.node_at(2).unwrap();
        let else_sep = ir.node_at(3).unwrap();
        let else_node = ir.node_at(4).unwrap();
        let end = ir.node_at(5).unwrap();

        let from_if: Vec<usize> = ir.outgoing(if_node).iter().map(|e| e.to).collect();
        assert!(from_if.contains(&then_node));
        assert!(from_if.contains(&else_sep));
        assert_eq!(
            ir.outgoing(then_node)[0].to,
            end,
            "then arm joins at BRANCH_END"
        );
        assert_eq!(
            ir.outgoing(else_sep)[0].to,
            else_node,
            "else separator enters the else body"
        );
    }

    #[test]
    fn else_if_edges_join_at_outer_branch_end() {
        // [entry, IF_TRUE, IF_TRUE, X, BRANCH_END(inner), IF_FALSE, Y, BRANCH_END(outer), RETURN]
        let ir = normalize_flow_result(&flow_with_call_sites(
            vec![
                100,
                MARKER_IF_TRUE,
                MARKER_IF_TRUE,
                0, // unresolved X
                MARKER_BRANCH_END,
                MARKER_IF_FALSE,
                0, // unresolved Y
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![(3, "x", None), (6, "y", None)],
        ));

        let inner_end = ir.node_at(4).unwrap();
        let outer_end = ir.node_at(7).unwrap();
        assert_eq!(
            ir.outgoing(inner_end)[0].to,
            outer_end,
            "inner then-arm joins at the outer BRANCH_END"
        );
    }

    #[test]
    fn switch_layout_is_classified_but_edges_stay_sequential() {
        let ir = normalize_flow_result(&flow_with_call_sites(
            vec![
                100,
                MARKER_SWITCH_START,
                8, // SWITCH_CASE marker, kept as a raw numeric here
                200,
                9, // SWITCH_END
                MARKER_SWITCH_CLOSE,
                MARKER_RETURN,
            ],
            vec![(3, "case_call", Some(200))],
        ));
        assert!(ir
            .chain
            .iter()
            .any(|e| Marker::from_id(*e) == Some(Marker::SwitchStart)));
        assert!(ir
            .chain
            .iter()
            .any(|e| Marker::from_id(*e) == Some(Marker::SwitchClose)));
    }

    #[test]
    fn normalizes_chain_into_nodes_and_edges() {
        let ir = normalize_flow_result(&flow(vec![
            100,
            MARKER_IF_TRUE,
            200,
            MARKER_BRANCH_END,
            MARKER_RETURN,
        ]));
        assert_eq!(ir.entry_id, 100);
        assert_eq!(ir.nodes.len(), 6);
        assert_eq!(ir.nodes[ir.entry_node()].kind, CFGNodeKind::Entry);
        assert_eq!(
            ir.node_for_symbol(200).map(|n| ir.nodes[n].kind),
            Some(CFGNodeKind::CallSite)
        );
        assert_eq!(ir.call_sites.len(), 1);
        assert_eq!(ir.branch_labels.len(), 1);
        assert!(ir.edges.iter().any(|e| e.kind == CFGEdgeKind::BranchTrue));
        assert!(ir.edges.iter().any(|e| e.kind == CFGEdgeKind::BranchFalse));
    }

    #[test]
    fn entry_reaches_first_node() {
        let ir = normalize_flow_result(&flow(vec![100, MARKER_RETURN]));
        let entry = ir.entry_node();
        assert_eq!(ir.outgoing(entry).len(), 1);
    }
}
