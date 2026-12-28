# Hook A/B benchmark

Measures the cost and quality effect of CodeGraph tool-enrichment hooks on an
agent working in a real repository. Results and interpretation live in
[`docs/benchmarks/hook-ab.md`](../../docs/benchmarks/hook-ab.md).

## Layout

| Path | What |
|---|---|
| `bench.py` | scored scenarios × arms × reps; grades each run and writes the report |
| `discover.py` | discovery scenarios: `explain`, `triage`, `edge_case` (seeds from `fixtures/seeds.json`) |
| `seed.py` | regenerates `fixtures/seeds.json` from a target repo |
| `common.py` | stamp sync, git helpers, temporary-commit machinery |
| `fixtures/*.txt` | task prompts, one per scored scenario |
| `fixtures/pad.rs.orig` | clean copy of `crates/burn-tensor/src/tensor/api/pad.rs` |
| `fixtures/pad_bug.rs` | `pad.rs` with the tuple-mapping bug, for `fix_bug` |
| `fixtures/pad_tuple_mapping.rs` | the failing test used to grade `fix_bug` |

The `pad*.rs` fixtures are excerpts from [burn](https://github.com/tracel-ai/burn)
(MIT/Apache-2.0), kept verbatim so the benchmark runs against real code.
| `results/` | raw per-session JSON; **not committed** |

## Prerequisites

The target repo must be:

1. a git checkout with **no tracked changes** (`git status --porcelain
   --untracked-files=no` empty) — the harness resets tracked fixture files
   between runs;
2. indexed with `codegraph init` (`.codegraph/index.stamp` present);
3. a clone you can afford to reset, not a working tree with other edits.

Untracked files (editor state, `results/`) are allowed and left alone.

## Run

```bash
# from codegraph-rs
python3 bench/hooks/bench.py --repo ../burn --scenarios all --reps 3 --max-turns 25
python3 bench/hooks/discover.py --repo ../burn --scenario triage --reps 3
python3 bench/hooks/discover.py --repo ../burn --scenario edge_case --reps 3
```

Options:

- `--scenarios all` or a comma list: `lookup,lookup_unittest,write_test,fix_bug`
- `--reps N` runs per arm per scenario (default 3)
- `--max-turns N` turn cap passed to the agent (default 15; `fix_bug` needs 25
  or runs are censored)
- `--model NAME` model passed to `grok --single` (default `sensenova`)
- `--out PATH` matrix JSON (default `results/matrix-results.json`)
- `--report PATH` markdown report (default `docs/benchmarks/hook-ab.md`)
- `--commit SHA` recorded in the report header
- `--allow-dirty` bypasses the clean-tree check (discouraged)
- `discover.py --seed-index N` picks a different seed

## Freshness and the hidden mutation

Two harness rules decide whether a C run can show anything:

- **Fresh stamp.** The hook does not enrich a file whose mtime/size differ from
  `.codegraph/index.stamp`. After rewriting a fixture the harness writes its
  real mtime/size back into the stamp, which is exactly what a re-index would
  record. Without this the hook correctly emits nothing and the run measures
  the hook's absence.
- **Hidden mutation.** `fix_bug` and `triage` inject a bug into a tracked file.
  An uncommitted mutation would show up in `git diff` and hand the agent the
  answer. The harness commits only the fixture paths to a temporary commit,
  runs the session, then `git reset --hard <base>` and re-syncs the stamp.

## Grading

No model judges the output:

| Scenario | Check |
|---|---|
| `lookup`, `lookup_unittest` | the JSON answer contains `base.rs:2201` and `report.rs:73` |
| `write_test` | `cargo test -p burn-tensor --lib pad` passes and production code is unchanged |
| `fix_bug` | `cargo test -p burn-tensor --test pad_tuple_mapping` passes and the test file is unchanged |
| `explain` | answer names the file, the function, and one identifier used in its body |
| `triage` | answer names the file and function of the mutated code |
| `edge_case` | new tests pass on clean code and fail on the hidden mutation |

## Limits

- Three runs per arm is a direction, not an effect size; a single outlier moves
  the mean. Report paired medians, not just means.
- One model and one target repo. Results describe that pair.
- A run that hits `--max-turns` is censored; compare turns with the cap before
  reading a cost difference.
- Freshness is per file: after an agent edits a file its hits are not enriched.
  A scenario that only touches the edited file can legitimately show zero
  blocks; check the block count before attributing a difference to enrichment.
- Stamp syncing assumes a mutation changes a line in place (the seed's `old`
  → `new`), so line numbers and symbol ranges stay valid. A mutation that adds
  or removes lines must be followed by a real re-index, not just a stamp update.
