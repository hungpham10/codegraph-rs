//! Region-aware symbolic executor.
//!
//! Walks the chain structurally: branches split and join, loops emit invariant
//! obligations once (never unrolled), switches route on spec-supplied case
//! predicates, and exceptions are derived from `build_regions` plus the
//! extractor's `throw`/`catch` labels. Calls use explicit summaries.
//!
//! No solver runs here: every obligation is returned `Unknown` with
//! `SolverUnavailable` or a specific unsupported reason. `ProofChecker`
//! attaches the Phase 6 solver and replaces those outcomes.

use crate::coverage::coverage;
use crate::ir::{CFGNodeKind, IncompletenessReason, ProofIR};
use crate::spec::{Expr, Sort, Spec};
use crate::vc::{
    SpecProof, UnsupportedFeature, VcKind, VcNodeRef, VcOutcome, VerificationCondition,
};
use crate::{Assumption, CompletenessReport, ProofStatus};
use codegraph_core::Marker;
use codegraph_graph::{parse_catch_types, switch_layout, TryRegion};
use std::collections::{BTreeMap, BTreeSet};

/// Verify a spec against a proof IR.
pub fn verify(ir: &ProofIR, spec: &Spec) -> SpecProof {
    let labels: HashMapLabels = ir
        .branch_labels
        .iter()
        .map(|b| (b.chain_pos, b.label.clone()))
        .collect();
    let regions = codegraph_graph::build_regions(&ir.chain, &labels);

    let mut executor = Executor {
        ir,
        spec,
        regions,
        vcs: Vec::new(),
        outcomes: Vec::new(),
        unsupported: Vec::new(),
        summary_assumptions: Vec::new(),
        states_examined: 0,
        try_depth: 0,
        pending_throws: Vec::new(),
    };

    // Initialize state with function parameters as symbolic variables.
    let mut state = State::default();
    for param in &spec.params {
        state
            .env
            .insert(param.name.clone(), Expr::Var(param.name.clone()));
    }
    // Add preconditions as assumptions for the function body.
    for pre in &spec.pre {
        state.assumptions.push(pre.substitute_vars(&state.env));
    }
    // Record the declared entry contract. These are assumptions for the body,
    // not obligations to prove at the function entry.
    for pre in &spec.pre {
        let goal = pre.substitute_vars(&state.env);
        executor.emit(VcKind::PreCondition, goal, Vec::new(), VcNodeRef::at_pos(0));
    }

    let flow = executor.walk(0, ir.chain.len(), state);
    if let Flow::Throw(state, at) = flow {
        let at = executor.node_ref(at);
        executor.emit(VcKind::Uncaught, Expr::Bool(true), state.assumptions, at);
    }

    // Surface expression-level failures (unknown definitions, failed calculus)
    // as structural diagnostics even when no solver runs or no obligation reads
    // the affected subexpression.
    let mut explicit = Vec::new();
    for vc in &executor.vcs {
        if let Some(feature) = vc.goal.first_explicit_unsupported() {
            explicit.push((feature, vc.at));
        }
        for assumption in &vc.assumptions {
            if let Some(feature) = assumption.first_explicit_unsupported() {
                explicit.push((feature, vc.at));
            }
        }
    }
    for (feature, at) in explicit {
        executor.record(feature.reason, feature.description, at);
    }

    let mut reasons: Vec<IncompletenessReason> =
        executor.unsupported.iter().map(|u| u.reason).collect();
    reasons.sort();
    reasons.dedup();

    let mut assumptions = vec![Assumption {
        source: spec.source.clone(),
        description: "specification contract".into(),
        affects_proof: true,
    }];
    for (name, source) in executor.summary_assumptions {
        assumptions.push(Assumption {
            source,
            description: format!("call summary for {name}"),
            affects_proof: true,
        });
    }

    SpecProof {
        status: ProofStatus::Unknown,
        completeness: CompletenessReport {
            fully_explored: reasons.is_empty(),
            budget_exhausted: false,
            reasons,
            paths_examined: 1,
            states_examined: executor.states_examined,
        },
        vcs: executor.vcs,
        outcomes: executor.outcomes,
        unsupported: executor.unsupported,
        assumptions,
        coverage: coverage(ir, spec),
    }
}

type HashMapLabels = std::collections::HashMap<usize, String>;

#[derive(Debug, Clone, Default)]
struct State {
    env: BTreeMap<String, Expr>,
    assumptions: Vec<Expr>,
}

#[derive(Debug, Clone)]
enum Flow {
    Normal(State),
    Return(State),
    /// `break` targeting the innermost loop; carries the break position.
    Break(State, usize),
    Continue(State),
    Throw(State, usize),
}

impl Flow {
    fn state(&self) -> &State {
        match self {
            Flow::Normal(s) | Flow::Return(s) | Flow::Continue(s) => s,
            Flow::Break(s, _) | Flow::Throw(s, _) => s,
        }
    }
}

/// A modeled `may_throw` call whose exceptional edge must be routed through
/// the enclosing try region.
struct PendingThrow {
    /// `try_depth` of the enclosing try body; a try drains `depth + 1`.
    depth: usize,
    state: State,
    at: usize,
    throw_type: Option<String>,
}

struct Executor<'a> {
    ir: &'a ProofIR,
    spec: &'a Spec,
    regions: Vec<TryRegion>,
    vcs: Vec<VerificationCondition>,
    outcomes: Vec<VcOutcome>,
    unsupported: Vec<UnsupportedFeature>,
    summary_assumptions: Vec<(String, crate::AssumptionSource)>,
    states_examined: usize,
    /// Nesting depth of try bodies currently being walked.
    try_depth: usize,
    /// Exceptional edges from `may_throw` calls awaiting their enclosing try.
    pending_throws: Vec<PendingThrow>,
}

