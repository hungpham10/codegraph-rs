//! Forward, worklist-based interprocedural flow explorer.

use super::cache::FlowCache;
use super::markers::{find_if_false, matching_branch_end, matching_loop_back, switch_layout};
use super::resolve::{HandlerResolver, TypeHierarchy};
use super::types::{
    CallMeta, CallSiteRef, CompletionFrame, ExceptionRecord, ExceptionRelation, ExceptionType,
    ExecutionSlice, ExplorationBudget, ExplorationStats, FlowCompleteness, FlowData, FlowLimits,
    HandlerResolution, Origin, PartialReason, PendingCompletion, Provenance, RegionId,
    ResumeTarget, ReturnBinding, SliceStatus, SliceStep, SliceStepKind, Transformation,
    TransitionEvidence, ValueId,
};
use super::values::{ValueStore, infer_transformation, resolve_argument};
use crate::GraphIndex;
use codegraph_core::{
    Error, MARKER_BRANCH_END, MARKER_BREAK, MARKER_CALL_ENTER, MARKER_CALL_EXIT,
    MARKER_CATCH_START, MARKER_CONTINUE, MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_IF_FALSE,
    MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK, MARKER_RETURN, MARKER_SWITCH_CASE,
    MARKER_SWITCH_CLOSE, MARKER_SWITCH_START, MARKER_THROW, MARKER_TRY_END, MARKER_TRY_START,
    ResolutionKind, SymbolId,
};
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// One call frame on the execution stack.
#[derive(Debug, Clone)]
pub struct CallFrame {
    pub func: SymbolId,
    pub data: Arc<FlowData>,
    pub pos: usize,
    pub call_site: Option<CallSiteRef>,
    pub regions: Vec<RegionId>,
    pub loops: Vec<(usize, usize)>,
}

impl CallFrame {
    fn new(func: SymbolId, data: Arc<FlowData>) -> Self {
        CallFrame {
            func,
            data,
            pos: 1,
            call_site: None,
            regions: Vec::new(),
            loops: Vec::new(),
        }
    }
}

/// Mutable exploration state.
#[derive(Debug, Clone)]
pub struct FlowState {
    pub frames: SmallVec<[CallFrame; 8]>,
    pub steps: Vec<SliceStep>,
    pub evidence: Vec<TransitionEvidence>,
    pub calls: Vec<CallSiteRef>,
    pub returns: Vec<ReturnBinding>,
    pub exceptions: Vec<ExceptionRecord>,
    pub completion: SmallVec<[CompletionFrame; 4]>,
    pub completed_finallys: SmallVec<[RegionId; 2]>,
    pub exception: Option<usize>,
    pub loop_iters: HashMap<(SymbolId, usize), usize>,
    /// Branch decisions already taken, in order. Part of the dedup key: two
    /// states at the same CFG point reached through different guards are not
    /// equivalent.
    pub branch_path: Vec<usize>,
    pub values: ValueStore,
    /// Carried across unwinding into caller frames.
    pub unwinding: Option<usize>,
    pub partial: Option<PartialReason>,
}

impl FlowState {
    fn new(entry: SymbolId, data: Arc<FlowData>) -> Self {
        FlowState {
            frames: SmallVec::from_vec(vec![CallFrame::new(entry, data)]),
            steps: Vec::new(),
            evidence: Vec::new(),
            calls: Vec::new(),
            returns: Vec::new(),
            exceptions: Vec::new(),
            completion: SmallVec::new(),
            completed_finallys: SmallVec::new(),
            exception: None,
            loop_iters: HashMap::new(),
            branch_path: Vec::new(),
            values: ValueStore::new(),
            unwinding: None,
            partial: None,
        }
    }

    fn top(&self) -> Option<&CallFrame> {
        self.frames.last()
    }

    fn top_mut(&mut self) -> Option<&mut CallFrame> {
        self.frames.last_mut()
    }

    fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Structural signature used for deduplication.
    fn signature(&self) -> StateSignature {
        let frames = self
            .frames
            .iter()
            .map(|f| {
                (
                    f.func,
                    f.pos,
                    f.call_site.as_ref().map(|c| c.chain_pos),
                    f.regions.clone(),
                )
            })
            .collect();
        let completion = self
            .completion
            .iter()
            .map(|c| (pending_tag(&c.pending), c.resume.clone()))
            .collect();
        let exception = self.exception.map(|i| {
            let e = &self.exceptions[i];
            (
                type_tag(&e.ty),
                e.origin.symbol,
                e.origin.line,
                relation_tag(&e.relation),
            )
        });
        let mut loops: Vec<_> = self.loop_iters.iter().map(|(k, v)| (*k, *v)).collect();
        loops.sort_unstable();
        StateSignature {
            frames,
            completion,
            exception,
            loops,
            branches: self.branch_path.clone(),
            values: self.values.signature(),
        }
    }
}

fn pending_tag(pending: &PendingCompletion) -> u8 {
    match pending {
        PendingCompletion::Normal => 0,
        PendingCompletion::Return => 1,
        PendingCompletion::Throw { .. } => 2,
    }
}

fn relation_tag(relation: &ExceptionRelation) -> u8 {
    match relation {
        ExceptionRelation::Replaces { .. } => 0,
        ExceptionRelation::Suppresses { .. } => 1,
        ExceptionRelation::Rethrows { .. } => 2,
        ExceptionRelation::Original => 3,
    }
}

fn type_tag(ty: &ExceptionType) -> String {
    match ty {
        ExceptionType::Named(name) => name.to_lowercase(),
        ExceptionType::Unknown { .. } => "<unknown>".to_string(),
    }
}

/// Deduplication key. Two states are merged only when every field the future
/// can observe agrees — including live value versions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StateSignature {
    frames: Vec<(SymbolId, usize, Option<usize>, Vec<RegionId>)>,
    completion: Vec<(u8, ResumeTarget)>,
    exception: Option<(String, SymbolId, u32, u8)>,
    loops: Vec<((SymbolId, usize), usize)>,
    /// Guards taken along this path.
    branches: Vec<usize>,
    values: Vec<(u64, u32)>,
}

enum Next {
    /// Keep exploring this state.
    Step,
    /// Finished: emit the slice.
    Done(SliceStatus),
}

/// Explores execution flow forward from an entry function.
pub struct FlowExplorer<'g> {
    graph: &'g GraphIndex,
    budget: ExplorationBudget,
    cache: FlowCache,
    resolver: HandlerResolver,
    stats: ExplorationStats,
}

