# CodeGraph hook A/B benchmark

Measures the cost and quality effect of tool-enrichment hooks on an agent
working on a real Rust repository (`burn`, `crates/burn-tensor`).

Two arms, same task, same commit, same model:

- **A** — hook off (`CODEGRAPH_HOOKS=off`): tool output is passed through.
- **C** — hook on: `codegraph hook` runs after `grep`/`rg`/`Read`/`sed` and
  appends a `-- codegraph enrichment --` block when the index is fresh.

The harness is `bench/hooks/bench.py` for the four scored scenarios and
`bench/hooks/discover.py` for the discovery scenarios (`explain`, `triage`,
`edge_case`). Raw per-session outputs go to `bench/hooks/results/`, which is
not committed.

### Harness rules that make the numbers meaningful

- **Fresh index.** The hook refuses to enrich a file whose mtime/size differ
  from `.codegraph/index.stamp`. The harness restores fixtures and writes the
  restored file's real mtime/size back into the stamp — what a re-index would
  record — before every run. Skipping this makes C look empty: a mutated file
  is stale, and the hook correctly emits nothing.
- **Hidden mutation.** `triage` (and `fix_bug`) inject a bug into a tracked
  file. Left uncommitted, `git diff` would hand the agent the answer. The
  harness commits only the fixture paths to a temporary commit, runs the
  session, then `git reset --hard <base>` and re-syncs the stamp. It refuses to
  start on a repo with tracked changes; use a dedicated clone.
- **Automatic grading.** No model judges an answer: lookup scenarios match exact
  strings, test scenarios run `cargo test` and diff the production file.

Run from `codegraph-rs`, against an indexed clone:

```bash
python3 bench/hooks/bench.py --repo ../burn --scenarios all --reps 3 --max-turns 25
python3 bench/hooks/discover.py --repo ../burn --scenario triage --reps 3
python3 bench/hooks/discover.py --repo ../burn --scenario edge_case --reps 3
```

## Method

Each run is a fresh agent session (`grok --single`, model `sensenova`,
`--reasoning-effort low`, no MCP, no subagents). Before every run the target
repo is restored from the fixtures and the index stamp is kept in sync so the
hook sees a fresh index. Each scenario is graded automatically, with no model
judging:

| Scenario | Task | Graded by |
|---|---|---|
| `lookup` | Return the callee of `into_data` and its caller in `report.rs` as JSON | exact strings (`base.rs:2201`, `report.rs:73`) |
| `lookup_unittest` | Same lookup, framed as "I'm writing a unit test for `check_closeness`" | exact strings |
| `write_test` | Add `#[cfg(test)]` tests for `IntoPadding::into_padding` in `pad.rs` | `cargo test -p burn-tensor --lib pad` passes, production code unchanged |
| `fix_bug` | Fix the tuple padding bug so a failing test passes | `cargo test --test pad_tuple_mapping` passes, test file unchanged |

Metrics per run: correctness, total tokens, input / cache-read / output tokens,
turns, wall time. Pairing is by `(scenario, rep)`: each A run is compared with
the C run of the same rep.

## Results — 2026-12-28, hook `e6d4066`, `mode = adaptive`, `--max-turns 25`

3 runs per arm per scenario. Command:

```bash
python3 bench/hooks/bench.py --repo ../burn --scenarios all --reps 3 \
    --max-turns 25 --commit e6d4066
```

| Scenario | Arm | Correct | Tokens (mean) | Tokens (median) | Turns | Input | Cache read | Output | Seconds |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| lookup | A | 3/3 | 32,026 | 32,232 | 3.0 | 11,031 | 20,480 | 515 | 19 |
| lookup | C | 3/3 | 38,197 | 34,103 | 3.3 | 15,106 | 22,187 | 904 | 28 |
| lookup_unittest | A | 3/3 | 37,915 | 35,541 | 3.3 | 18,698 | 18,603 | 614 | 20 |
| lookup_unittest | C | 3/3 | 48,555 | 47,545 | 4.0 | 21,478 | 26,283 | 795 | 28 |
| write_test | A | 3/3 | 115,244 | 108,400 | 7.7 | 31,593 | 80,213 | 3,437 | 75 |
| write_test | C | 3/3 | 119,397 | 117,425 | 8.0 | 38,515 | 77,141 | 3,741 | 112 |
| fix_bug | A | 3/3 | 189,501 | 172,969 | 12.3 | 75,287 | 110,421 | 3,793 | 100 |
| fix_bug | C | 3/3 | 137,547 | 75,170 | 7.7 | 29,056 | 106,496 | 1,995 | 87 |

