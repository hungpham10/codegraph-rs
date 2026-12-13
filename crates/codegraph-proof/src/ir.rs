//! Proof IR: normalized control-flow graph built from `FlowResult` chains.

use codegraph_core::{
    EffectType, FlowCall, FlowResult, ResolutionKind, SymbolId, MARKER_BRANCH_END,
    MARKER_CALL_ENTER, MARKER_CALL_EXIT, MARKER_CATCH_START, MARKER_FINALLY_END,
    MARKER_FINALLY_START, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK,
    MARKER_RETURN, MARKER_SWITCH_CASE, MARKER_SWITCH_END, MARKER_THROW, MARKER_TRY_END,
    MARKER_TRY_START,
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

/// Why a proof result is `unknown` rather than `proved` or `refuted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl IncompletenessReason {
    pub fn description(self) -> &'static str {
        match self {
            Self::StateCap => "state budget exhausted",
            Self::StepCap => "step budget exhausted",
            Self::DepthCap => "depth limit reached",
            Self::LoopCap => "loop iteration cap reached",
            Self::EnvironmentModel => "verdict depends on an environment model assumption",
        }
    }
}

/// Control-flow graph node kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CFGNodeKind {
    Entry,
    Call,
    Return,
    BranchIfTrue,
    BranchIfFalse,
    BranchEnd,
    LoopHeader,
    LoopBack,
    SwitchCase,
    SwitchEnd,
    Throw,
    TryStart,
    TryEnd,
    CatchStart,
    FinallyStart,
    FinallyEnd,
    Statement,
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
    pub fn node_for_symbol(&self, symbol: SymbolId) -> Option<usize> {
        self.call_sites
            .iter()
            .find(|c| c.callee_id == symbol)
            .and_then(|c| self.node_at(c.chain_pos))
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

fn classify_marker(elem: u64) -> Option<CFGNodeKind> {
    Some(match elem {
        MARKER_IF_TRUE => CFGNodeKind::BranchIfTrue,
        MARKER_IF_FALSE => CFGNodeKind::BranchIfFalse,
        MARKER_BRANCH_END => CFGNodeKind::BranchEnd,
        MARKER_LOOP => CFGNodeKind::LoopHeader,
        MARKER_LOOP_BACK => CFGNodeKind::LoopBack,
        MARKER_SWITCH_CASE => CFGNodeKind::SwitchCase,
        MARKER_SWITCH_END => CFGNodeKind::SwitchEnd,
        MARKER_THROW => CFGNodeKind::Throw,
        MARKER_RETURN => CFGNodeKind::Return,
        MARKER_TRY_START => CFGNodeKind::TryStart,
        MARKER_TRY_END => CFGNodeKind::TryEnd,
        MARKER_CATCH_START => CFGNodeKind::CatchStart,
        MARKER_FINALLY_START => CFGNodeKind::FinallyStart,
        MARKER_FINALLY_END => CFGNodeKind::FinallyEnd,
        MARKER_CALL_ENTER => CFGNodeKind::Call,
        MARKER_CALL_EXIT => CFGNodeKind::Return,
        _ => return None,
    })
}

/// Position of the `BRANCH_END` that closes the branch opened at `pos`.
///
/// The extractor emits `IF_TRUE … IF_FALSE … BRANCH_END` for if/else and
/// `IF_TRUE … BRANCH_END` when there is no else. `IF_FALSE` is the else
/// separator of the enclosing `IF_TRUE`, not a new nested branch.
fn matching_branch_end(chain: &[u64], pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &elem) in chain.iter().enumerate().skip(pos + 1) {
        match elem {
            MARKER_IF_TRUE => depth += 1,
            MARKER_IF_FALSE if depth == 0 => {}
            MARKER_IF_FALSE => depth += 1,
            MARKER_BRANCH_END if depth == 0 => return Some(i),
            MARKER_BRANCH_END => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Else separator of the `IF_TRUE` at `pos`: the depth-0 `IF_FALSE` before its
/// matching `BRANCH_END`.
fn if_else_separator(chain: &[u64], pos: usize, end: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &elem) in chain.iter().enumerate().take(end).skip(pos + 1) {
        match elem {
            MARKER_IF_TRUE => depth += 1,
            MARKER_IF_FALSE if depth == 0 => return Some(i),
            MARKER_IF_FALSE => depth += 1,
            _ => {}
        }
    }
    None
}

/// Position of the `LOOP` that the `LOOP_BACK` at `pos` returns to.
fn matching_loop_header(chain: &[u64], pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..pos).rev() {
        match chain[i] {
            MARKER_LOOP_BACK => depth += 1,
            MARKER_LOOP if depth == 0 => return Some(i),
            MARKER_LOOP => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Validate marker nesting: branch pairs, loop pairs, and try blocks.
pub fn validate_chain(chain: &[u64]) -> Result<(), MalformedChain> {
    let mut branches = Vec::new();
    let mut loops = Vec::new();
    let mut tries = Vec::new();

    for (pos, &elem) in chain.iter().enumerate() {
        match elem {
            MARKER_IF_TRUE => branches.push(pos),
            MARKER_IF_FALSE => {
                // Else separator: must belong to an open `IF_TRUE`.
                if branches.is_empty() {
                    return Err(MalformedChain {
                        position: pos,
                        message: "IF_FALSE without open IF_TRUE".into(),
                    });
                }
            }
            MARKER_BRANCH_END => {
                if branches.pop().is_none() {
                    return Err(MalformedChain {
                        position: pos,
                        message: "BRANCH_END without open IF_TRUE".into(),
                    });
                }
            }
            MARKER_LOOP => loops.push(pos),
            MARKER_LOOP_BACK => {
                if loops.pop().is_none() {
                    return Err(MalformedChain {
                        position: pos,
                        message: "LOOP_BACK without open LOOP".into(),
                    });
                }
            }
            MARKER_TRY_START => tries.push(pos),
            MARKER_TRY_END => {
                if tries.pop().is_none() {
                    return Err(MalformedChain {
                        position: pos,
                        message: "TRY_END without open TRY_START".into(),
                    });
                }
            }
            MARKER_CATCH_START | MARKER_FINALLY_START | MARKER_FINALLY_END if tries.is_empty() => {
                return Err(MalformedChain {
                    position: pos,
                    message: "catch/finally marker outside a try block".into(),
                });
            }
            _ => {}
        }
    }

    if let Some(position) = branches.first().copied() {
        return Err(MalformedChain {
            position,
            message: "unclosed branch".into(),
        });
    }
    if let Some(position) = loops.first().copied() {
        return Err(MalformedChain {
            position,
            message: "unclosed loop".into(),
        });
    }
    if let Some(position) = tries.first().copied() {
        return Err(MalformedChain {
            position,
            message: "unclosed try block".into(),
        });
    }
    Ok(())
}

/// Build the proof IR from a flow result.
pub fn normalize_flow_result(flow: &FlowResult) -> ProofIR {
    let mut nodes = Vec::with_capacity(flow.chain.len());
    let mut pos_to_node = HashMap::with_capacity(flow.chain.len());
    let call_at: HashMap<usize, &FlowCall> = flow.calls.iter().map(|c| (c.position, c)).collect();

    for (pos, &elem) in flow.chain.iter().enumerate() {
        let kind = classify_marker(elem).unwrap_or(if elem >= 100 {
            CFGNodeKind::Call
        } else {
            CFGNodeKind::Statement
        });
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

    // Canonical `IF_TRUE … IF_FALSE … BRANCH_END` layout: record the else
    // separator and end so branch edges can join correctly.
    let mut else_end: HashMap<usize, usize> = HashMap::new();
    for (pos, &elem) in flow.chain.iter().enumerate() {
        if elem == MARKER_IF_TRUE {
            if let Some(end) = matching_branch_end(&flow.chain, pos) {
                if let Some(sep) = if_else_separator(&flow.chain, pos, end) {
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
            CFGNodeKind::BranchIfTrue => {
                let end = matching_branch_end(&flow.chain, pos);
                let sep = end.and_then(|e| if_else_separator(&flow.chain, pos, e));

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
            CFGNodeKind::BranchIfFalse => {
                match else_end.get(&pos) {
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
                        if let Some(end) = matching_branch_end(&flow.chain, pos)
                            .and_then(|p| pos_to_node.get(&p).copied())
                        {
                            link(end, CFGEdgeKind::BranchFalse);
                        }
                    }
                }
            }
            CFGNodeKind::LoopHeader => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::LoopEnter);
                }
            }
            CFGNodeKind::LoopBack => {
                if let Some(header) = matching_loop_header(&flow.chain, pos)
                    .and_then(|p| pos_to_node.get(&p).copied())
                {
                    link(header, CFGEdgeKind::LoopBack);
                }
                if let Some(to) = next {
                    link(to, CFGEdgeKind::LoopExit);
                }
            }
            CFGNodeKind::SwitchCase => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::SwitchCase);
                }
            }
            CFGNodeKind::SwitchEnd => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::SwitchExit);
                }
            }
            CFGNodeKind::Throw => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::ThrowUnwind);
                }
            }
            CFGNodeKind::FinallyStart => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::FinallyEnter);
                }
            }
            CFGNodeKind::FinallyEnd => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::FinallyExit);
                }
            }
            CFGNodeKind::Call => {
                if let Some(to) = next {
                    link(to, CFGEdgeKind::Call);
                }
            }
            CFGNodeKind::Return => {}
            _ => {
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
    fn classifies_markers() {
        assert_eq!(
            classify_marker(MARKER_IF_TRUE),
            Some(CFGNodeKind::BranchIfTrue)
        );
        assert_eq!(classify_marker(MARKER_LOOP), Some(CFGNodeKind::LoopHeader));
        assert_eq!(classify_marker(MARKER_THROW), Some(CFGNodeKind::Throw));
        assert_eq!(classify_marker(999), None);
    }

    #[test]
    fn matches_nested_branch_ends() {
        let chain = vec![
            100,
            MARKER_IF_TRUE,
            0,
            MARKER_IF_TRUE,
            0,
            MARKER_BRANCH_END,
            MARKER_BRANCH_END,
        ];
        assert_eq!(matching_branch_end(&chain, 1), Some(6));
        assert_eq!(matching_branch_end(&chain, 3), Some(5));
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
            Some(CFGNodeKind::Call)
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