/// Record a global cap on a slice without duplicating entries.
fn mark_partial(slice: &mut ExecutionSlice, reason: PartialReason) {
    slice.status = SliceStatus::Partial { reason };
    slice.completeness.complete = false;
    if !slice.completeness.reasons.contains(&reason) {
        slice.completeness.reasons.push(reason);
    }
    if !slice.completeness.limits.hit.contains(&reason) {
        slice.completeness.limits.hit.push(reason);
    }
}

impl<'g> FlowExplorer<'g> {
    pub fn new(graph: &'g GraphIndex, budget: ExplorationBudget) -> Self {
        let hierarchy = TypeHierarchy::build(&graph.symbols);
        let resolver = HandlerResolver::new(hierarchy);
        FlowExplorer {
            graph,
            budget,
            cache: FlowCache::new(),
            resolver,
            stats: ExplorationStats::default(),
        }
    }

    /// Explore from `entry` and return the richest slice within budget.
    pub async fn explore(&mut self, entry: SymbolId) -> Result<ExecutionSlice, Error> {
        let mut slices = self.explore_paths(entry).await?;
        Ok(if slices.is_empty() {
            ExecutionSlice::empty(entry)
        } else {
            slices.remove(0)
        })
    }

    /// Explore from `entry` and return every distinct finished path, richest first.
    pub async fn explore_paths(&mut self, entry: SymbolId) -> Result<Vec<ExecutionSlice>, Error> {
        let data = self.cache.entry(entry, self.graph).await?;
        let symbol = self
            .graph
            .symbols
            .get(&entry)
            .ok_or_else(|| Error::Invalid(format!("symbol id {entry} not found")))?
            .clone();

        let mut initial = FlowState::new(entry, data);
        initial.steps.push(SliceStep {
            kind: SliceStepKind::Enter,
            func: entry,
            symbol: entry,
            symbol_name: symbol.name.clone(),
            file: symbol.file.clone(),
            line: symbol.line,
            call_site: None,
            depth: 1,
            provenance: Provenance {
                via: None,
                symbol: entry,
                line: symbol.line,
            },
        });

        let mut work: VecDeque<FlowState> = VecDeque::from([initial]);
        let mut seen: HashSet<StateSignature> = HashSet::new();
        let mut finished: Vec<FlowState> = Vec::new();
        let mut stop_reason: Option<PartialReason> = None;

        while let Some(mut state) = work.pop_front() {
            if self.stats.states_explored >= self.budget.max_states
                || self.stats.steps_total >= self.budget.max_steps
            {
                stop_reason = Some(PartialReason::Budget);
                finished.push(state);
                break;
            }
            if state.frames.len() > self.budget.max_depth {
                state.partial.get_or_insert(PartialReason::DepthLimit);
                finished.push(state);
                continue;
            }

            // Terminal states all share an empty frame stack; deduplicating them
            // against each other would drop whole branch arms.
            if state.frames.is_empty() {
                finished.push(state);
                continue;
            }

            let signature = state.signature();
            if !seen.insert(signature) {
                self.stats.states_deduped += 1;
                continue;
            }

            self.stats.states_explored += 1;
            self.stats.frames_peak = self.stats.frames_peak.max(state.frames.len());
            self.stats.steps_total += 1;

            match self.step(&mut state, &mut work).await? {
                Next::Step => work.push_back(state),
                Next::Done(status) => {
                    state.partial = match (state.partial, status.clone()) {
                        (Some(reason), _) => Some(reason),
                        (None, SliceStatus::Partial { reason }) => Some(reason),
                        (None, SliceStatus::Complete) => None,
                    };
                    finished.push(state);
                }
            }
        }

        finished.sort_by_key(|s| {
            let complete = s.partial.is_none();
            let calls = s.calls.len();
            let steps = s.steps.len();
            (
                std::cmp::Reverse(complete),
                std::cmp::Reverse(calls),
                std::cmp::Reverse(steps),
            )
        });

        let mut slices: Vec<ExecutionSlice> = finished
            .into_iter()
            .map(|state| {
                let mut slice = self.to_slice(entry, state);
                if let Some(reason) = stop_reason {
                    mark_partial(&mut slice, reason);
                }
                slice
            })
            .collect();

        if slices.is_empty() {
            let mut empty = ExecutionSlice::empty(entry);
            if let Some(reason) = stop_reason {
                mark_partial(&mut empty, reason);
            }
            slices.push(empty);
        }
        Ok(slices)
    }

    /// Explore from multiple start symbols (e.g., callers for backward reachability).
    /// Returns all distinct finished paths, richest first. Callers that want only
    /// paths reaching a goal symbol filter the returned slices.
    pub async fn explore_from_starts(
        &mut self,
        starts: Vec<SymbolId>,
    ) -> Result<Vec<ExecutionSlice>, Error> {
        let mut all_slices = Vec::new();
        let mut seen_signatures: HashSet<StateSignature> = HashSet::new();

        for start in starts {
            let data = self.cache.entry(start, self.graph).await?;
            let symbol = self
                .graph
                .symbols
                .get(&start)
                .ok_or_else(|| Error::Invalid(format!("symbol id {start} not found")))?
                .clone();

            let mut initial = FlowState::new(start, data);
            initial.steps.push(SliceStep {
                kind: SliceStepKind::Enter,
                func: start,
                symbol: start,
                symbol_name: symbol.name.clone(),
                file: symbol.file.clone(),
                line: symbol.line,
                call_site: None,
                depth: 1,
                provenance: Provenance {
                    via: None,
                    symbol: start,
                    line: symbol.line,
                },
            });

            let mut work: VecDeque<FlowState> = VecDeque::from([initial]);
            let mut finished: Vec<FlowState> = Vec::new();
            let mut stop_reason: Option<PartialReason> = None;

            while let Some(mut state) = work.pop_front() {
                if self.stats.states_explored >= self.budget.max_states
                    || self.stats.steps_total >= self.budget.max_steps
                {
                    stop_reason = Some(PartialReason::Budget);
                    finished.push(state);
                    break;
                }
                if state.frames.len() > self.budget.max_depth {
                    state.partial.get_or_insert(PartialReason::DepthLimit);
                    finished.push(state);
                    continue;
                }

                // Terminal states all share an empty frame stack; deduplicating them
                // against each other would drop whole branch arms.
                if state.frames.is_empty() {
                    finished.push(state);
                    continue;
                }

                let signature = state.signature();
                if !seen_signatures.insert(signature) {
                    self.stats.states_deduped += 1;
                    continue;
                }

                self.stats.states_explored += 1;
                self.stats.frames_peak = self.stats.frames_peak.max(state.frames.len());
                self.stats.steps_total += 1;

                match self.step(&mut state, &mut work).await? {
                    Next::Step => work.push_back(state),
                    Next::Done(status) => {
                        state.partial = match (state.partial, status.clone()) {
                            (Some(reason), _) => Some(reason),
                            (None, SliceStatus::Partial { reason }) => Some(reason),
                            (None, SliceStatus::Complete) => None,
                        };
                        finished.push(state);
                    }
                }
            }

            finished.sort_by_key(|s| {
                let complete = s.partial.is_none();
                let calls = s.calls.len();
                let steps = s.steps.len();
                (
                    std::cmp::Reverse(complete),
                    std::cmp::Reverse(calls),
                    std::cmp::Reverse(steps),
                )
            });

            let mut slices: Vec<ExecutionSlice> = finished
                .into_iter()
                .map(|state| {
                    let mut slice = self.to_slice(start, state);
                    if let Some(reason) = stop_reason {
                        mark_partial(&mut slice, reason);
                    }
                    slice
                })
                .collect();

            if slices.is_empty() {
                let mut empty = ExecutionSlice::empty(start);
                if let Some(reason) = stop_reason {
                    mark_partial(&mut empty, reason);
                }
                slices.push(empty);
            }

            all_slices.extend(slices);
        }

        // Sort all slices by richness
        all_slices.sort_by_key(|s| {
            let complete = s.completeness.complete;
            let calls = s.calls.len();
            let steps = s.steps.len();
            (
                std::cmp::Reverse(complete),
                std::cmp::Reverse(calls),
                std::cmp::Reverse(steps),
            )
        });

        Ok(all_slices)
    }