Paired difference, C − A (same scenario and rep):

| Scenario | Pairs | Median Δ tokens | Median Δ % | Range |
|---|---:|---:|---:|---:|
| lookup | 3 | +1,857 | +5.8% | −24% … 78% |
| lookup_unittest | 3 | +2,328 | +5.1% | 4% … 85% |
| write_test | 3 | −10,974 | −8.2% | −10% … 45% |
| fix_bug | 3 | −82,531 | −56.5% | −63% … 9% |

No run hit the 25-turn cap.

### Per run

| Scenario | Rep | Arm | Turns | Tokens | Correct |
|---|---:|---|---:|---:|---|
| lookup | 1 | A | 3 | 32,232 | yes |
| lookup | 1 | C | 2 | 24,367 | yes |
| lookup | 2 | A | 3 | 31,601 | yes |
| lookup | 2 | C | 5 | 56,120 | yes |
| lookup | 3 | A | 3 | 32,246 | yes |
| lookup | 3 | C | 3 | 34,103 | yes |
| lookup_unittest | 1 | A | 4 | 45,217 | yes |
| lookup_unittest | 1 | C | 4 | 47,545 | yes |
| lookup_unittest | 2 | A | 3 | 32,987 | yes |
| lookup_unittest | 2 | C | 5 | 61,166 | yes |
| lookup_unittest | 3 | A | 3 | 35,541 | yes |
| lookup_unittest | 3 | C | 3 | 36,955 | yes |
| write_test | 1 | A | 8 | 108,400 | yes |
| write_test | 1 | C | 7 | 97,426 | yes |
| write_test | 2 | A | 6 | 81,201 | yes |
| write_test | 2 | C | 8 | 117,425 | yes |
| write_test | 3 | A | 9 | 156,131 | yes |
| write_test | 3 | C | 9 | 143,340 | yes |
| fix_bug | 1 | A | 10 | 130,713 | yes |
| fix_bug | 1 | C | 4 | 48,182 | yes |
| fix_bug | 2 | A | 11 | 172,969 | yes |
| fix_bug | 2 | C | 6 | 75,170 | yes |
| fix_bug | 3 | A | 16 | 264,820 | yes |
| fix_bug | 3 | C | 13 | 289,289 | yes |

## Discovery scenarios (2026-12-28, one run per arm — not a hook measurement)

Three scenarios that describe a symptom or a question and never name a file or
function, graded from mutation seeds (`fixtures/seeds.json`, generated with
`seed.py`). One run per arm, seed `calculate_conv_output_shape`:

| Scenario | A | C | Blocks (A / C) | Verdict |
|---|---|---|---|---|
| `explain` | 46,878 tok, 4 turns, correct | 33,503 tok, 3 turns, correct | 0 / 0 | void |
| `triage` | 56,804 tok, 5 turns, correct | 58,285 tok, 5 turns, correct | 0 / 0 | void |
| `edge_case` | 451,169 tok, 15 turns, correct | 300,292 tok, 15 turns, correct | 0 / 0 | void |

Every C run received **0 blocks**, so none of these numbers measures the hook.

- **`explain`**: the prompt is the function's doc comment; the agent has to find
  the function, then explain it. Both arms found it and passed; the 29% token
  gap is agent variance (4 vs 3 turns), not enrichment.
- **`triage`**: the mutation was applied to the working tree without a commit,
  so both arms ran `git diff` and read the answer straight from the diff. The
  prompt also pointed at a file whose index stamp was stale after the edit, so
  the hook emitted nothing. The harness now commits the fixture paths to a
  temporary commit and syncs the stamp; this run predates that fix.