impl Executor<'_> {
    fn node_ref(&self, pos: usize) -> VcNodeRef {
        self.ir
            .node_at(pos)
            .map(|node| VcNodeRef::at(self.ir, node))
            .unwrap_or_else(|| VcNodeRef::at_pos(pos))
    }

    fn record(
        &mut self,
        reason: IncompletenessReason,
        description: impl Into<String>,
        at: VcNodeRef,
    ) {
        self.unsupported.push(UnsupportedFeature {
            reason,
            description: description.into(),
            at,
        });
    }

    fn walk(&mut self, start: usize, end: usize, mut state: State) -> Flow {
        let mut pos = start;
        while pos < end {
            self.states_examined += 1;
            let at = self.node_ref(pos);
            self.emit_assertions(pos, at, &state);

            let kind = self.ir.node_at(pos).map(|n| self.ir.nodes[n].kind);
            match kind {
                Some(CFGNodeKind::CallSite) => {
                    self.handle_call(pos, at, &mut state);
                    pos += 1;
                }
                Some(CFGNodeKind::Marker(marker)) => match marker {
                    Marker::Return => {
                        self.emit_postcondition(&state, at);
                        return Flow::Return(state);
                    }
                    Marker::IfTrue => {
                        let (next, flow) = self.handle_branch(pos, end, state);
                        match flow {
                            Flow::Normal(s) => {
                                state = s;
                                pos = next;
                            }
                            other => return other,
                        }
                    }
                    Marker::Loop => {
                        let (next, flow) = self.handle_loop(pos, end, state);
                        match flow {
                            Flow::Normal(s) => {
                                state = s;
                                pos = next;
                            }
                            other => return other,
                        }
                    }
                    Marker::SwitchStart => {
                        let (next, flow) = self.handle_switch(pos, end, state);
                        match flow {
                            Flow::Normal(s) => {
                                state = s;
                                pos = next;
                            }
                            other => return other,
                        }
                    }
                    Marker::TryStart => {
                        let (next, flow) = self.handle_try(pos, end, state);
                        match flow {
                            Flow::Normal(s) => {
                                state = s;
                                pos = next;
                            }
                            other => return other,
                        }
                    }
                    Marker::Throw => return Flow::Throw(state, pos),
                    Marker::Break => return Flow::Break(state, pos),
                    Marker::Continue => return Flow::Continue(state),
                    Marker::Go | Marker::Defer | Marker::Await => {
                        self.record(
                            IncompletenessReason::UnsupportedException,
                            format!("{} control flow is not modeled", marker.as_str()),
                            at,
                        );
                        pos += 1;
                    }
                    Marker::RecCall => {
                        self.record(
                            IncompletenessReason::MissingContract,
                            "recursive call has no contract",
                            at,
                        );
                        pos += 1;
                    }
                    // Sequential/no-op markers and markers handled by their
                    // enclosing construct.
                    Marker::IfFalse
                    | Marker::BranchEnd
                    | Marker::LoopBack
                    | Marker::SwitchCase
                    | Marker::SwitchEnd
                    | Marker::SwitchClose
                    | Marker::TryEnd
                    | Marker::CatchStart
                    | Marker::FinallyStart
                    | Marker::FinallyEnd
                    | Marker::CallEnter
                    | Marker::CallExit
                    | Marker::StmtEnd => pos += 1,
                },
                _ => pos += 1,
            }
        }
        Flow::Normal(state)
    }

    fn emit_assertions(&mut self, chain_pos: usize, at: VcNodeRef, state: &State) {
        let asserts: Vec<Expr> = self
            .spec
            .asserts
            .iter()
            .filter(|a| a.at as usize == chain_pos)
            .map(|a| a.expr.clone())
            .collect();
        for expr in asserts {
            let goal = expr.substitute_vars(&state.env);
            self.emit(VcKind::Assertion, goal, state.assumptions.clone(), at);
        }
    }

    fn emit_postcondition(&mut self, state: &State, at: VcNodeRef) {
        if self.spec.post.is_empty() {
            return;
        }
        let goals: Vec<Expr> = self
            .spec
            .post
            .iter()
            .map(|expr| expr.substitute_vars(&state.env))
            .collect();
        self.emit(
            VcKind::PostCondition,
            conjoin(goals),
            state.assumptions.clone(),
            at,
        );
    }

    fn handle_call(&mut self, chain_pos: usize, at: VcNodeRef, state: &mut State) {
        let Some(site) = self.ir.call_at(chain_pos) else {
            return;
        };
        let callee = site.callee_name.clone();
        let result = Expr::Var(format!("$call@{chain_pos}"));

        let Some(summary) = self.spec.calls.get(&callee).cloned() else {
            let reason = if site.callee_id == 0 {
                IncompletenessReason::UnresolvedCall
            } else {
                IncompletenessReason::MissingContract
            };
            self.record(reason, format!("call to {callee} has no contract"), at);
            if let Some(var) = &site.into_var {
                state.env.insert(var.clone(), result);
            }
            return;
        };

        self.summary_assumptions
            .push((callee.clone(), summary.source.clone()));

        let mut mapping = BTreeMap::new();
        for (index, param) in summary.params.iter().enumerate() {
            match site.args.get(index) {
                Some(arg) if is_identifier(arg) => {
                    mapping.insert(param.name.clone(), Expr::Var(arg.clone()));
                }
                Some(arg) => {
                    self.record(
                        IncompletenessReason::UnsupportedCallArguments,
                        format!("argument {arg:?} for {callee} is not a variable"),
                        at,
                    );
                    mapping.insert(
                        param.name.clone(),
                        Expr::Unsupported {
                            reason: IncompletenessReason::UnsupportedCallArguments,
                            description: format!("argument {arg:?}"),
                            sort: param.sort,
                        },
                    );
                }
                None => {
                    self.record(
                        IncompletenessReason::MissingContract,
                        format!("{callee} is missing argument {}", param.name),
                        at,
                    );
                }
            }
        }
        mapping.insert("$ret".into(), result.clone());

        // Preconditions are checked in the caller's pre-call state.
        for pre in &summary.pre {
            let goal = pre.substitute_vars(&mapping).substitute_vars(&state.env);
            self.emit(VcKind::CallPre, goal, state.assumptions.clone(), at);
        }
        // Havoc the frame before assuming the postcondition, so `post` can
        // constrain the values the callee may have written.
        for modified in &summary.modifies {
            state.env.insert(
                modified.clone(),
                Expr::Var(format!("$havoc@{chain_pos}:{modified}")),
            );
        }
        for post in &summary.post {
            let post_expr = post.substitute_vars(&mapping).substitute_vars(&state.env);
            state.assumptions.push(post_expr.clone());
            // Carry the assumed postcondition with its provenance. This is an
            // assumption at the caller, never a caller obligation.
            self.emit(VcKind::CallPost, post_expr, state.assumptions.clone(), at);
        }
        if let Some(var) = &site.into_var {
            state.env.insert(var.clone(), result);
        }

        if summary.may_throw {
            // A declared exception type is usable for catch matching only when
            // the contract names exactly one; an empty or multi-type `throws`
            // stays indeterminate.
            let throw_type = match summary.throws.as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            };
            if self.try_depth == 0 {
                // No enclosing handler in this function: the exceptional edge
                // escapes as a possible uncaught raise.
                self.emit(
                    VcKind::Uncaught,
                    Expr::Bool(true),
                    state.assumptions.clone(),
                    at,
                );
            } else {
                self.pending_throws.push(PendingThrow {
                    depth: self.try_depth,
                    state: state.clone(),
                    at: chain_pos,
                    throw_type,
                });
            }
        }
    }

    fn branch_condition(&mut self, pos: usize) -> Expr {
        if let Some(expr) = self
            .spec
            .branch_conditions
            .iter()
            .find(|located| located.at as usize == pos)
            .map(|located| located.expr.clone())
        {
            return expr;
        }
        let at = self.node_ref(pos);
        self.record(
            IncompletenessReason::NoPredicate,
            format!("missing branch condition at chain position {pos}"),
            at,
        );
        Expr::Unknown { sort: Sort::Bool }
    }

    fn loop_condition(&mut self, pos: usize) -> Expr {
        if let Some(expr) = self
            .spec
            .loop_conditions
            .iter()
            .find(|located| located.at as usize == pos)
            .map(|located| located.expr.clone())
        {
            return expr;
        }
        let at = self.node_ref(pos);
        self.record(
            IncompletenessReason::NoPredicate,
            format!("missing loop condition at chain position {pos}"),
            at,
        );
        Expr::Unknown { sort: Sort::Bool }
    }

    fn handle_branch(&mut self, pos: usize, end: usize, state: State) -> (usize, Flow) {
        let end_pos = codegraph_graph::matching_branch_end(&self.ir.chain, pos)
            .unwrap_or(end)
            .min(end);
        let sep = codegraph_graph::find_if_false(&self.ir.chain, pos, end_pos);
        let cond = self.branch_condition(pos);
        let at = self.node_ref(pos);

        // Branch predicates are path guards. `BranchTrue`/`BranchFalse` record
        // which predicate guards each arm; they are structural facts, not proof
        // goals (see `VcKind::is_obligation`), so a split never asks the solver
        // to prove both `c` and `¬c`.
        self.emit(
            VcKind::BranchTrue,
            cond.clone(),
            state.assumptions.clone(),
            at,
        );
        self.emit(
            VcKind::BranchFalse,
            Expr::Not(Box::new(cond.clone())),
            state.assumptions.clone(),
            at,
        );

        let mut then_state = state.clone();
        then_state.assumptions.push(cond.clone());
        let then_end = sep.unwrap_or(end_pos);
        let then_flow = self.walk(pos + 1, then_end, then_state);

        let mut else_state = state.clone();
        else_state
            .assumptions
            .push(Expr::Not(Box::new(cond.clone())));
        let else_flow = match sep {
            Some(sep) => self.walk(sep + 1, end_pos, else_state),
            None => Flow::Normal(else_state),
        };

        let join_at = self.node_ref(end_pos);
        let mut flows = vec![then_flow, else_flow];
        let flow = self.merge_flows(&mut flows, join_at);
        if let Flow::Normal(ref merged) = flow {
            // BranchJoin is a structural marker; no solver goal needed.
            self.emit(
                VcKind::BranchJoin,
                Expr::Bool(true),
                merged.assumptions.clone(),
                join_at,
            );
        }
        (end_pos + 1, flow)
    }

    fn handle_loop(&mut self, pos: usize, end: usize, state: State) -> (usize, Flow) {
        let Some(back) = codegraph_graph::matching_loop_back(&self.ir.chain, pos) else {
            let at = self.node_ref(pos);
            self.record(
                IncompletenessReason::UnsupportedLoop,
                "loop has no matching LOOP_BACK",
                at,
            );
            return (end.min(pos + 1), Flow::Normal(state));
        };
        let at = self.node_ref(pos);
        let cond = self.loop_condition(pos);
        let invariant = self
            .spec
            .loops
            .iter()
            .find(|inv| inv.at as usize == pos)
            .cloned();
        if invariant.is_none() {
            // A valid loop without a declared invariant has no
            // LoopInvariantEntry/Preserved/Exit obligations.
            self.record(
                IncompletenessReason::UnsupportedLoop,
                format!("loop at chain position {pos} has no invariant"),
                at,
            );
        }

        // Entry obligation: path_cond ⇒ invariant
        if let Some(inv) = &invariant {
            self.emit(
                VcKind::LoopInvariantEntry,
                inv.invariant.clone(),
                state.assumptions.clone(),
                at,
            );
        }

        let mut body_state = state.clone();
        if let Some(inv) = &invariant {
            body_state.assumptions.push(inv.invariant.clone());
        }
        body_state.assumptions.push(cond.clone());
        let body_state_for_decreases = body_state.clone();
        let body_flow = self.walk(pos + 1, back, body_state);

        let mut exit_states = Vec::new();
        let mut break_states: Vec<(State, usize)> = Vec::new();
        let mut had_normal_exit = false;
        match body_flow {
            Flow::Normal(s) | Flow::Continue(s) => {
                had_normal_exit = true;
                if let Some(inv) = &invariant {
                    // Preservation: invariant ∧ cond ∧ body_effects ⇒ invariant'
                    // The 'after' state has the body effects applied via apply_updates.
                    let after = self.apply_updates(inv, pos, s.clone());
                    let goal = inv.invariant.substitute_vars(&after.env);
                    self.emit(
                        VcKind::LoopInvariantPreserved,
                        goal,
                        after.assumptions.clone(),
                        at,
                    );
                    // Decreases: invariant ∧ cond ⇒ (decreases' < decreases ∧ decreases' ≥ 0)
                    // We need the decreases expression in both pre and post body state.
                    if let Some(decreases) = &inv.decreases {
                        // The 'decreases' expression in the pre-state (before body)
                        let pre_decreases =
                            decreases.substitute_vars(&body_state_for_decreases.env);
                        // The 'decreases' expression in the post-state (after body/updates)
                        let post_decreases = decreases.substitute_vars(&after.env);
                        let goal = Expr::And(vec![
                            Expr::Lt(
                                Box::new(post_decreases.clone()),
                                Box::new(pre_decreases.clone()),
                            ),
                            Expr::Ge(Box::new(post_decreases), Box::new(Expr::Int(0))),
                        ]);
                        self.emit(VcKind::LoopDecreases, goal, after.assumptions.clone(), at);
                    }
                }
                exit_states.push(s);
            }
            Flow::Break(s, break_pos) => break_states.push((s, break_pos)),
            Flow::Return(s) => return (back + 1, Flow::Return(s)),
            Flow::Throw(s, throw_at) => return (back + 1, Flow::Throw(s, throw_at)),
        }

        // A `break` leaves the loop directly: charge the exit obligation at the
        // break position, not at the header.
        if let Some(inv) = &invariant {
            for (state, break_pos) in &break_states {
                let mut assumptions = state.assumptions.clone();
                assumptions.push(inv.invariant.clone());
                self.emit(
                    VcKind::LoopExit,
                    inv.invariant.clone(),
                    assumptions,
                    self.node_ref(*break_pos),
                );
            }
        }
        exit_states.extend(break_states.into_iter().map(|(state, _)| state));

        let mut merged = self.merge_states(exit_states);
        if had_normal_exit {
            merged.assumptions.push(Expr::Not(Box::new(cond.clone())));
        }
        if let Some(inv) = &invariant {
            merged.assumptions.push(inv.invariant.clone());
            // Loop exit obligation: invariant ∧ ¬cond ⇒ invariant (useful for postconditions)
            self.emit(
                VcKind::LoopExit,
                inv.invariant.clone(),
                merged.assumptions.clone(),
                at,
            );
        }
        (back + 1, Flow::Normal(merged))
    }

    fn apply_updates(
        &mut self,
        invariant: &crate::spec::LoopInvariant,
        pos: usize,
        mut state: State,
    ) -> State {
        if invariant.updates.is_empty() {
            for var in &invariant.modified {
                state
                    .env
                    .insert(var.clone(), Expr::Var(format!("$havoc@loop{pos}:{var}")));
            }
        } else {
            for (var, expr) in &invariant.updates {
                let value = expr.substitute_vars(&state.env);
                if let Some(feature) = value.first_explicit_unsupported() {
                    let at = self.node_ref(pos);
                    self.record(feature.reason, feature.description, at);
                }
                state.env.insert(var.clone(), value);
            }
        }
        state
    }

    fn case_end(&self, case: usize, close: usize) -> usize {
        for (pos, &elem) in self
            .ir
            .chain
            .iter()
            .enumerate()
            .skip(case + 1)
            .take(close - case - 1)
        {
            match Marker::from_id(elem) {
                Some(Marker::SwitchEnd) | Some(Marker::SwitchCase) | Some(Marker::SwitchClose) => {
                    return pos;
                }
                _ => {}
            }
        }
        close
    }

    fn handle_switch(&mut self, pos: usize, end: usize, state: State) -> (usize, Flow) {
        let (cases, close) = switch_layout(&self.ir.chain, pos);
        let Some(close) = close.filter(|close| *close < end) else {
            let at = self.node_ref(pos);
            self.record(
                IncompletenessReason::UnsupportedSwitch,
                "switch has no matching SWITCH_CLOSE",
                at,
            );
            return (pos + 1, Flow::Normal(state));
        };
        let close_at = self.node_ref(close);

        let mut flows = Vec::new();
        let mut negated: Vec<Expr> = Vec::new();
        let mut has_default = false;
        for case in cases {
            let label = self.ir.label_at(case).unwrap_or("").to_lowercase();
            if label.contains("default") {
                has_default = true;
            }
            let cond = self.branch_condition(case);
            let mut case_state = state.clone();
            case_state.assumptions.extend(negated.clone());
            case_state.assumptions.push(cond.clone());
            // SwitchCase obligations are structural markers for the case guard under prior exclusions.
            let case_at = self.node_ref(case);
            self.emit(
                VcKind::SwitchCase,
                cond.clone(),
                case_state.assumptions.clone(),
                case_at,
            );
            negated.push(Expr::Not(Box::new(cond)));
            let case_end = self.case_end(case, close);
            flows.push(self.walk(case + 1, case_end, case_state));
        }

        if !has_default {
            self.record(
                IncompletenessReason::NoPredicate,
                "switch has no default case; the no-match path is unconstrained",
                close_at,
            );
            let mut no_match = state.clone();
            no_match.assumptions.extend(negated);
            flows.push(Flow::Normal(no_match));
        }

        let flow = self.merge_flows(&mut flows, close_at);
        if let Flow::Normal(ref merged) = flow {
            self.emit(
                VcKind::BranchJoin,
                Expr::Bool(true),
                merged.assumptions.clone(),
                close_at,
            );
        }
        (close + 1, flow)
    }

    fn else_span(&self, region: &TryRegion) -> Option<(usize, usize)> {
        let last = region.catches.last()?;
        let start = last.end + 1;
        let end = region
            .finally
            .as_ref()
            .map(|finally| finally.start)
            .unwrap_or(region.span_end);
        (start < end).then_some((start, end))
    }

    fn handle_try(&mut self, pos: usize, end: usize, state: State) -> (usize, Flow) {
        let Some(region) = self
            .regions
            .iter()
            .find(|region| region.body.0 == pos)
            .cloned()
        else {
            self.record(
                IncompletenessReason::UnsupportedException,
                "try block has no region information",
                self.node_ref(pos),
            );
            return (pos + 1, Flow::Normal(state));
        };

        let try_end = region.body.1.min(end);
        let depth = self.try_depth;
        self.try_depth += 1;
        let body_flow = self.walk(pos + 1, try_end, state);
        self.try_depth = depth;

        let body_flow = match body_flow {
            Flow::Normal(state) => match self.else_span(&region) {
                Some((start, end)) => self.walk(start, end, state),
                None => Flow::Normal(state),
            },
            other => other,
        };

        // Route definite throws from the body through the handlers.
        let mut flow = match body_flow {
            Flow::Throw(throw_state, throw_at) => {
                let throw_type = self.throw_type_from_label(throw_at);
                let (flow, handled) =
                    self.handle_catches(&region, throw_state, throw_at, throw_type.as_deref());
                if handled {
                    flow
                } else {
                    Flow::Throw(flow.state().clone(), throw_at)
                }
            }
            other => other,
        };

        // Route modeled exceptional edges from `may_throw` calls whose
        // exception would unwind into this try. Inner tries drain their own.
        let mut remaining = Vec::new();
        let mut pending = std::mem::take(&mut self.pending_throws);
        for throw in pending.drain(..) {
            if throw.depth != depth + 1 {
                remaining.push(throw);
                continue;
            }
            let (handler_flow, handled) =
                self.handle_catches(&region, throw.state, throw.at, throw.throw_type.as_deref());
            if handled {
                if let (Flow::Normal(current), Flow::Normal(handler)) = (&flow, &handler_flow) {
                    flow = Flow::Normal(self.merge_states(vec![current.clone(), handler.clone()]));
                }
            } else {
                // The exceptional edge escapes this try: a possible uncaught
                // raise after the finally block.
                let state = handler_flow.state().clone();
                self.emit(
                    VcKind::Uncaught,
                    Expr::Bool(true),
                    state.assumptions,
                    self.node_ref(throw.at),
                );
            }
        }
        self.pending_throws = remaining;

        let next = region.span_end.min(end);
        (next, self.run_finally(&region, flow))
    }

    /// Throw type named by the label at a `THROW` marker.
    fn throw_type_from_label(&self, throw_at: usize) -> Option<String> {
        let throw_label = self.ir.label_at(throw_at).unwrap_or("");
        throw_label
            .strip_prefix("throw")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    }

    fn handle_catches(
        &mut self,
        region: &TryRegion,
        throw_state: State,
        throw_at: usize,
        throw_type: Option<&str>,
    ) -> (Flow, bool) {
        let mut matching: Vec<&codegraph_graph::CatchRegion> = Vec::new();
        for catch in &region.catches {
            let types = self
                .ir
                .label_at(catch.start)
                .map(parse_catch_types)
                .unwrap_or_default();
            let definite =
                types.is_empty() || throw_type.is_some_and(|ty| types.iter().any(|t| t == ty));
            let indeterminate = !types.is_empty() && throw_type.is_none();
            if definite || indeterminate {
                matching.push(catch);
            }
        }

        // A typed throw with several matching clauses, or an unparsable throw
        // type, leaves handler selection indeterminate.
        if matching.len() > 1 || (matching.len() == 1 && throw_type.is_none()) {
            let at = self.node_ref(matching.first().map(|c| c.start).unwrap_or(throw_at));
            self.record(
                IncompletenessReason::IndeterminateHandler,
                "throw type is unknown or matches several clauses; handler selection is indeterminate",
                at,
            );
        }

        let mut normal_states = Vec::new();
        let mut terminal: Option<Flow> = None;
        let handled = !matching.is_empty();

        for catch in matching {
            let at = self.node_ref(catch.start);
            self.emit(
                VcKind::ThrowHandler,
                Expr::Bool(true),
                throw_state.assumptions.clone(),
                at,
            );

            let mut catch_state = throw_state.clone();
            catch_state
                .assumptions
                .push(Expr::Var(format!("$exception@{throw_at}")));
            match self.walk(catch.start + 1, catch.end, catch_state) {
                Flow::Normal(state) => normal_states.push(state),
                other => {
                    terminal = Some(other);
                }
            }
        }

        if handled {
            if !normal_states.is_empty() {
                let merged = self.merge_states(normal_states);
                return (Flow::Normal(merged), true);
            }
            if let Some(flow) = terminal {
                return (flow, true);
            }
        }
        (Flow::Throw(throw_state, throw_at), false)
    }

    fn run_finally(&mut self, region: &TryRegion, flow: Flow) -> Flow {
        let Some(finally) = &region.finally else {
            return flow;
        };
        let enter_at = self.node_ref(finally.start);
        let exit_at = self.node_ref(finally.end);
        let state = flow.state().clone();

        self.emit(
            VcKind::FinallyEnter,
            Expr::Bool(true),
            state.assumptions.clone(),
            enter_at,
        );
        let finally_flow = self.walk(finally.start + 1, finally.end, state);
        let finally_state = finally_flow.state().clone();
        self.emit(
            VcKind::FinallyExit,
            Expr::Bool(true),
            finally_state.assumptions.clone(),
            exit_at,
        );

        // A finally block that terminates or throws replaces the pending flow;
        // a normal finally lets the original completion continue.
        match finally_flow {
            Flow::Normal(state) => match flow {
                Flow::Normal(_) => Flow::Normal(state),
                Flow::Return(_) => Flow::Return(state),
                Flow::Break(_, break_pos) => Flow::Break(state, break_pos),
                Flow::Continue(_) => Flow::Continue(state),
                Flow::Throw(_, at) => Flow::Throw(state, at),
            },
            other => other,
        }
    }

    fn merge_flows(&mut self, flows: &mut [Flow], at: VcNodeRef) -> Flow {
        let mut normals = Vec::new();
        let mut returns = Vec::new();
        let mut throws = Vec::new();
        let mut breaks: Vec<(State, usize)> = Vec::new();
        let mut continues = Vec::new();
        for flow in flows.iter() {
            match flow {
                Flow::Normal(state) => normals.push(state.clone()),
                Flow::Return(state) => returns.push(state.clone()),
                Flow::Throw(state, throw_at) => throws.push((state.clone(), *throw_at)),
                Flow::Break(state, break_pos) => breaks.push((state.clone(), *break_pos)),
                Flow::Continue(state) => continues.push(state.clone()),
            }
        }

        if !normals.is_empty() {
            return Flow::Normal(self.merge_states(normals));
        }
        if !returns.is_empty() {
            return Flow::Return(self.merge_states(returns));
        }
        if !throws.is_empty() {
            let throw_at = throws
                .iter()
                .map(|(_, at)| *at)
                .min()
                .unwrap_or(at.chain_pos);
            let states = throws.into_iter().map(|(state, _)| state).collect();
            return Flow::Throw(self.merge_states(states), throw_at);
        }
        if !breaks.is_empty() {
            let break_pos = breaks
                .iter()
                .map(|(_, pos)| *pos)
                .min()
                .unwrap_or(at.chain_pos);
            let states = breaks.into_iter().map(|(state, _)| state).collect();
            return Flow::Break(self.merge_states(states), break_pos);
        }
        if !continues.is_empty() {
            return Flow::Continue(self.merge_states(continues));
        }
        Flow::Normal(State::default())
    }

    fn merge_states(&mut self, mut states: Vec<State>) -> State {
        match states.len() {
            0 => return State::default(),
            1 => return states.pop().expect("one state"),
            _ => {}
        }

        let common: Vec<Expr> = states[0]
            .assumptions
            .iter()
            .filter(|assumption| {
                states
                    .iter()
                    .all(|state| state.assumptions.contains(assumption))
            })
            .cloned()
            .collect();

        let mut keys: BTreeSet<String> = BTreeSet::new();
        for state in &states {
            keys.extend(state.env.keys().cloned());
        }

        let mut env = BTreeMap::new();
        for key in keys {
            let first = states[0].env.get(&key).cloned().unwrap_or(Expr::Unknown {
                sort: Sort::Unknown,
            });
            let all_same = states
                .iter()
                .all(|state| state.env.get(&key) == Some(&first));
            if all_same {
                env.insert(key, first);
            } else {
                let arms: Vec<(Expr, Expr)> = states
                    .iter()
                    .map(|state| {
                        let guard = conjoin(state.assumptions.clone());
                        let value = state.env.get(&key).cloned().unwrap_or(Expr::Unknown {
                            sort: Sort::Unknown,
                        });
                        (guard, value)
                    })
                    .collect();
                env.insert(key, Expr::Phi(arms));
            }
        }

        State {
            env,
            assumptions: common,
        }
    }

    fn emit(&mut self, kind: VcKind, goal: Expr, assumptions: Vec<Expr>, at: VcNodeRef) {
        let mut feature = goal.first_unsupported();
        if feature.is_none() {
            feature = assumptions.iter().find_map(|a| a.first_unsupported());
        }

        self.vcs.push(VerificationCondition {
            kind,
            goal,
            assumptions,
            at,
            source: self.spec.source.clone(),
        });

        match feature {
            Some(feature) => {
                if kind.is_obligation() {
                    self.outcomes
                        .push(VcOutcome::unsupported(kind, at, feature.reason));
                }
                self.unsupported
                    .push(UnsupportedFeature::from_expr(feature, at));
            }
            None => {
                if kind.is_obligation() {
                    self.outcomes.push(VcOutcome::pending_solver(kind, at));
                }
            }
        }
    }
}