    #[allow(clippy::needless_pass_by_value)]
    fn to_slice(&self, entry: SymbolId, state: FlowState) -> ExecutionSlice {
        let status = match state.partial {
            Some(reason) => SliceStatus::Partial { reason },
            None => SliceStatus::Complete,
        };
        let hit: Vec<PartialReason> = state.partial.into_iter().collect();
        let completeness = FlowCompleteness {
            limits: FlowLimits {
                max_states: self.budget.max_states,
                max_steps: self.budget.max_steps,
                max_depth: self.budget.max_depth,
                max_loop_iter: self.budget.max_loop_iter,
                max_paths: 0,
                hit: hit.clone(),
            },
            complete: hit.is_empty(),
            reasons: hit,
        };
        ExecutionSlice {
            entry,
            steps: state.steps,
            evidence: state.evidence,
            status,
            calls: state.calls,
            returns: state.returns,
            exceptions: state.exceptions,
            stats: self.stats,
            completeness,
        }
    }

    /// Advance the state by one transition.
    async fn step(
        &mut self,
        state: &mut FlowState,
        work: &mut VecDeque<FlowState>,
    ) -> Result<Next, Error> {
        if state.frames.is_empty() {
            return Ok(Next::Done(SliceStatus::Complete));
        }

        // Resume unwinding that ran out of frames in a callee.
        if let Some(exc) = state.unwinding {
            if self.unwind_in_frame(state, exc).await? {
                return Ok(Next::Step);
            }
            return Ok(Next::Done(SliceStatus::Complete));
        }

        let Some(frame) = state.top() else {
            return Ok(Next::Done(SliceStatus::Complete));
        };
        let pos = frame.pos;

        if pos >= frame.data.chain.len() {
            self.complete_frame(state);
            return Ok(Next::Step);
        }
        let elem = frame.data.chain[pos];

        // A self id at a non-entry position is a plain statement placeholder,
        // not a recursive call. Recording it as a Call invents a call site.
        if elem >= 100 && elem == frame.func {
            self.on_plain(state, pos);
            return Ok(Next::Step);
        }

        match elem {
            MARKER_CALL_ENTER => self.on_call(state, work, pos).await?,
            MARKER_CALL_EXIT => self.on_call_exit(state, pos),
            MARKER_RETURN => self.on_return(state, work, pos),
            MARKER_THROW => self.on_throw(state, work, pos),
            MARKER_TRY_START => self.on_try_start(state, pos),
            MARKER_TRY_END => self.on_try_end(state, work, pos),
            MARKER_CATCH_START => self.on_catch_start(state, pos),
            MARKER_BRANCH_END => self.on_branch_end(state, work, pos),
            MARKER_FINALLY_START => self.on_finally_start(state, pos),
            MARKER_FINALLY_END => self.on_finally_end(state, work, pos).await?,
            MARKER_IF_TRUE => self.on_if_true(state, work, pos),
            MARKER_IF_FALSE => self.on_if_false(state, pos),
            MARKER_LOOP => self.on_loop(state, pos),
            MARKER_LOOP_BACK => self.on_loop_back(state, pos),
            MARKER_BREAK => self.on_break(state, pos),
            MARKER_CONTINUE => self.on_continue(state, pos),
            MARKER_SWITCH_START => self.on_switch_start(state, work, pos),
            MARKER_SWITCH_CASE => self.on_plain(state, pos),
            MARKER_SWITCH_CLOSE => self.on_plain(state, pos),
            _ if elem < 100 => self.on_plain(state, pos),
            _ => self.on_callee_element(state, pos, elem),
        }
        Ok(Next::Step)
    }

    // ── calls ──

    /// Dispatch a call site.
    ///
    /// Ingestion leaves the chain slot at `0` for hierarchy fan-out and stores
    /// the implementers in the call record's `candidates`. Descending on `0`
    /// would skip every implementation and still report `Complete`, so:
    ///
    /// - a resolved slot descends directly (unchanged path);
    /// - a `0` slot with candidates forks one state per implementer;
    /// - an unresolved *dynamic* site marks the slice partial.
    async fn on_call(
        &mut self,
        state: &mut FlowState,
        work: &mut VecDeque<FlowState>,
        pos: usize,
    ) -> Result<(), Error> {
        let (callee, data) = {
            let frame = state.top().expect("frame");
            (
                frame.data.chain.get(pos + 1).copied().unwrap_or(0),
                frame.data.clone(),
            )
        };
        let meta = data.calls.get(&(pos + 1)).cloned();

        if callee != 0 {
            return self.record_call(state, pos, callee, meta.as_ref()).await;
        }

        let Some(meta) = meta else {
            return self.record_call(state, pos, 0, None).await;
        };
        if !meta.candidates.is_empty() {
            return self.fork_call(state, work, pos, &meta).await;
        }
        if matches!(
            meta.resolved_via,
            ResolutionKind::HierarchyFanOut | ResolutionKind::UnresolvedDynamic
        ) {
            state
                .partial
                .get_or_insert(PartialReason::UnresolvedDispatch);
        }
        self.record_call(state, pos, 0, Some(&meta)).await
    }

