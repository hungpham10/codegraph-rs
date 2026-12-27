# CodeGraph hook benchmark results (raw)

Raw session outputs from the cost/quality measurements described in
`plan.md` (Phase 5 re-measurement). All runs use the same task: find the
`into_data` → `try_into_data` callee and its caller in `report.rs`.

## Files

- `task.txt` — grep-focused task (run12–14 batches).
- `task_test.txt` — test-writing variant (not run yet).
- `run*-*.json` — per-session Grok Build responses. Fields: `sessionId`,
  `num_turns`, `usage.{input_tokens,cache_read_input_tokens,output_tokens,total_tokens}`,
  `total_cost_usd`, `text` (agent answer, may include a `-- codegraph enrichment --` block).
- `run*-*.json.err` — environment failures kept for reference: all are Grok Build
  quota errors ("free usage limit reached"), not hook failures. Dropped from
  clean-run statistics.

## Runs by batch

| Batch | Mode | Sessions |
|-------|------|----------|
| `off` / `on` | hook off / hook on (early, Grok 4.5) | 1 each |
| `run-1-A` … `run-6-A` / `run-2-C` … `run-6-C` | hook off / hook full | 3 + 3 |
| `run10-*` / `run11-*` | hook off / hook full (after symbol-header fix) | 4 + 4 |
| `run12-*` / `run13-*` | hook off / adaptive | 4 + 4 |
| `run14-*` | adaptive, `budget_bytes = 1200` | 4 A + 4 C |

## Joining telemetry to runs

Burn repo hook decisions live in `.codegraph/telemetry/events-*.jsonl` keyed by
`run.session_id`. Each event carries `policy.mode`, `decision.level`,
`decision.reasons`, `cost.block_bytes`, `cost.hook_ms`. Join on `sessionId`
from the JSON result to see which runs emitted L0/L1/L2 blocks.

## Known limitations

- 4 runs per branch, one task — small sample.
- `total_cost_usd` is `None` on several files (cost not emitted by the harness
  in those runs); token counts are the authoritative metric.
- C runs under `full` (run10–11) emit only L1 blocks (header + counts), so no
  real block L2 was measured until run14's adaptive mode.
