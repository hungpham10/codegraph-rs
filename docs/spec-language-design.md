# Spec Language Design — contracts on indexed symbols

> **Status**: Design proposal. Not implemented.
> **Based on**: `codegraph-proof` (VCG + Z3), the `.theory` parser, and the
> `codegraph lint check` operational model.
>
> This is a design proposal about the *surface* for writing proof contracts. It
> is not one of the numbered [`docs/specs/`](specs/) implementation specs, which
> describe shipped components one per file.

---

## 1. Motivation

`codegraph_proof` takes a spec as a JSON object: `pre`, `post`,
`loops: [{ at, invariant, decreases }]`, branch and loop conditions keyed by
chain position. It is the right wire format and an unusable authoring format. A
person writing a loop invariant should not have to count markers.

Two needs, one file:

- **Proof.** Describe what a function promises, next to the function's identity,
  in a form that can live in the repo and re-run in CI.
- **Review.** Read a contract without reading JSON, and get a located failure
  when it does not hold.

The operational model comes from `codegraph lint check`: files in
`.codegraph/`, one command, quiet on success, located detail on failure, exit
code for CI. Contracts reuse it rather than inventing a REPL.

Queries are out of scope. `.rhai` already covers lint rules and sandbox mocks,
and the MCP tools already cover ad-hoc graph questions. A second query language
would duplicate both.

## 2. What already exists

| Piece | Where |
|---|---|
| `.theory` grammar producing `Expr` | `crates/codegraph-proof/src/theory/parse.rs` |
| `Definition { name, params, body }` | `crates/codegraph-proof/src/theory/mod.rs:24` |
| Theory expansion into spec expressions | `expand_spec`, `crates/codegraph-proof/src/theory/mod.rs` |
| `Spec { params, ret, pre, post, asserts, branch_conditions, loop_conditions, loops, defs, theories, calls, source }` | `crates/codegraph-proof/src/spec.rs:581` |
| `LoopInvariant { at, invariant, decreases, modified, updates }` | `crates/codegraph-proof/src/spec.rs:529` |
| `LocatedExpr { at, expr, source }` | `crates/codegraph-proof/src/spec.rs:520` |
| `[proof] theory_defs` / `theory_files` | `crates/codegraph-extract/src/config.rs:280-284` |
| Pass/fail + exit code precedent | `crates/codegraph/src/main.rs` (`lint check --fail-on`) |

The grammar, verbatim from the parser's module doc:

```text
definitions := definition*
definition  := "def" IDENT "(" params? ")" "=" expr
expr        := implication
implication := or ("=>" implication)?
or          := and ("||" and)*
and         := comparison ("&&" comparison)*
comparison  := additive (("=="|"!="|"<"|"<="|">"|">=") additive)?
additive    := multiplicative (("+"|"-") multiplicative)*
multiplicative := unary (("*"|"/"|"%") unary)*
unary       := ("-"|"!") unary | power
power       := primary ("^" unary)?
primary     := INT | "true" | "false" | IDENT ("(" args? ")")? | "(" expr ")"
```

Identifiers may contain `.` (`parse.rs:73`). `ite` is a special form taking
exactly three arguments. `#` starts a comment to end of line (`parse.rs:51`).

## 3. Why the surface is not a new language

An earlier proposal added a `.cg` file type, a `codegraph-lang` crate, a logos
lexer, a lalrpop grammar, a tree-walk interpreter, a closed type catalog, and a
`search | filter | sort | table` pipeline that published results as an artifact.

Every one of those is unnecessary for the stated need, and three are blocked by
facts about this tree:

| Proposed | Blocking fact |
|---|---|
| New expression grammar | The grammar above already produces `Expr` with precedence, `ite`, calls and error offsets. A second grammar would need to stay in sync with it. |
| `codegraph-lang` crate with its own interpreter | Contracts lower to `Spec`, which the engine already consumes. There is nothing to interpret. |
| `#<id>` disambiguation | `#` is the comment character. `fn f #123` lexes as `fn`, `f`, then discards the rest. |
| `loop[N]`, `requires { … }` | `[` `]` `{` `}` are not tokens; the lexer rejects them today. |
| `table(...)` publishing through an Artifact bus | No such bus exists here. The web surface is `codegraph serve --http` (GraphQL). |
| Closed type catalog; `Float`, `String` scalars | `Expr` has `Bool` and `Int` only (`spec.rs:78-125`); `Sort` is `Bool \| Int(u8) \| BitVec(u8) \| Unknown`. There is no scalar to map them to. |