- **`edge_case`**: the agent adds tests that must pass on clean code and fail on
  the hidden mutation. Both arms passed; the 33% gap is recompiles and command
  choices, and both arms were censored at the 15-turn cap.

These three are kept as a warning, not as results: a run with zero blocks
measures the hook's absence. They must be re-run with the current harness
before they can say anything about hooks.

## Comparison with `--max-turns 15`

Same commit and model; the 15-turn matrix is in
`results/matrix-2026-12-28-turns15.json`. Paired median Δ tokens:

| Scenario | 15 turns | 25 turns |
|---|---:|---:|
| lookup | −5.8% | +5.8% |
| lookup_unittest | +12.2% | +5.1% |
| write_test | −29.6% | −8.2% |
| fix_bug | +123.0% | −56.5% |

At 15 turns all three C `fix_bug` runs stopped at the cap (15/15 turns). At 25
turns the same scenario has C at 4, 6 and 13 turns with no cap hit, and A at
10, 11 and 16. The +123% at 15 turns was a censoring artifact; the direction
reverses at 25 turns.

`lookup` and `lookup_unittest` stay within ±12% in both matrices and are
effectively flat: the agent answers in 3 turns either way. `write_test` is the
only scenario with a negative median at both caps, but at 25 turns the mean
is slightly positive (+3.6%) and one C run is +45%, so the −8% median is
driven by two of three pairs.

## Reading the results

- **`fix_bug`** is the scenario where the hook is consistently cheaper once the
  turn cap is high enough: −56.5% median tokens, −4.6 turns. All three C runs
  finished earlier than A (4/6/13 vs 10/11/16 turns).
- **`lookup` / `lookup_unittest`** are flat. The task is small enough that the
  agent answers in 3 turns without the hook; the block adds input tokens that
  are not always offset by cache reads.
- **`write_test`** is mixed at 25 turns: median −8%, mean +3.6%, one C run
  +45%. With 3 runs this is not a stable effect.
- **Correctness** was 3/3 in both arms for every scenario in the 25-turn matrix.
  The only wrong answers across both matrices were two `lookup` A runs at
  15 turns, off by one line (`report.rs:74` vs `73`).

## Earlier batches

`bench/ab/` holds raw outputs from earlier iterations of the hook (before the
adaptive router, per-file freshness and `rewrite_rg` fixes). The main findings
from those batches were that a stale index after the first agent edit limits
C to roughly one block per session, and that the `rewrite_rg` bug (rewriting
`rg` to `grep` without `-E`) caused a retry loop on `|` patterns. Both are
fixed in `e6d4066`.

The raw `fix_bug` files from the 15-turn matrix were overwritten by the
earlier 25-turn re-run before the script tagged the turn cap in the filename;
their per-run numbers survive only in `matrix-2026-12-28-turns15.json`.

## Known limits

- 3 runs per arm per scenario: a single outlier moves the mean, and no
  confidence interval is reported. Treat the direction as a signal, not a
  precise effect size.
- One model (`sensenova`) and one target repo (`burn`). Results describe this
  pair, not hooks in general.
- Freshness is per file (since `82e9dfb`): after an agent edits one file its
  hits are not enriched, while unchanged files still get blocks. A run that
  only touches the edited file can still see zero blocks; check the block count
  before attributing a difference to enrichment.
- Mutation scenarios need a fresh stamp and a hidden diff. The harness does
  both; a hand-run or an older harness will report zero blocks.
- Wall time includes a ~1.6–2.6 s index load per slow hook call; token counts
  are the primary cost metric.

## Reproduce

```bash
cd codegraph-rs
python3 bench/hooks/bench.py --repo ../burn --scenarios all --reps 3 \
    --max-turns 25
```

The target repo must already be indexed (`codegraph init`) and must have a
clean tracked tree; the harness hides the injected mutation in a temporary
commit and resets it afterwards. It restores the fixtures, syncs
`.codegraph/index.stamp` before each run, and writes the report to
`docs/benchmarks/hook-ab.md` unless `--report` is given.

`discover.py` runs one seed per invocation (`--seed-index` picks another):
`explain` grades the file, function and one body identifier; `triage` grades
the file and function of the mutated code; `edge_case` grades tests that pass
clean and fail on the mutation.