    /// One state per implementer of a hierarchy fan-out call site.
    async fn fork_call(
        &mut self,
        state: &mut FlowState,
        work: &mut VecDeque<FlowState>,
        pos: usize,
        meta: &CallMeta,
    ) -> Result<(), Error> {
        let mut candidates = meta.candidates.clone();
        candidates.sort_unstable();
        candidates.dedup();

        let mut forks: Vec<FlowState> = Vec::with_capacity(candidates.len());
        for (idx, candidate) in candidates.into_iter().enumerate() {
            let mut fork = state.clone();
            // Each implementer is a distinct decision. Without the index the
            // arms converge back at the caller and dedup would drop all but
            // one, losing its callee's steps.
            fork.branch_path.extend([pos, idx]);
            self.record_call(&mut fork, pos, candidate, Some(meta))
                .await?;
            forks.push(fork);
        }

        if let Some(first) = forks.drain(..1).next() {
            *state = first;
        }
        work.extend(forks);
        Ok(())
    }

    /// Record the Call transition for `callee` and descend into it when its
    /// chain is available.
    async fn record_call(
        &mut self,
        state: &mut FlowState,
        pos: usize,
        callee: SymbolId,
        meta: Option<&CallMeta>,
    ) -> Result<(), Error> {
        let caller = state.top().expect("frame").func;
        let data = state.top().expect("frame").data.clone();
        let into_var = meta.and_then(|m| m.into_var.clone());
        let line = meta.map(|m| m.line).unwrap_or(0);
        let call_site = CallSiteRef {
            caller,
            callee,
            chain_pos: pos + 1,
            line,
            into_var: into_var.clone(),
        };

        let descendant = self.descend_target(state, callee).await?;
        let depth = state.depth() + 1;
        // An unresolved call has no symbol: keep the record's name so the step
        // still says what was called (`cleanup`, `ereport`, ...).
        let symbol_name = if callee == 0 {
            meta.map(|m| m.name.clone()).unwrap_or_default()
        } else {
            self.symbol_name(callee)
        };
        let file = if callee == 0 {
            self.graph
                .symbols
                .get(&caller)
                .map(|s| s.file.clone())
                .unwrap_or_default()
        } else {
            self.graph
                .symbols
                .get(&callee)
                .map(|s| s.file.clone())
                .unwrap_or_default()
        };

        state.steps.push(SliceStep {
            kind: SliceStepKind::Call,
            func: caller,
            symbol: callee,
            symbol_name,
            file,
            line,
            call_site: Some(call_site.clone()),
            depth,
            provenance: Provenance {
                via: Some(call_site.clone()),
                symbol: caller,
                line,
            },
        });
        state.calls.push(call_site.clone());
        state
            .evidence
            .push(self.call_evidence(state, &data, pos, callee, &call_site));

        match descendant {
            Some(callee_data) => {
                let caller_frame = state.top_mut().expect("frame");
                caller_frame.pos = pos + 2;
                state.frames.push(CallFrame::new(callee, callee_data));
            }
            None => {
                let caller_frame = state.top_mut().expect("frame");
                caller_frame.pos = pos + 2;
            }
        }
        Ok(())
    }

    /// Build evidence for a call transition: argument dependencies and inferred
    /// transformations. Arguments that are not identifiable locals contribute no
    /// `ValueId` — a visible gap beats a fabricated equality.
    fn call_evidence(
        &self,
        state: &FlowState,
        data: &FlowData,
        pos: usize,
        callee: SymbolId,
        call_site: &CallSiteRef,
    ) -> TransitionEvidence {
        let mut data_dependencies: SmallVec<[ValueId; 4]> = SmallVec::new();
        let mut transformations: SmallVec<[Transformation; 2]> = SmallVec::new();
        let meta = data.calls.get(&(pos + 1));
        if let Some(meta) = meta {
            if let Some(scope) = self.graph.function_scope(call_site.caller) {
                for arg in &meta.args {
                    if let Some(binding) = resolve_argument(arg, &scope)
                        && let Some(value) = state.values.read(&binding)
                    {
                        data_dependencies.push(value);
                    }
                }
            }
            if let Some(t) = infer_transformation(&meta.name, meta.effect, &meta.name, meta.line) {
                transformations.push(t);
            }
        }
        TransitionEvidence {
            source: pos,
            target: callee,
            kind: SliceStepKind::Call,
            condition: data.calls.get(&(pos + 1)).and_then(|m| m.condition.clone()),
            data_dependencies,
            transformations,
            exception_context: state.exception.map(|i| state.exceptions[i].id),
        }
    }

    async fn descend_target(
        &mut self,
        state: &FlowState,
        callee: SymbolId,
    ) -> Result<Option<Arc<FlowData>>, Error> {
        if callee == 0 || callee < 100 {
            return Ok(None);
        }
        let Some(symbol) = self.graph.symbols.get(&callee) else {
            return Ok(None);
        };
        if !matches!(
            symbol.kind,
            codegraph_core::SymbolKind::Function | codegraph_core::SymbolKind::Method
        ) {
            return Ok(None);
        }
        // Recursion: never re-descend into a function already on the stack.
        if state.frames.iter().any(|f| f.func == callee) {
            return Ok(None);
        }
        let data = match self.cache.get(callee, self.graph).await? {
            Some(data) => data,
            None => return Ok(None),
        };
        if data.chain.len() <= 1 {
            return Ok(None);
        }
        Ok(Some(data))
    }

