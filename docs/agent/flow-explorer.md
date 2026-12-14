# Interprocedural flow explorer

The flow explorer reconstructs execution paths across function boundaries:
calls, returns, branches, loops, exceptions, stack unwinding and `finally`
completion. It powers both directions of the single MCP tool
`codegraph_explore_flow`:

- `entry_id` explores forward: what can this function reach, and through which
  transitions.
- `target_id` explores backward: callers are resolved first, then the same
  explorer runs forward from each caller and keeps the slices that reach the
  target.

`codegraph_trace_full_flow` no longer exists as a separate tool or interpreter.
`GraphIndex::trace_full_flow` remains only as a projection of the backward run
to `FullFlowPath`, for GraphQL and older API callers.

## Why one explorer

| Requirement | Shared explorer |
|---|---|
| Entry-forward exploration | Yes |
| Backward reachability | Caller walk + goal filter over the same slices |
| Interprocedural depth | `max_depth` (default 32 forward, 5 backward) |
| Exception types | superclass/subtype walk |
| Multi-catch (`A \| B`) | every type in the union |
| `finally` | regions + completion stack |
| Partial vs complete | `FlowCompleteness` plus `SliceStatus` on every slice |
| Value provenance | `TransitionEvidence` |

## Entry points

```rust
// Forward: every explored path, richest first.
let paths = index.explore_flow(entry_id, None, Some(1)).await?;

// Backward: slices that reach `target_id`, richest first.
let reaching = index.explore_flow_to(target_id, None, Some(50)).await?;
```

`None` budget uses `ExplorationBudget::default`: 20 000 states, 50 000 steps,
32 frames, 2 loop iterations.

## Budgets and status

Every slice carries `SliceStatus`:

- `Complete` — the path reached a return or an uncaught exception without
  hitting a cap.
- `Partial { reason }` — `Budget`, `DepthLimit`, `LoopCap`, `CallerDepth`,
  `PathCap`, `UnresolvedType`, `IndeterminateHandler` or `UnresolvedDispatch`.

It also carries `FlowCompleteness`: the limits used, `complete: bool`, and the
list of `reasons`. `complete` is false whenever any reason was recorded, so a
capped result cannot be read as complete. `max_paths` truncation records
`PathCap`; the backward caller walk records `CallerDepth` when a deeper caller
walk would have found more callers.

A slice is never `Complete` when the thrown type could not be resolved, when
handler resolution lacked hierarchy data, or when a dynamic-dispatch call site
has no known implementers. Those are the cases where "we found no target" and
"we cannot tell" differ. An unmatched handler in an intermediate frame is a
normal hop outward and does not downgrade the slice; only the frame that gives
up does.

## Calls and dispatch

A resolved call site descends into the callee and resumes the caller at
`CALL_ENTER + 2`. Hierarchy fan-out sites leave the chain slot at `0` and keep
the implementers in the call record, so the explorer forks one state per
implementer and explores each arm. Plain unresolved calls (library calls with no
dispatch metadata) stay leaves and do not downgrade the slice.

Each fan-out arm records a distinct branch decision, so the arms stay separate
even after they converge back at the caller. Without that, deduplication would
keep one arm and drop the other's callee steps.

## Region model

Each function's chain is parsed once into `TryRegion`s (`body`, ordered
`catches`, optional `finally`, `span_end`). The explorer keeps a per-frame stack
of open regions, which is what makes ordering implementable:

| Situation | Order |
|---|---|
| Caught by the innermost open region | catch body, then that region's `finally` |
| Caught by an outer region | inner `finally` bodies, then the outer catch, then the outer `finally` |
| Normal completion of a body | that region's `finally`, then the next statement |
| Return from inside a body | `finally` bodies of every region crossed, innermost first |

A `finally` body runs exactly once per exit: `completed_finallys` records the
regions already executed, so a sequence that reaches `FINALLY_START` directly
does not run it a second time.

## Exception semantics

`ExceptionRecord` keeps identity, origin (symbol, file, line, call site), the
propagation chain, and how it relates to the exception already in flight:

- `Replaces` — a `throw` inside a `finally` discards the pending exception. This
  is what the JVM does; it is **not** Java suppression.
- `Suppresses` — reserved for try-with-resources close-time failures.
- `Rethrows` — `throw e` on a caught binding keeps the identity.

Handler resolution walks open regions innermost first and returns `Matched`,
`NoMatch`, or `Indeterminate`. `NoMatch` requires knowing the thrown type *and*
having its supertypes in the index.

## Value provenance

Each call transition records `TransitionEvidence`:

- `data_dependencies` — `ValueId`s for arguments that are identifiable locals.
  An argument that cannot be resolved contributes nothing rather than a guessed
  binding.
- `transformations` — inferred effects, each tagged with an `EvidenceSource`:
  `ExplicitEffect`, `ResolvedCallTarget`, `KnownApi`, `NameHeuristic`, `Unknown`.
  A function merely named `decodeInput` yields `NameHeuristic`.

`ValueId` is `(BindingId, ValueVersion)`, so shadowed same-name variables stay
distinct and a reassignment produces a new version rather than overwriting the
old provenance.

## Deduplication

Two states merge only when their `StateSignature` agrees: frames (function,
position, call site, open regions), completion frames, exception identity,
loop iteration counts, the ordered branch decisions taken, and live value
versions.

Terminal states (empty frame stack) are never merged with each other — doing so
collapses distinct branch arms into one slice.

## Supported semantics

Explicit `throw new T(...)`; catch with exact and superclass subtype matching;
multiple catch clauses in source order; multi-catch unions; nested
try/catch/finally; catch-before-finally within a region and
inner-finally-before-outer-catch across regions; normal completion running
`finally`; return through `finally`; throw inside `finally` replacing the pending
exception; exceptions raised in a nested callee unwinding with call-site
provenance; explicit uncaught termination.

## Unsupported (never reported as complete)

Implicit runtime exceptions (NPE, AIOOBE, ClassCast) unless the IR declares
them; virtual dispatch beyond the index's candidate fan-out; JSR/`ret` bytecode
finally; exceptions crossing threads or async boundaries; `System.exit` and
`assert`; numeric arithmetic on values; value flow into mutable fields or
collections; catch clauses on type variables; transformations inferred from
names, which are tagged `NameHeuristic` and never upgraded; `finally` sharing a
region with `try` in grammars that nest it differently.

## Benchmark

```bash
cargo bench -p codegraph-graph --bench flow_explore
```

The bench also prints exploration statistics, because state growth is the real
cost: linear chains, independent branch pairs (2^n paths), and an
exception-heavy flow.
