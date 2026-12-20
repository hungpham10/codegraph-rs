//! Structural spec coverage: which control-flow positions require spec
//! declarations.
//!
//! The symbolic executor looks up branch/loop conditions and loop invariants
//! by chain position. This module computes the same required positions from
//! the chain alone, so a spec can be checked for completeness and the proof
//! output can report which requirements are satisfied.

use crate::ir::ProofIR;
use crate::spec::Spec;
use crate::vc::{SpecGap, SpecRequirement};
use codegraph_core::Marker;

/// Source label recorded for a chain position, when available.
pub fn label_at(ir: &ProofIR, chain_pos: usize) -> Option<&str> {
    ir.label_at(chain_pos)
}

/// The kind of a required position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequirementKind {
    /// Needs a `branch_conditions` entry (`IF_TRUE`).
    Branch,
    /// Needs a `branch_conditions` entry (`SWITCH_CASE`).
    SwitchCase,
    /// Needs a `loop_conditions` entry (`LOOP` with a matching `LOOP_BACK`).
    Loop,
    /// Needs a `loops` entry (`LOOP` with a matching `LOOP_BACK`).
    LoopInvariant,
}

impl RequirementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::SwitchCase => "switch_case",
            Self::Loop => "loop",
            Self::LoopInvariant => "loop_invariant",
        }
    }
}

/// One required control-flow position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    pub kind: RequirementKind,
    pub at: u32,
    /// Source trigger text (e.g. `x > 0`) when recorded.
    pub label: String,
}

/// Whether the spec declares the required entry for `req`.
pub fn is_satisfied(req: &Requirement, spec: &Spec) -> bool {
    match req.kind {
        RequirementKind::Branch | RequirementKind::SwitchCase => {
            spec.branch_conditions.iter().any(|l| l.at == req.at)
        }
        RequirementKind::Loop => spec.loop_conditions.iter().any(|l| l.at == req.at),
        RequirementKind::LoopInvariant => spec.loops.iter().any(|inv| inv.at == req.at),
    }
}

/// Required positions in chain order.
pub fn required_requirements(ir: &ProofIR) -> Vec<Requirement> {
    let mut out = Vec::new();
    for pos in 0..ir.chain.len() {
        let Some(node) = ir.node_at(pos) else {
            continue;
        };
        match ir.nodes[node].kind.marker() {
            Some(Marker::IfTrue) => out.push(Requirement {
                kind: RequirementKind::Branch,
                at: pos as u32,
                label: label_at(ir, pos).unwrap_or("").to_string(),
            }),
            Some(Marker::SwitchCase) => out.push(Requirement {
                kind: RequirementKind::SwitchCase,
                at: pos as u32,
                label: label_at(ir, pos).unwrap_or("").to_string(),
            }),
            Some(Marker::Loop) if codegraph_graph::matching_loop_back(&ir.chain, pos).is_some() => {
                out.push(Requirement {
                    kind: RequirementKind::Loop,
                    at: pos as u32,
                    label: label_at(ir, pos).unwrap_or("").to_string(),
                });
                out.push(Requirement {
                    kind: RequirementKind::LoopInvariant,
                    at: pos as u32,
                    label: label_at(ir, pos).unwrap_or("").to_string(),
                });
            }
            _ => {}
        }
    }
    out
}

/// Build the coverage report for a spec against an IR.
pub fn coverage(ir: &ProofIR, spec: &Spec) -> Vec<SpecRequirement> {
    required_requirements(ir)
        .into_iter()
        .map(|req| {
            let satisfied = is_satisfied(&req, spec);
            SpecRequirement {
                kind: req.kind.as_str().to_string(),
                at: req.at,
                label: req.label,
                satisfied,
            }
        })
        .collect()
}

/// Missing requirements, in chain order.
pub fn check_coverage(ir: &ProofIR, spec: &Spec) -> Vec<SpecGap> {
    required_requirements(ir)
        .into_iter()
        .filter(|req| !is_satisfied(req, spec))
        .map(|req| SpecGap {
            kind: req.kind.as_str().to_string(),
            at: req.at,
            label: req.label,
            reason: match req.kind {
                RequirementKind::Branch => "missing branch condition",
                RequirementKind::SwitchCase => "missing switch case condition",
                RequirementKind::Loop => "missing loop condition",
                RequirementKind::LoopInvariant => "missing loop invariant",
            }
            .to_string(),
        })
        .collect()
}