    fn on_call_exit(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let caller = frame.func;
        // The callee slot is the element right before CALL_EXIT.
        let callee = frame
            .data
            .chain
            .get(pos.wrapping_sub(1))
            .copied()
            .unwrap_or(0);
        let meta = frame.data.calls.get(&(pos - 1));
        let into_var = meta.and_then(|m| m.into_var.clone());
        let line = meta.map(|m| m.line).unwrap_or(0);
        let call_site = CallSiteRef {
            caller,
            callee,
            chain_pos: pos - 1,
            line,
            into_var,
        };
        let symbol = self.graph.symbols.get(&callee);
        let depth = state.depth();
        let symbol_name = if callee == 0 {
            meta.map(|m| m.name.clone()).unwrap_or_default()
        } else {
            self.symbol_name(callee)
        };
        let file = symbol
            .map(|s| s.file.clone())
            .or_else(|| self.graph.symbols.get(&caller).map(|s| s.file.clone()))
            .unwrap_or_default();
        state.steps.push(SliceStep {
            kind: SliceStepKind::Return,
            func: callee,
            symbol: callee,
            symbol_name,
            file,
            line,
            call_site: Some(call_site.clone()),
            depth,
            provenance: Provenance {
                via: Some(call_site.clone()),
                symbol: caller,
                line,
            },
        });
        state.returns.push(ReturnBinding {
            caller,
            callee,
            call_site,
        });
        if let Some(frame) = state.top_mut() {
            frame.pos = pos + 1;
        }
    }

    /// A bare callee element that was reached without CALL_ENTER wrapper.
    fn on_callee_element(&mut self, state: &mut FlowState, pos: usize, elem: u64) {
        let Some(frame) = state.top() else { return };
        let caller = frame.func;
        let meta = frame.data.calls.get(&pos);
        let line = meta.map(|m| m.line).unwrap_or(0);
        let symbol = self.graph.symbols.get(&elem);
        let file = symbol
            .map(|s| s.file.clone())
            .or_else(|| self.graph.symbols.get(&caller).map(|s| s.file.clone()))
            .unwrap_or_default();
        let depth = state.depth() + 1;
        let call_site = CallSiteRef {
            caller,
            callee: elem,
            chain_pos: pos,
            line,
            into_var: meta.and_then(|m| m.into_var.clone()),
        };
        state.steps.push(SliceStep {
            kind: SliceStepKind::Call,
            func: caller,
            symbol: elem,
            symbol_name: if elem == 0 {
                meta.map(|m| m.name.clone()).unwrap_or_default()
            } else {
                self.symbol_name(elem)
            },
            file,
            line,
            call_site: Some(call_site.clone()),
            depth,
            provenance: Provenance {
                via: Some(call_site.clone()),
                symbol: caller,
                line,
            },
        });
        state.calls.push(call_site);
        if let Some(frame) = state.top_mut() {
            if elem == 0 {
                // Unresolved library call: name only.
                frame.pos = pos + 1;
            } else {
                frame.pos = pos + 1;
            }
        }
    }

    // ── returns ──

    fn on_return(&mut self, state: &mut FlowState, _work: &mut VecDeque<FlowState>, pos: usize) {
        if let Some(region) = self.pending_finally_region(state, pos) {
            self.enter_finally(
                state,
                region,
                PendingCompletion::Return,
                ResumeTarget::ReturnFromFunction,
            );
            return;
        }
        self.complete_frame(state);
    }

    /// Pop the top frame, emitting Return when it is the entry function.
    fn complete_frame(&mut self, state: &mut FlowState) {
        let Some(frame) = state.frames.pop() else {
            return;
        };
        if state.frames.is_empty() {
            let symbol = self.graph.symbols.get(&frame.func);
            let depth = 1;
            state.steps.push(SliceStep {
                kind: SliceStepKind::Return,
                func: frame.func,
                symbol: frame.func,
                symbol_name: self.symbol_name(frame.func),
                file: symbol.map(|s| s.file.clone()).unwrap_or_default(),
                line: symbol.map(|s| s.line).unwrap_or(0),
                call_site: None,
                depth,
                provenance: Provenance {
                    via: None,
                    symbol: frame.func,
                    line: symbol.map(|s| s.line).unwrap_or(0),
                },
            });
        }
    }

    /// Innermost open region of the top frame that has an unexecuted finally.
    fn pending_finally_region(&self, state: &FlowState, pos: usize) -> Option<RegionId> {
        let frame = state.top()?;
        for &region_id in frame.regions.iter().rev() {
            let Some(region) = frame.data.region(region_id) else {
                continue;
            };
            let Some(finally) = &region.finally else {
                continue;
            };
            if pos < finally.start && !state.completed_finallys.contains(&region_id) {
                return Some(region_id);
            }
        }
        None
    }

    // ── exceptions ──

    fn on_throw(&mut self, state: &mut FlowState, _work: &mut VecDeque<FlowState>, pos: usize) {
        let (func, label, call_site, depth) = {
            let Some(frame) = state.top() else { return };
            (
                frame.func,
                frame.data.labels.get(&pos).cloned(),
                frame.call_site.clone(),
                state.depth(),
            )
        };
        let ty = match label.as_deref().and_then(|l| l.strip_prefix("throw")) {
            Some(name) if !name.trim().is_empty() => ExceptionType::Named(name.trim().to_string()),
            _ => ExceptionType::Unknown {
                expr: label.clone(),
            },
        };
        let symbol = self.graph.symbols.get(&func).cloned();
        let file = symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default();
        let line = symbol.as_ref().map(|s| s.line).unwrap_or(0);
        let record = ExceptionRecord {
            id: state.exceptions.len() as u64 + 1,
            ty,
            origin: Origin {
                symbol: func,
                file: file.clone(),
                line,
                call_site: call_site.clone(),
            },
            propagation: Vec::new(),
            relation: ExceptionRelation::Original,
            handler: None,
        };
        state.exceptions.push(record);
        let id = state.exceptions.len() - 1;

        state.steps.push(SliceStep {
            kind: SliceStepKind::Throw,
            func,
            symbol: func,
            symbol_name: self.symbol_name(func),
            file: file.clone(),
            line,
            call_site: call_site.clone(),
            depth,
            provenance: Provenance {
                via: call_site,
                symbol: func,
                line,
            },
        });
        state.exception = Some(id);
        state.unwinding = Some(id);
        self.stats.exceptions_raised += 1;
    }