fn conjoin(exprs: Vec<Expr>) -> Expr {
    match exprs.len() {
        0 => Expr::Bool(true),
        1 => exprs.into_iter().next().expect("one expression"),
        _ => Expr::And(exprs),
    }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_alphabetic() || first == '_' || first == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '@' | ':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{CallSummary, LocatedExpr, LoopInvariant, Param};
    use crate::{AssumptionSource, Claim, ProofChecker, ProofInput};
    use codegraph_core::{
        BranchLabel, EffectType, FlowCall, FlowResult, ResolutionKind, ScopeLevel, Symbol,
        SymbolKind, MARKER_BRANCH_END, MARKER_CALL_ENTER, MARKER_CALL_EXIT, MARKER_CATCH_START,
        MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP,
        MARKER_LOOP_BACK, MARKER_RETURN, MARKER_SWITCH_CASE, MARKER_SWITCH_CLOSE,
        MARKER_SWITCH_END, MARKER_SWITCH_START, MARKER_THROW, MARKER_TRY_END, MARKER_TRY_START,
    };

    struct CallSpec {
        pos: usize,
        name: &'static str,
        to_id: Option<u64>,
        into_var: Option<&'static str>,
        args: Vec<&'static str>,
    }

    fn call(pos: usize, name: &'static str, to_id: Option<u64>) -> CallSpec {
        CallSpec {
            pos,
            name,
            to_id,
            into_var: None,
            args: Vec::new(),
        }
    }

    fn call_into(
        pos: usize,
        name: &'static str,
        to_id: Option<u64>,
        into_var: &'static str,
    ) -> CallSpec {
        CallSpec {
            pos,
            name,
            to_id,
            into_var: Some(into_var),
            args: Vec::new(),
        }
    }

    fn flow(
        chain: Vec<u64>,
        labels: Vec<(usize, &'static str)>,
        calls: Vec<CallSpec>,
    ) -> FlowResult {
        FlowResult {
            symbol: Symbol {
                id: 100,
                name: "entry".into(),
                kind: SymbolKind::Function,
                file: "entry.rs".into(),
                line: 1,
                end_line: 20,
                signature: None,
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
                .map(|spec| FlowCall {
                    position: spec.pos,
                    to_name: spec.name.into(),
                    to_id: spec.to_id,
                    line: spec.pos as u32 + 1,
                    condition: None,
                    into_var: spec.into_var.map(str::to_string),
                    effect: EffectType::None,
                    effect_desc: None,
                    args: spec.args.iter().map(|arg| arg.to_string()).collect(),
                    is_new_var: false,
                    resolved_via: ResolutionKind::Exact,
                    candidate_names: vec![],
                    candidate_ids: vec![],
                })
                .collect(),
            branch_labels: labels
                .into_iter()
                .map(|(position, label)| BranchLabel {
                    position,
                    label: label.into(),
                })
                .collect(),
        }
    }

    fn var(name: &str) -> Expr {
        Expr::Var(name.into())
    }

    fn located(at: usize, expr: Expr) -> LocatedExpr {
        LocatedExpr {
            at: at as u32,
            expr,
            source: AssumptionSource::UserContract,
        }
    }

    fn verify_flow(flow: &FlowResult, spec: Spec) -> SpecProof {
        let mut spec = spec;
        spec.params.push(Param {
            name: "c".into(),
            sort: Sort::Bool,
        });
        let input = ProofInput::new(Claim::Reachable {
            entry_id: 100,
            target_id: 200,
        })
        .with_spec(spec);
        ProofChecker::new()
            .check_with_flow(&input, flow)
            .expect("spec verification")
            .spec
            .expect("spec proof")
    }

    fn kinds(proof: &SpecProof) -> Vec<VcKind> {
        proof.vcs.iter().map(|vc| vc.kind).collect()
    }

    #[test]
    fn coverage_reports_missing_branch_and_loop_requirements() {
        // IF_TRUE at pos 1 (no condition), LOOP at pos 3 (no condition, no invariant)
        let flow = flow(
            vec![
                100,
                MARKER_IF_TRUE,
                0,
                MARKER_BRANCH_END,
                MARKER_LOOP,
                0,
                MARKER_LOOP_BACK,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let spec = Spec {
            params: vec![Param {
                name: "c".into(),
                sort: Sort::Bool,
            }],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let coverage = proof.coverage.clone();
        assert_eq!(coverage.len(), 3, "branch + loop + loop_invariant");
        assert_eq!(coverage[0].kind, "branch");
        assert_eq!(coverage[0].at, 1);
        assert!(!coverage[0].satisfied);
        assert_eq!(coverage[1].kind, "loop");
        assert_eq!(coverage[1].at, 4);
        assert!(!coverage[1].satisfied);
        assert_eq!(coverage[2].kind, "loop_invariant");
        assert_eq!(coverage[2].at, 4);
        assert!(!coverage[2].satisfied);
        // Missing conditions are still recorded as unsupported.
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
        // Missing invariant is now explicit.
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::UnsupportedLoop
                && u.description.contains("has no invariant")));
    }

    #[test]
    fn coverage_satisfied_when_branch_and_loop_declared() {
        let flow = flow(
            vec![
                100,
                MARKER_IF_TRUE,
                0,
                MARKER_BRANCH_END,
                MARKER_LOOP,
                0,
                MARKER_LOOP_BACK,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let spec = Spec {
            params: vec![Param {
                name: "c".into(),
                sort: Sort::Bool,
            }],
            branch_conditions: vec![located(1, var("c"))],
            loop_conditions: vec![located(4, var("c"))],
            loops: vec![LoopInvariant {
                at: 4,
                invariant: var("c"),
                decreases: None,
                modified: vec![],
                updates: vec![],
            }],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert!(proof.coverage.iter().all(|r| r.satisfied));
        assert!(proof
            .unsupported
            .iter()
            .all(|u| u.reason != IncompletenessReason::NoPredicate));
    }

    #[test]
    fn check_coverage_reports_gaps_and_labels() {
        let flow = flow(
            vec![
                100,
                MARKER_IF_TRUE,
                0,
                MARKER_BRANCH_END,
                MARKER_LOOP,
                0,
                MARKER_LOOP_BACK,
                MARKER_RETURN,
            ],
            vec![(1, "x > 0"), (4, "i < n")],
            vec![],
        );
        let ir = crate::ir::normalize_flow_result(&flow);
        let spec = Spec {
            params: vec![Param {
                name: "c".into(),
                sort: Sort::Bool,
            }],
            ..Spec::default()
        };
        let gaps = crate::coverage::check_coverage(&ir, &spec);
        assert_eq!(gaps.len(), 3, "branch, loop, loop_invariant");
        assert_eq!(gaps[0].kind, "branch");
        assert_eq!(gaps[0].at, 1);
        assert_eq!(gaps[0].label, "x > 0");
        assert_eq!(gaps[1].kind, "loop");
        assert_eq!(gaps[1].at, 4);
        assert_eq!(gaps[1].label, "i < n");
        assert_eq!(gaps[2].kind, "loop_invariant");
        assert_eq!(gaps[2].reason, "missing loop invariant");
        // Satisfied when the spec declares them.
        let mut spec = spec;
        spec.branch_conditions = vec![located(1, var("c"))];
        spec.loop_conditions = vec![located(4, var("c"))];
        spec.loops = vec![LoopInvariant {
            at: 4,
            invariant: var("c"),
            decreases: None,
            modified: vec![],
            updates: vec![],
        }];
        assert!(crate::coverage::check_coverage(&ir, &spec).is_empty());
    }

    #[test]
    fn branch_uses_spec_predicate_and_splits_then_joins() {
        let flow = flow(
            vec![100, MARKER_IF_TRUE, 0, MARKER_BRANCH_END, MARKER_RETURN],
            vec![],
            vec![],
        );
        let spec = Spec {
            branch_conditions: vec![located(1, var("c"))],
            ..Spec::default()
        };

        let proof = verify_flow(&flow, spec);
        assert_eq!(proof.status, ProofStatus::Unknown);
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::BranchTrue));
        assert!(kinds.contains(&VcKind::BranchFalse));
        assert!(kinds.contains(&VcKind::BranchJoin));
        assert!(proof
            .unsupported
            .iter()
            .all(|u| u.reason != IncompletenessReason::NoPredicate));
        let false_vc = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::BranchFalse)
            .unwrap();
        assert_eq!(false_vc.goal, Expr::Not(Box::new(var("c"))));
    }

    #[test]
    fn coverage_reports_missing_switch_case_requirement() {
        // SWITCH_START; SWITCH_CASE; SWITCH_END; SWITCH_CLOSE; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_SWITCH_START,
                MARKER_SWITCH_CASE,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CLOSE,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let spec = Spec {
            params: vec![Param {
                name: "c".into(),
                sort: Sort::Bool,
            }],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let switch_reqs: Vec<_> = proof
            .coverage
            .iter()
            .filter(|r| r.kind == "switch_case")
            .collect();
        assert_eq!(switch_reqs.len(), 1);
        assert_eq!(switch_reqs[0].at, 2);
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
    }

    #[test]
    fn branch_join_merges_call_results_into_phi() {
        // IF_TRUE; then call r; IF_FALSE; else call r; BRANCH_END; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_IF_TRUE,
                0,
                MARKER_IF_FALSE,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![],
            vec![
                call_into(2, "then_fn", Some(300), "r"),
                call_into(4, "else_fn", Some(301), "r"),
            ],
        );
        let spec = Spec {
            branch_conditions: vec![located(1, var("c"))],
            post: vec![var("r")],
            calls: BTreeMap::from([
                ("then_fn".to_string(), CallSummary::default()),
                ("else_fn".to_string(), CallSummary::default()),
            ]),
            ..Spec::default()
        };

        let proof = verify_flow(&flow, spec);
        let post = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::PostCondition)
            .expect("postcondition");
        assert!(
            matches!(post.goal, Expr::Phi(_)),
            "differing arm values merge into a Phi, got {:?}",
            post.goal
        );
    }

    #[test]
    fn switch_with_default_emits_case_obligations() {
        // SWITCH_START; CASE; body; SWITCH_END; CASE(default); body; SWITCH_END; SWITCH_CLOSE; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_SWITCH_START,
                MARKER_SWITCH_CASE,
                0,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CASE,
                0,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CLOSE,
                MARKER_RETURN,
            ],
            vec![(2, "case 1"), (5, "default")],
            vec![],
        );
        let spec = Spec {
            branch_conditions: vec![located(2, var("c")), located(5, var("c"))],
            ..Spec::default()
        };

        let proof = verify_flow(&flow, spec);
        assert_eq!(
            kinds(&proof)
                .iter()
                .filter(|kind| **kind == VcKind::SwitchCase)
                .count(),
            2
        );
        assert!(proof
            .unsupported
            .iter()
            .all(|u| u.reason != IncompletenessReason::NoPredicate));
    }

    #[test]
    fn switch_without_default_reports_no_predicate() {
        let flow = flow(
            vec![
                100,
                MARKER_SWITCH_START,
                MARKER_SWITCH_CASE,
                0,
                MARKER_SWITCH_END,
                MARKER_SWITCH_CLOSE,
                MARKER_RETURN,
            ],
            vec![(2, "case 1")],
            vec![],
        );
        let spec = Spec {
            branch_conditions: vec![located(2, var("c"))],
            ..Spec::default()
        };

        let proof = verify_flow(&flow, spec);
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
    }

    fn loop_spec(invariant: Expr) -> Spec {
        Spec {
            loop_conditions: vec![located(1, var("c"))],
            loops: vec![LoopInvariant {
                at: 1,
                invariant,
                decreases: None,
                modified: vec![],
                updates: vec![],
            }],
            ..Spec::default()
        }
    }

    #[test]
    fn loop_emits_entry_preserved_and_exit_obligations() {
        let flow = flow(
            vec![100, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![],
            vec![],
        );
        let proof = verify_flow(&flow, loop_spec(var("c")));
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::LoopInvariantEntry));
        assert!(kinds.contains(&VcKind::LoopInvariantPreserved));
        assert!(kinds.contains(&VcKind::LoopExit));
    }

    #[test]
    fn loop_decreases_is_emitted_once() {
        let flow = flow(
            vec![100, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![],
            vec![],
        );
        let mut spec = loop_spec(var("c"));
        spec.loops[0].decreases = Some(var("c"));
        let proof = verify_flow(&flow, spec);
        assert_eq!(
            kinds(&proof)
                .iter()
                .filter(|kind| **kind == VcKind::LoopDecreases)
                .count(),
            1
        );
    }

    #[test]
    fn break_charges_exit_obligation_at_break_position() {
        let flow = flow(
            vec![
                100,
                MARKER_LOOP,
                0,
                codegraph_core::MARKER_BREAK,
                0,
                MARKER_LOOP_BACK,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let proof = verify_flow(&flow, loop_spec(var("c")));
        let exit = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::LoopExit && vc.at.chain_pos == 3)
            .expect("exit obligation at the break position");
        assert_eq!(exit.at.chain_pos, 3);
    }

    #[test]
    fn loop_without_condition_reports_no_predicate() {
        let flow = flow(
            vec![100, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![],
            vec![],
        );
        let spec = Spec {
            loops: vec![LoopInvariant {
                at: 1,
                invariant: var("c"),
                decreases: None,
                modified: vec![],
                updates: vec![],
            }],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::NoPredicate));
    }

    #[test]
    fn catch_all_handles_throw() {
        // TRY_START; THROW; TRY_END; CATCH_START; stmt; BRANCH_END; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![(2, "throw ValueError"), (4, "except")],
            vec![],
        );
        let spec = Spec {
            post: vec![var("c")],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert!(kinds(&proof).contains(&VcKind::ThrowHandler));
        assert!(proof
            .unsupported
            .iter()
            .all(|u| u.reason != IncompletenessReason::IndeterminateHandler));
        assert!(kinds(&proof).contains(&VcKind::PostCondition));
    }

    #[test]
    fn unhandled_throw_is_uncaught() {
        // TRY_START; THROW; TRY_END; CATCH_START(ValueError); stmt; BRANCH_END; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![(2, "throw TypeError"), (4, "except ValueError")],
            vec![],
        );
        let proof = verify_flow(&flow, Spec::default());
        assert!(kinds(&proof).contains(&VcKind::Uncaught));
        assert!(!kinds(&proof).contains(&VcKind::ThrowHandler));
    }

    #[test]
    fn typed_throw_with_unknown_type_is_indeterminate_but_handled() {
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![(2, "boom"), (4, "except ValueError")],
            vec![],
        );
        let proof = verify_flow(&flow, Spec::default());
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::IndeterminateHandler));
        assert!(kinds(&proof).contains(&VcKind::ThrowHandler));
    }

    #[test]
    fn finally_runs_on_normal_exit() {
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                0,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                0,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let spec = Spec {
            post: vec![var("c")],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::FinallyEnter));
        assert!(kinds.contains(&VcKind::FinallyExit));
        assert!(kinds.contains(&VcKind::PostCondition));
    }

    #[test]
    fn finally_runs_on_throw_before_uncaught() {
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                MARKER_THROW,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                0,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
            vec![(2, "throw Boom")],
            vec![],
        );
        let proof = verify_flow(&flow, Spec::default());
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::FinallyEnter));
        assert!(kinds.contains(&VcKind::FinallyExit));
        assert!(kinds.contains(&VcKind::Uncaught));
    }

    #[test]
    fn call_contract_emits_pre_and_assumes_post() {
        // CALL_ENTER; callee; CALL_EXIT; RETURN
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "callee", Some(300))],
        );
        let spec = Spec {
            post: vec![var("d")],
            calls: BTreeMap::from([(
                "callee".to_string(),
                CallSummary {
                    params: vec![Param {
                        name: "a".into(),
                        sort: Sort::Int(32),
                    }],
                    pre: vec![var("c")],
                    post: vec![var("d")],
                    modifies: vec!["m".into()],
                    source: AssumptionSource::UserContract,
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };

        let proof = verify_flow(&flow, spec);
        let call_pre = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::CallPre)
            .expect("call precondition");
        assert_eq!(call_pre.goal, var("c"));
        // The callee postcondition is an assumption at the caller.
        let post = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::PostCondition)
            .expect("postcondition");
        assert!(post.assumptions.contains(&var("d")));
    }

    #[test]
    fn recursive_call_without_summary_reports_missing_contract() {
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "entry", Some(100))],
        );
        let proof = verify_flow(&flow, Spec::default());
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::MissingContract));
    }

    #[test]
    fn unresolved_call_is_unresolved_not_missing_contract() {
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "dynamic", None)],
        );
        let proof = verify_flow(&flow, Spec::default());
        assert!(proof
            .unsupported
            .iter()
            .any(|u| u.reason == IncompletenessReason::UnresolvedCall));
    }

    #[test]
    fn nested_loops_charge_obligations_per_loop() {
        let flow = flow(
            vec![
                100,
                MARKER_LOOP,
                MARKER_LOOP,
                0,
                MARKER_LOOP_BACK,
                MARKER_LOOP_BACK,
                MARKER_RETURN,
            ],
            vec![],
            vec![],
        );
        let spec = Spec {
            loop_conditions: vec![located(1, var("c")), located(2, var("c"))],
            loops: vec![
                LoopInvariant {
                    at: 1,
                    invariant: var("c"),
                    decreases: None,
                    modified: vec![],
                    updates: vec![],
                },
                LoopInvariant {
                    at: 2,
                    invariant: var("c"),
                    decreases: None,
                    modified: vec![],
                    updates: vec![],
                },
            ],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert_eq!(
            kinds(&proof)
                .iter()
                .filter(|kind| **kind == VcKind::LoopInvariantEntry)
                .count(),
            2
        );
    }

    #[test]
    fn preconditions_flow_into_body_obligations() {
        let flow = flow(vec![100, 0, MARKER_RETURN], vec![], vec![]);
        let spec = Spec {
            pre: vec![Expr::Not(Box::new(var("c")))],
            post: vec![var("c")],
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let post = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::PostCondition)
            .expect("postcondition");
        assert!(
            post.assumptions.contains(&Expr::Not(Box::new(var("c")))),
            "function precondition must be an entry assumption, got {:?}",
            post.assumptions
        );
        let pre = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::PreCondition)
            .expect("declared precondition record");
        assert_eq!(pre.goal, Expr::Not(Box::new(var("c"))));
        assert!(
            !VcKind::PreCondition.is_obligation(),
            "entry preconditions are assumed, not proved"
        );
    }

    #[test]
    fn call_arguments_bind_to_caller_variables() {
        // CALL_ENTER; callee(x); CALL_EXIT; RETURN
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![CallSpec {
                pos: 2,
                name: "callee",
                to_id: Some(300),
                into_var: None,
                args: vec!["x"],
            }],
        );
        let spec = Spec {
            calls: BTreeMap::from([(
                "callee".to_string(),
                CallSummary {
                    params: vec![Param {
                        name: "a".into(),
                        sort: Sort::Int(32),
                    }],
                    pre: vec![Expr::Eq(Box::new(var("a")), Box::new(Expr::Int(1)))],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let pre = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::CallPre)
            .expect("call precondition");
        assert_eq!(
            pre.goal,
            Expr::Eq(Box::new(var("x")), Box::new(Expr::Int(1)))
        );
    }

    #[test]
    fn call_postcondition_constrains_havoced_frame() {
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "callee", Some(300))],
        );
        let spec = Spec {
            calls: BTreeMap::from([(
                "callee".to_string(),
                CallSummary {
                    post: vec![Expr::Eq(Box::new(var("m")), Box::new(Expr::Int(1)))],
                    modifies: vec!["m".into()],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let post_vc = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::CallPost)
            .expect("call post assumption");
        assert_eq!(
            post_vc.goal,
            Expr::Eq(
                Box::new(Expr::Var("$havoc@2:m".into())),
                Box::new(Expr::Int(1))
            ),
            "postconditions constrain the havocked frame"
        );
    }

    #[test]
    fn call_postcondition_is_recorded_as_assumption_not_obligation() {
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "callee", Some(300))],
        );
        let spec = Spec {
            calls: BTreeMap::from([(
                "callee".to_string(),
                CallSummary {
                    post: vec![var("d")],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let post_vc = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::CallPost)
            .expect("call post assumption");
        assert_eq!(post_vc.goal, var("d"));
        assert!(!VcKind::CallPost.is_obligation());
        assert!(VcKind::PostCondition.is_obligation());
        assert!(!VcKind::BranchTrue.is_obligation());
        assert!(
            proof
                .outcomes
                .iter()
                .all(|outcome| outcome.kind.is_obligation()),
            "structural VCs must not produce solver outcomes"
        );
    }

    #[test]
    fn loop_preservation_and_decreases_use_pre_and_post_states() {
        let flow = flow(
            vec![100, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![],
            vec![],
        );
        let spec = loop_spec(var("c"));
        let mut spec = spec;
        spec.loops[0].decreases = Some(var("c"));
        spec.loops[0].updates = vec![("c".into(), Expr::Bool(true))];
        let proof = verify_flow(&flow, spec);
        let preserved = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::LoopInvariantPreserved)
            .expect("preservation");
        assert_eq!(
            preserved.goal,
            Expr::Bool(true),
            "invariant is evaluated over the post-body state"
        );
        let decreases = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::LoopDecreases)
            .expect("decreases");
        match &decreases.goal {
            Expr::And(parts) => {
                assert_eq!(parts.len(), 2);
                assert!(matches!(parts[0], Expr::Lt(..)));
                assert!(matches!(parts[1], Expr::Ge(..)));
            }
            other => panic!("decreases must be a conjunction, got {other:?}"),
        }
    }

    #[test]
    fn loop_havocs_modified_variables_without_updates() {
        let flow = flow(
            vec![100, MARKER_LOOP, 0, MARKER_LOOP_BACK, MARKER_RETURN],
            vec![],
            vec![],
        );
        let mut spec = loop_spec(var("m"));
        spec.loops[0].modified = vec!["m".into()];
        let proof = verify_flow(&flow, spec);
        let preserved = proof
            .vcs
            .iter()
            .find(|vc| vc.kind == VcKind::LoopInvariantPreserved)
            .expect("preservation");
        assert_eq!(preserved.goal, Expr::Var("$havoc@loop1:m".into()));
    }

    #[test]
    fn may_throw_call_routes_through_catch_and_finally() {
        // TRY_START; call(risky); TRY_END; CATCH_START; stmt; BRANCH_END;
        // FINALLY_START; stmt; FINALLY_END; RETURN
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                0,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                0,
                MARKER_BRANCH_END,
                MARKER_FINALLY_START,
                0,
                MARKER_FINALLY_END,
                MARKER_RETURN,
            ],
            vec![(4, "except")],
            vec![call(2, "risky", Some(300))],
        );
        let spec = Spec {
            post: vec![var("c")],
            calls: BTreeMap::from([(
                "risky".to_string(),
                CallSummary {
                    may_throw: true,
                    throws: vec!["Boom".into()],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::ThrowHandler));
        assert!(kinds.contains(&VcKind::FinallyEnter));
        assert!(kinds.contains(&VcKind::FinallyExit));
        assert!(kinds.contains(&VcKind::PostCondition));
        assert!(
            !kinds.contains(&VcKind::Uncaught),
            "a catch-all handler consumes the modeled throw"
        );
    }

    #[test]
    fn may_throw_call_without_handler_is_a_possible_uncaught() {
        let flow = flow(
            vec![100, MARKER_CALL_ENTER, 0, MARKER_CALL_EXIT, MARKER_RETURN],
            vec![],
            vec![call(2, "risky", Some(300))],
        );
        let spec = Spec {
            calls: BTreeMap::from([(
                "risky".to_string(),
                CallSummary {
                    may_throw: true,
                    throws: vec!["Boom".into()],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert!(kinds(&proof).contains(&VcKind::Uncaught));
    }

    #[test]
    fn declared_throw_type_selects_matching_catch() {
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                0,
                MARKER_TRY_END,
                MARKER_CATCH_START,
                0,
                MARKER_BRANCH_END,
                MARKER_RETURN,
            ],
            vec![(4, "except ValueError")],
            vec![call(2, "risky", Some(300))],
        );
        let spec = Spec {
            calls: BTreeMap::from([(
                "risky".to_string(),
                CallSummary {
                    may_throw: true,
                    throws: vec!["ValueError".into()],
                    ..CallSummary::default()
                },
            )]),
            ..Spec::default()
        };
        let proof = verify_flow(&flow, spec);
        assert!(kinds(&proof).contains(&VcKind::ThrowHandler));
        assert!(proof
            .unsupported
            .iter()
            .all(|u| u.reason != IncompletenessReason::IndeterminateHandler));
    }

    #[test]
    fn return_inside_try_runs_finally_before_postcondition() {
        let flow = flow(
            vec![
                100,
                MARKER_TRY_START,
                0,
                MARKER_RETURN,
                MARKER_TRY_END,
                MARKER_FINALLY_START,
                0,
                MARKER_FINALLY_END,
            ],
            vec![],
            vec![],
        );
        let proof = verify_flow(&flow, Spec::default());
        let kinds = kinds(&proof);
        assert!(kinds.contains(&VcKind::FinallyEnter));
        assert!(kinds.contains(&VcKind::FinallyExit));
    }
}