## 4. The surface

Two additions to `.theory`. One file type, one grammar, one parser.

```text
def BoundedCounter(var, bound) {
    invariant var <= bound;
    decreases bound - var;
}

fn process_order {
    requires qty > 0 && balance >= qty * price;
    invariant loop(0): i >= 0 && i <= n;
    decreases loop(0): n - i;
}
```

- `def Name(params) = expr` is unchanged (pure expression theory).
- `def Name(params) { invariant <expr>; decreases <expr>; }` is an **obligation
  theory**: a macro producing an invariant/decrease pair.
- `fn <name> { … }` is a **contract**. No body. The clauses are `requires`,
  `ensures`, `invariant loop(N):`, `decreases loop(N):`, each terminated by `;`
  (the last may omit it).
- `loop(N)` is the Nth `LOOP` marker in the symbol's chain, in order of
  appearance.
- A theory call appears directly as an expression: `invariant loop(0):
  BoundedCounter(i, n)`.

New tokens: `{`, `}`, `;`, `:`. All four are currently lex errors, so the
addition cannot change the meaning of an existing `.theory` file. `loop(N)`
reuses parentheses instead of adding brackets.

The lexer is whitespace-insensitive, including newlines, so clauses need `;` and
the block needs braces. Line-oriented syntax would require newline tokens, which
would change how existing multi-line `def` bodies parse.

## 5. Lowering

| Surface | `Spec` field | Engine behavior |
|---|---|---|
| `requires P` | `pre` | Assumption for the body; also recorded as a `PreCondition` VC, which is **not** an obligation (`vc.rs:59`), so a precondition is never "refuted" for being non-tautological |
| `ensures P` | `post` | Obligation emitted at `RETURN`, evaluated against the post-state environment (`symbolic.rs:308`) |
| `invariant loop(N): P` | `loops[at].invariant` | Entry / preservation / exit VCs; `at` is the chain position of the Nth `LOOP` |
| `decreases loop(N): E` | `loops[at].decreases` | Termination measure (`symbolic.rs:589`) |
| theory call | `Expr::Call` | Expanded by `expand_spec`, same as today |

**Loop guards are filled automatically.** `Spec.loop_conditions` is required for
a meaningful loop VC: without an entry at `at`, `loop_condition()` returns
`Expr::Unknown` and records `NoPredicate` (`symbolic.rs:452`), so the verdict
stays unknown. The guard text already exists in the index: `FlowResult` carries
`branch_labels: Vec<BranchLabel { position, label }>`, populated from the
extractor's branch-label records at every marker position
(`crates/codegraph-graph/src/lib.rs:2784`). The lowerer parses
`branch_labels[at].label` as a `.theory` expression and writes it to
`loop_conditions`. When the label does not parse, the obligation keeps
`NoPredicate` and the message includes the raw label.

A `LOOP` with no `invariant` clause stays `unknown` / `UnsupportedLoop`, as it
does today (`symbolic.rs:543`). It is not an error.

### What contracts cannot express yet

Two gaps are prerequisites, not syntax:

- **`old(x)`.** No pre-state snapshot exists anywhere in the proof stack, and
  `Expr::Load` is memory load, not a previous value. `old(...)` is therefore a
  located error at lowering, with a message pointing here.
- **`result` in `ensures`.** The post-state environment is seeded only from
  `spec.params` (`symbolic.rs:45-49`); call results are bound as `$call@N`
  (`spec.rs:830`). Nothing binds the function's return value, so an `ensures`
  that mentions `result` would have `result` free and the goal would be
  **refuted** rather than reported unknown. Rejecting the identifier at
  lowering is the honest behavior until the extractor models return values.
  Until then, `ensures` expresses relations over parameters and call results.

Quantifiers parse (`Expr::Forall`, `Expr::Exists`) and report
`UnsupportedQuantifier` (`ir.rs:67`), unchanged by this design.