    /// Try to handle the in-flight exception in the current top frame.
    /// Returns `false` when the stack is exhausted.
    async fn unwind_in_frame(&mut self, state: &mut FlowState, exc: usize) -> Result<bool, Error> {
        let thrown = match &state.exceptions[exc].ty {
            ExceptionType::Named(name) => Some(name.clone()),
            ExceptionType::Unknown { .. } => None,
        };

        let (resolution, open_regions, data) = {
            let Some(frame) = state.top() else {
                return Ok(false);
            };
            let resolution = self
                .resolver
                .resolve(thrown.as_deref(), &frame.regions, &frame.data);
            (resolution, frame.regions.clone(), frame.data.clone())
        };

        // Innermost-open-first list of regions with an unexecuted finally that
        // the exception must cross before reaching its handler (or the caller).
        let matched_region = match &resolution {
            HandlerResolution::Matched(m) => Some(m.region),
            _ => None,
        };

        // Finally bodies to run before the handler, innermost first.
        let mut crossed_finallys: Vec<(RegionId, usize)> = Vec::new();
        for &region_id in open_regions.iter().rev() {
            if Some(region_id) == matched_region {
                // A region whose own catch matches is not crossed: its catch
                // runs first, and its finally afterwards via the normal-exit rule.
                break;
            }
            if state.completed_finallys.contains(&region_id) {
                continue;
            }
            let Some(region) = data.region(region_id) else {
                continue;
            };
            if let Some(finally) = &region.finally {
                crossed_finallys.push((region_id, finally.start));
            }
        }

        if let Some((first_region, first_start)) = crossed_finallys.first().copied() {
            // Resolve the destination before any finally runs, then chain the
            // crossed regions so the innermost body runs first and control lands
            // on the handler that was already chosen.
            let resume = match &resolution {
                HandlerResolution::Matched(m) => ResumeTarget::EnterCatch {
                    handler_pos: m.handler_pos,
                },
                _ => ResumeTarget::PropagateException,
            };
            // `crossed_finallys` is innermost-first, so each entry resumes at
            // the next crossed body and the outermost entry lands on the
            // already-resolved handler.
            let mut completions: Vec<CompletionFrame> = Vec::new();
            for (idx, (region_id, _)) in crossed_finallys.iter().enumerate() {
                let resume = if idx + 1 == crossed_finallys.len() {
                    resume.clone()
                } else {
                    ResumeTarget::ContinueAt(crossed_finallys[idx + 1].1)
                };
                completions.push(CompletionFrame {
                    pending: PendingCompletion::Throw { exception: exc },
                    resume,
                    origin_region: *region_id,
                });
            }
            for completion in completions {
                state.completion.push(completion);
            }
            {
                let frame = state.top_mut().expect("frame");
                for (region_id, _) in crossed_finallys.iter() {
                    frame.regions.retain(|r| r != region_id);
                }
                frame.pos = first_start;
            }
            state.completed_finallys.push(first_region);
            // The completion frame carries the exception from here on; leaving
            // `unwinding` set would re-enter resolution instead of running the
            // finally body.
            state.unwinding = None;
            return Ok(true);
        }

        match resolution {
            HandlerResolution::Matched(m) => {
                state.exceptions[exc].handler = Some(m.region);
                self.emit_catch(state);
                let frame = state.top_mut().expect("frame");
                frame.pos = m.handler_pos + 1;
                frame.regions.retain(|r| *r != m.region);
                state.unwinding = None;
                state.exception = None;
                Ok(true)
            }
            HandlerResolution::NoMatch | HandlerResolution::Indeterminate { .. } => {
                // An unmatched clause in an intermediate frame is a normal hop
                // outward: only the frame that finally gives up (or the outer
                // frame with no callers left) makes the slice indeterminate.
                let indeterminate = matches!(resolution, HandlerResolution::Indeterminate { .. });
                self.unwind_to_caller(state, exc);
                if state.frames.is_empty() {
                    if indeterminate {
                        state
                            .partial
                            .get_or_insert(PartialReason::IndeterminateHandler);
                    }
                    let symbol = self.graph.symbols.get(&self.last_unwound(state)).cloned();
                    let (id, name, file, line) = match &symbol {
                        Some(s) => (s.id, s.name.clone(), s.file.clone(), s.line),
                        None => (0, String::new(), String::new(), 0),
                    };
                    state.steps.push(SliceStep {
                        kind: SliceStepKind::Uncaught,
                        func: id,
                        symbol: id,
                        symbol_name: name,
                        file,
                        line,
                        call_site: None,
                        depth: 1,
                        provenance: Provenance {
                            via: None,
                            symbol: id,
                            line,
                        },
                    });
                    state.unwinding = None;
                    return Ok(false);
                }
                state.unwinding = Some(exc);
                Ok(true)
            }
        }
    }

    fn current_func(&self, state: &FlowState) -> SymbolId {
        state.top().map(|f| f.func).unwrap_or(0)
    }

    fn symbol_name(&self, id: SymbolId) -> String {
        self.graph
            .symbols
            .get(&id)
            .map(|s| s.name.clone())
            .unwrap_or_default()
    }

    /// Record the catch transition for the current frame.
    fn emit_catch(&self, state: &mut FlowState) {
        let func = self.current_func(state);
        let symbol = self.graph.symbols.get(&func).cloned();
        let (id, name, file, line) = match &symbol {
            Some(s) => (s.id, s.name.clone(), s.file.clone(), s.line),
            None => (0, String::new(), String::new(), 0),
        };
        state.steps.push(SliceStep {
            kind: SliceStepKind::Catch,
            func: id,
            symbol: id,
            symbol_name: name,
            file,
            line,
            call_site: None,
            depth: state.depth(),
            provenance: Provenance {
                via: None,
                symbol: id,
                line,
            },
        });
    }

    fn last_unwound(&self, state: &FlowState) -> SymbolId {
        state
            .exceptions
            .last()
            .map(|e| e.origin.symbol)
            .unwrap_or(0)
    }

    /// Pop frames without a handler and record provenance for each hop.
    fn unwind_to_caller(&mut self, state: &mut FlowState, exc: usize) {
        if let Some(frame) = state.frames.pop() {
            let symbol = self.graph.symbols.get(&frame.func);
            let line = symbol.map(|s| s.line).unwrap_or(0);
            state.exceptions[exc].propagation.push(Provenance {
                via: frame.call_site.clone(),
                symbol: frame.func,
                line,
            });
            let depth = state.depth().max(1);
            state.steps.push(SliceStep {
                kind: SliceStepKind::Unwind,
                func: frame.func,
                symbol: frame.func,
                symbol_name: self.symbol_name(frame.func),
                file: symbol.map(|s| s.file.clone()).unwrap_or_default(),
                line,
                call_site: frame.call_site.clone(),
                depth,
                provenance: Provenance {
                    via: frame.call_site.clone(),
                    symbol: frame.func,
                    line,
                },
            });
        }
    }

    // ── try / catch / finally ──

    fn on_try_start(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let Some(&region_id) = frame.data.region_of.get(&pos) else {
            return;
        };
        {
            let frame = state.top_mut().expect("frame");
            if !frame.regions.contains(&region_id) {
                frame.regions.push(region_id);
            }
            frame.pos = pos + 1;
        }
    }

    fn on_try_end(&mut self, state: &mut FlowState, _work: &mut VecDeque<FlowState>, pos: usize) {
        let Some(frame) = state.top() else { return };
        let Some(&region_id) = frame.data.region_of.get(&pos) else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let Some(region) = frame.data.region(region_id) else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let finally = region.finally.clone();
        let span_end = region.span_end;

        // Normal completion runs the finally before leaving the statement.
        if let Some(finally) = finally
            && !state.completed_finallys.contains(&region_id)
        {
            state.completion.push(CompletionFrame {
                pending: PendingCompletion::Normal,
                resume: ResumeTarget::ContinueAt(span_end),
                origin_region: region_id,
            });
            let frame = state.top_mut().expect("frame");
            frame.regions.retain(|r| *r != region_id);
            frame.pos = finally.start;
            return;
        }
        let frame = state.top_mut().expect("frame");
        frame.regions.retain(|r| *r != region_id);
        frame.pos = span_end;
    }

    fn on_catch_start(&mut self, state: &mut FlowState, pos: usize) {
        // Reached sequentially (no exception): skip this clause.
        let Some(frame) = state.top() else { return };
        let Some(&region_id) = frame.data.region_of.get(&pos) else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let Some(region) = frame.data.region(region_id) else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let span_end = region.span_end;
        state.top_mut().expect("frame").pos = span_end;
    }

    fn on_branch_end(
        &mut self,
        state: &mut FlowState,
        _work: &mut VecDeque<FlowState>,
        pos: usize,
    ) {
        let Some(frame) = state.top() else { return };
        let region_id = frame
            .data
            .regions
            .iter()
            .find(|r| r.catches.iter().any(|c| c.end == pos))
            .map(|r| r.id);
        let Some(region_id) = region_id else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let Some(region) = frame.data.region(region_id) else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let finally = region.finally.clone();
        let span_end = region.span_end;
        if let Some(finally) = finally
            && !state.completed_finallys.contains(&region_id)
        {
            state.completion.push(CompletionFrame {
                pending: PendingCompletion::Normal,
                resume: ResumeTarget::ContinueAt(span_end),
                origin_region: region_id,
            });
            let frame = state.top_mut().expect("frame");
            frame.regions.retain(|r| *r != region_id);
            frame.pos = finally.start;
            return;
        }
        let frame = state.top_mut().expect("frame");
        frame.regions.retain(|r| *r != region_id);
        frame.pos = span_end;
    }

    fn on_finally_start(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let region_id = frame
            .data
            .regions
            .iter()
            .find(|r| r.finally.as_ref().is_some_and(|f| f.start == pos))
            .map(|r| r.id);
        let Some(region_id) = region_id else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let finally = frame.data.region(region_id).and_then(|r| r.finally.clone());
        let Some(finally) = finally else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };

        let symbol = self.graph.symbols.get(&self.current_func(state)).cloned();
        state.steps.push(SliceStep {
            kind: SliceStepKind::FinallyEnter,
            func: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol_name: symbol.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
            line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            call_site: None,
            depth: state.depth(),
            provenance: Provenance {
                via: None,
                symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            },
        });