- **Local variables are not modeled.** The chain is markers and callee ids; it
  carries no assignments, and the symbolic state is seeded only from
  `spec.params` (`symbolic.rs:45-49`). A loop invariant over a local therefore
  starts from an unconstrained value and refutes at `LoopInvariantEntry` unless
  the contract supplies the initial value in `requires`:

  ```text
  fn countUp {
      requires i == 0 && n >= 0;    # the IR does not know `i := 0`
      invariant loop(0): i <= n;
  }
  ```

  `LoopInvariant` has `updates: Vec<(String, Expr)>` for exactly this reason
  ("spec-declared body assignments applied at `LOOP_BACK`"), but the surface does
  not expose it yet, so a `LoopInvariantPreserved` VC for a mutated local is
  vacuous. Until `updates` lands, treat a proved result for such a loop as a
  statement about the declared contract, not about the code.

## 6. `codegraph lint check --spec`

`codegraph lint check` runs the linter and the contracts together by default;
`--lint` and `--spec` narrow it to one half. There is one command, not two:
contract verification is the proof half of the same check.

```text
$ codegraph lint check --spec
✓ countUp — proved (3 VCs)
✗ badContract — m.go:11 — refuted
  Proof Report
  ============
  Spec proof status: Refuted
  Outcome 1: LoopInvariantEntry at chain_pos=1
    Status: Refuted
    Model: n = Int(0), i = Int(0)
    Replay path: m.go:0 (chain 0) -> Loop (chain 1)

2 contract(s): 0 proved, 1 refuted

$ echo $?
1
```

`--json` emits the same fields as an array (`contract`, `file`, `line`,
`status`, `vcs`, `detail`, `reasons`).

- **Discovery**: `[proof] theory_files`, one mechanism. No `.codegraph/specs/`
  scan; that would give a second way to find the same kind of file.
- **Resolution**: exact name, as `codegraph_symbol` does. A name matching more
  than one symbol is an error listing the candidates with their ids, matching
  the `ambiguous` / `matches` convention (`crates/codegraph-mcp/src/tools.rs:585`).
- **Output**: one line per contract on success. On failure, the file and line of
  the `fn`, the counterexample path, and the completeness reasons — the existing
  `counterexample.path` and `completeness.reasons` fields, not a new format.
- **Exit code**: 0 when every contract is proved; 1 when any contract is
  refuted or unknown. `--json` emits the structured result.
- **No artifact publishing** in v1.
- **Coverage is a lint rule, not part of `check`.** `proof.missing_spec`
  (`codegraph lint check --lint`) flags functions with no contract, which lets
  adoption be incremental: enable it on one layer, raise the severity once the
  layer is covered. It stays silent when no theory files are configured, so it
  cannot turn every symbol red by accident.

## 7. Not doing

| Not doing | Because |
|---|---|
| A `.cg` file type | `.theory` already holds expressions; contracts are expressions plus locations |
| `codegraph-lang` crate | Contracts lower to `Spec`; there is no program to interpret |
| logos / lalrpop | The hand-written parser is ~600 lines and already produces `Expr` with offsets |
| `codegraph check` (bare) | `lint check` already exists; a bare `check` would have to decide whether it also lints |
| Query pipeline | Rhai and the MCP tools already query the graph |
| Web table publishing | No artifact surface exists; `--json` covers machine consumption |
| `prove()` + `match` | The command reports pass/fail; a contract file is not a program that branches |

## 8. Open questions

- **`old` semantics.** A pre-state snapshot needs either a per-clause copy of the
  environment at entry, or an explicit `old(expr)` substitution performed by the
  lowerer before the engine sees it. The second is cheaper and keeps `Expr`
  unchanged.
- **Return-value binding.** `result` needs the extractor to record what each
  `RETURN` returns. That is an extraction change, and it gates any useful
  `ensures`.
- **`loop(N)` stability.** Renumbering follows marker order, so a refactor that
  reorders loops silently re-binds an invariant. Keying by guard text is more
  stable, at the cost of breaking when the guard itself changes. Revisit once
  real contracts exist.
- **`decreases` termination.** Today it feeds the loop VC. A separate
  termination obligation is a proof-engine question, not a surface question.
- **`--allow-unknown`.** CI with unresolved calls will produce `unknown`
  verdicts for reasons unrelated to the contract. Whether those fail the build by
  default is a policy decision worth making before the command ships.