        // Control reaches FINALLY_START either because an exit already pushed a
        // completion for this region (throw/return path) or by falling through
        // the body. Only the fall-through case needs a fresh Normal completion;
        // pushing another one would pop the pending throw/return at FINALLY_END.
        let already_pending = state
            .completion
            .last()
            .is_some_and(|c| c.origin_region == region_id);
        if !already_pending {
            state.completion.push(CompletionFrame {
                pending: PendingCompletion::Normal,
                resume: ResumeTarget::ContinueAt(finally.end + 1),
                origin_region: region_id,
            });
        }
        state.completed_finallys.push(region_id);
        state.top_mut().expect("frame").pos = pos + 1;
    }

    async fn on_finally_end(
        &mut self,
        state: &mut FlowState,
        _work: &mut VecDeque<FlowState>,
        pos: usize,
    ) -> Result<(), Error> {
        let symbol = self.graph.symbols.get(&self.current_func(state)).cloned();
        state.steps.push(SliceStep {
            kind: SliceStepKind::FinallyExit,
            func: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol_name: symbol.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
            line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            call_site: None,
            depth: state.depth(),
            provenance: Provenance {
                via: None,
                symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            },
        });
        let Some(completion) = state.completion.pop() else {
            state.top_mut().expect("frame").pos = pos + 1;
            return Ok(());
        };
        match completion.resume {
            ResumeTarget::ContinueAt(target) => {
                if let Some(frame) = state.top_mut() {
                    frame.pos = target;
                }
            }
            ResumeTarget::ReturnFromFunction => {
                self.complete_frame(state);
            }
            ResumeTarget::EnterCatch { handler_pos } => {
                // The destination was resolved before the finally ran; record
                // the catch transition here and jump into the clause body.
                self.emit_catch(state);
                if let Some(frame) = state.top_mut() {
                    frame.pos = handler_pos + 1;
                }
                state.unwinding = None;
                state.exception = None;
            }
            ResumeTarget::PropagateException => {
                // Resume the exception this finally was guarding: re-run
                // resolution in this frame first, then fall back to the caller.
                let exc = match &completion.pending {
                    PendingCompletion::Throw { exception } => Some(*exception),
                    _ => state.unwinding,
                };
                if let Some(exc) = exc {
                    state.unwinding = Some(exc);
                    let handled = self.unwind_in_frame(state, exc).await?;
                    if !handled && state.frames.is_empty() {
                        let symbol = self.graph.symbols.get(&self.last_unwound(state)).cloned();
                        state.steps.push(SliceStep {
                            kind: SliceStepKind::Uncaught,
                            func: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                            symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                            symbol_name: symbol
                                .as_ref()
                                .map(|s| s.name.clone())
                                .unwrap_or_default(),
                            file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
                            line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                            call_site: None,
                            depth: 1,
                            provenance: Provenance {
                                via: None,
                                symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                            },
                        });
                        state.unwinding = None;
                    }
                }
            }
        }
        Ok(())
    }

    fn enter_finally(
        &mut self,
        state: &mut FlowState,
        region_id: RegionId,
        pending: PendingCompletion,
        resume: ResumeTarget,
    ) {
        let Some(frame) = state.top() else { return };
        let Some(finally) = frame.data.region(region_id).and_then(|r| r.finally.clone()) else {
            return;
        };
        state.completion.push(CompletionFrame {
            pending,
            resume,
            origin_region: region_id,
        });
        state.completed_finallys.push(region_id);
        let frame = state.top_mut().expect("frame");
        frame.regions.retain(|r| *r != region_id);
        frame.pos = finally.start;
    }

    // ── control flow ──

    fn on_if_true(&mut self, state: &mut FlowState, work: &mut VecDeque<FlowState>, pos: usize) {
        let Some(frame) = state.top() else { return };
        let chain = &frame.data.chain;
        let end = matching_branch_end(chain, pos);
        let else_pos = end.and_then(|e| find_if_false(chain, pos, e));
        let condition = frame.data.labels.get(&pos).cloned();

        if let Some(end) = end {
            let mut fork = state.clone();
            let target = else_pos.map(|p| p + 1).unwrap_or(end + 1);
            if let Some(frame) = fork.top_mut() {
                frame.pos = target;
            }
            let symbol = self.graph.symbols.get(&self.current_func(&fork)).cloned();
            fork.steps.push(SliceStep {
                kind: SliceStepKind::Branch,
                func: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                symbol_name: symbol.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
                file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                call_site: None,
                depth: fork.depth(),
                provenance: Provenance {
                    via: None,
                    symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                    line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                },
            });
            fork.evidence.push(TransitionEvidence {
                source: pos,
                target: target as u64,
                kind: SliceStepKind::Branch,
                condition: condition.clone(),
                data_dependencies: SmallVec::new(),
                transformations: SmallVec::new(),
                exception_context: None,
            });
            // Encode this arm as a distinct guard decision.
            fork.branch_path.push(pos * 2);
            work.push_back(fork);
        }

        state.branch_path.push(pos * 2 + 1);
        let symbol = self.graph.symbols.get(&self.current_func(state)).cloned();
        state.steps.push(SliceStep {
            kind: SliceStepKind::Branch,
            func: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
            symbol_name: symbol.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
            line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            call_site: None,
            depth: state.depth(),
            provenance: Provenance {
                via: None,
                symbol: symbol.as_ref().map(|s| s.id).unwrap_or(0),
                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
            },
        });
        if let Some(frame) = state.top_mut() {
            frame.pos = pos + 1;
        }
    }

    fn on_if_false(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let end = matching_branch_end(&frame.data.chain, pos);
        let target = end.map(|e| e + 1).unwrap_or(pos + 1);
        if let Some(frame) = state.top_mut() {
            frame.pos = target;
        }
    }

    fn on_loop(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let func = frame.func;
        let back = matching_loop_back(&frame.data.chain, pos).unwrap_or(pos);
        let depth = state.depth();
        let symbol = self.graph.symbols.get(&func).cloned();
        let file = symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default();
        let line = symbol.as_ref().map(|s| s.line).unwrap_or(0);
        state.steps.push(SliceStep {
            kind: SliceStepKind::Loop,
            func,
            symbol: func,
            symbol_name: self.symbol_name(func),
            file,
            line,
            call_site: None,
            depth,
            provenance: Provenance {
                via: None,
                symbol: func,
                line,
            },
        });
        state.top_mut().expect("frame").loops.push((pos, back));
        state.top_mut().expect("frame").pos = pos + 1;
        state.loop_iters.entry((func, pos)).or_insert(1);
    }

    fn on_loop_back(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let func = frame.func;
        let Some((loop_pos, back)) = frame.loops.last().copied() else {
            state.top_mut().expect("frame").pos = pos + 1;
            return;
        };
        let count = state.loop_iters.entry((func, loop_pos)).or_insert(1);
        *count += 1;
        let exhausted = *count >= self.budget.max_loop_iter;
        let frame = state.top_mut().expect("frame");
        if exhausted {
            frame.loops.pop();
            frame.pos = back + 1;
        } else {
            frame.pos = loop_pos + 1;
        }
    }

    fn on_break(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        if let Some((_, back)) = frame.loops.last().copied() {
            let frame = state.top_mut().expect("frame");
            frame.loops.pop();
            frame.pos = back + 1;
        } else if let Some(frame) = state.top_mut() {
            frame.pos = pos + 1;
        }
    }

    fn on_continue(&mut self, state: &mut FlowState, pos: usize) {
        let Some(frame) = state.top() else { return };
        let func = frame.func;
        if let Some((loop_pos, back)) = frame.loops.last().copied() {
            // `continue` skips LOOP_BACK, so it must charge the iteration cap
            // itself; otherwise a continue-driven loop never terminates.
            let count = state.loop_iters.entry((func, loop_pos)).or_insert(1);
            *count += 1;
            let exhausted = *count >= self.budget.max_loop_iter;
            let frame = state.top_mut().expect("frame");
            if exhausted {
                frame.loops.pop();
                frame.pos = back + 1;
            } else {
                frame.pos = loop_pos + 1;
            }
        } else if let Some(frame) = state.top_mut() {
            frame.pos = pos + 1;
        }
    }

    fn on_switch_start(
        &mut self,
        state: &mut FlowState,
        work: &mut VecDeque<FlowState>,
        pos: usize,
    ) {
        let Some(frame) = state.top() else { return };
        let (cases, close) = switch_layout(&frame.data.chain, pos);
        let close = close.unwrap_or(pos);
        let func = frame.func;
        let symbol = self.graph.symbols.get(&func).cloned();

        // One state per case arm: entering at SWITCH_CASE + 1 runs that case
        // body. Without the fork every path would take only the first case.
        let mut forks: Vec<FlowState> = Vec::with_capacity(cases.len());
        for (idx, &case) in cases.iter().enumerate() {
            let mut fork = state.clone();
            fork.branch_path.extend([pos * 2, idx]);
            fork.steps.push(SliceStep {
                kind: SliceStepKind::Branch,
                func,
                symbol: func,
                symbol_name: self.symbol_name(func),
                file: symbol.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
                line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                call_site: None,
                depth: fork.depth(),
                provenance: Provenance {
                    via: None,
                    symbol: func,
                    line: symbol.as_ref().map(|s| s.line).unwrap_or(0),
                },
            });
            if let Some(frame) = fork.top_mut() {
                frame.pos = case + 1;
            }
            forks.push(fork);
        }

        if let Some(first) = forks.drain(..1).next() {
            *state = first;
        } else if let Some(frame) = state.top_mut() {
            // No case at all: skip the switch.
            frame.pos = close + 1;
        }
        work.extend(forks);
    }

    fn on_plain(&mut self, state: &mut FlowState, pos: usize) {
        if let Some(frame) = state.top_mut() {
            frame.pos = pos + 1;
        }
    }
}
