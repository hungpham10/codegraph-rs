#!/usr/bin/env python3
"""A/B benchmark for CodeGraph tool-enrichment hooks.

Runs one task per scenario against a target repo, once with the hook off
(arm A, `CODEGRAPH_HOOKS=off`) and once with the hook on (arm C, the target
repo's current `.codegraph/config.toml`), grades each run automatically, and
writes a Markdown report with paired per-scenario statistics.

Scenarios (see `bench/hooks/fixtures/`):

  lookup           JSON lookup: callee of `into_data` + its caller in report.rs
  lookup_unittest  same lookup framed as "I'm writing a unit test for check_closeness"
  write_test       add unit tests for `IntoPadding::into_padding`, graded by `cargo test`
  fix_bug          fix the tuple padding bug from a failing test, graded by `cargo test`

Usage:

  python3 bench/hooks/bench.py --repo /path/to/burn --scenarios all --reps 3

The target repo must already be indexed (`codegraph init`) and its
`.codegraph/index.stamp` must be fresh before the first run. The script
restores the fixture files and keeps the stamp in sync so the hook stays
fresh between runs.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

from common import git_head, reset_hard, sync_stamp, temp_commit, tracked_clean

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
RESULTS = HERE / "results"

SCENARIOS = ["lookup", "lookup_unittest", "write_test", "fix_bug"]
PAD_REL = "crates/burn-tensor/src/tensor/api/pad.rs"
TEST_REL = "crates/burn-tensor/tests/pad_tuple_mapping.rs"

EXPECTED_CALLEE = "crates/burn-tensor/src/tensor/api/base.rs:2201"
EXPECTED_CALLER = "crates/burn-tensor/src/tensor/report.rs:73"


def sh(cmd: str, cwd: Path, timeout: int = 900):
    r = subprocess.run(cmd, shell=True, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr


def setup(repo: Path, scenario: str) -> None:
    pad = repo / PAD_REL
    test_file = repo / TEST_REL
    shutil.copyfile(FIXTURES / "pad.rs.orig", pad)
    if test_file.exists():
        test_file.unlink()
    if scenario == "fix_bug":
        shutil.copyfile(FIXTURES / "pad_bug.rs", pad)
        test_file.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(FIXTURES / "pad_tuple_mapping.rs", test_file)
    sync_stamp(repo, PAD_REL)


def run_agent(repo: Path, scenario: str, arm: str, max_turns: int,
              model: str, out_dir: Path, tag: str):
    prompt = (FIXTURES / f"{scenario}.txt").read_text()
    out_file = out_dir / f"mx-{scenario}-t{max_turns}-{tag}-{arm}.json"
    tools = ("grep,read_file,run_terminal_cmd"
             if scenario.startswith("lookup")
             else "grep,read_file,run_terminal_cmd,write,edit,list_dir")
    cmd = [
        "grok", "--single", prompt, "--output-format", "json",
        "--model", model, "--reasoning-effort", "low",
        "--max-turns", str(max_turns), "--no-subagents", "--disable-web-search",
        "--permission-mode", "bypassPermissions", "--verbatim",
        "--tools", tools, "--deny", "MCPTool(*)", "--cwd", str(repo),
    ]
    env = dict(os.environ)
    if arm == "A":
        env["CODEGRAPH_HOOKS"] = "off"
    t0 = time.time()
    r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=1800)
    elapsed = round(time.time() - t0, 1)
    out_file.write_text(r.stdout)
    try:
        data = json.loads(r.stdout)
    except Exception:
        data = {}
    return data, elapsed


def grade(repo: Path, scenario: str, data: dict) -> dict:
    text = data.get("text", "") or ""
    if scenario.startswith("lookup"):
        m = re.search(r"\{[^{}]*\}", text, re.S)
        if not m:
            return {"ok": False, "ans": None}
        try:
            obj = json.loads(m.group(0))
        except Exception:
            return {"ok": False, "ans": text[-200:]}
        ok = (EXPECTED_CALLEE in obj.get("callee", "")
              and EXPECTED_CALLER in obj.get("caller", ""))
        return {"ok": ok, "ans": json.dumps(obj)}

    pad = repo / PAD_REL
    if scenario == "write_test":
        new = pad.read_text()
        orig = (FIXTURES / "pad.rs.orig").read_text()
        m = re.search(r"\n#\[cfg\(test\)\]", new)
        prod_unchanged = new[:m.start()].rstrip() == orig.rstrip() if m else False
        _, out = sh("cargo test -p burn-tensor --lib pad 2>&1 | tail -25", repo)
        test_pass = "test result: ok" in out and "0 failed" in out
        m2 = re.search(r"running (\d+) tests", out)
        n_tests = int(m2.group(1)) if m2 else 0
        return {"ok": prod_unchanged and test_pass,
                "prod_unchanged": prod_unchanged,
                "test_pass": test_pass,
                "n_tests": n_tests}

    if scenario == "fix_bug":
        _, out = sh("cargo test -p burn-tensor --test pad_tuple_mapping 2>&1 | tail -15", repo)
        test_pass = "test result: ok" in out and "0 failed" in out
        test_unchanged = ((repo / TEST_REL).read_text()
                          == (FIXTURES / "pad_tuple_mapping.rs").read_text())
        return {"ok": test_pass and test_unchanged,
                "test_pass": test_pass,
                "test_unchanged": test_unchanged}

    raise SystemExit(f"unknown scenario: {scenario}")


def aggregate(rows: list[dict]) -> str:
    lines = []
    for scenario in SCENARIOS:
        for arm in "AC":
            rs = [r for r in rows if r["scenario"] == scenario and r["arm"] == arm]
            if not rs:
                continue
            ok = sum(1 for r in rs if r["ok"])
            tokens = [r["tokens"] for r in rs]
            turns = [r["turns"] for r in rs]
            lines.append(
                f"| {scenario} | {arm} | {ok}/{len(rs)} | "
                f"{round(statistics.mean(tokens))} | "
                f"{round(statistics.median(tokens))} | "
                f"{round(statistics.mean(turns), 1)} | "
                f"{round(statistics.mean(r['input'] for r in rs))} | "
                f"{round(statistics.mean(r['cache_read'] for r in rs))} | "
                f"{round(statistics.mean(r['output'] for r in rs))} | "
                f"{round(statistics.mean(r['seconds'] for r in rs))} |"
            )
    return "\n".join(lines)


def paired_table(rows: list[dict]) -> str:
    """Per-scenario C-A difference, paired by (scenario, rep)."""
    out = []
    for scenario in SCENARIOS:
        by_rep: dict[int, dict[str, dict]] = {}
        for r in rows:
            if r["scenario"] == scenario:
                by_rep.setdefault(r["rep"], {})[r["arm"]] = r
        pairs = [(v["A"], v["C"]) for v in by_rep.values() if "A" in v and "C" in v]
        if not pairs:
            continue
        diffs = [c["tokens"] - a["tokens"] for a, c in pairs]
        pct = [100 * (c["tokens"] - a["tokens"]) / a["tokens"] for a, c in pairs]
        out.append(
            f"| {scenario} | {len(pairs)} | "
            f"{round(statistics.median(diffs))} | "
            f"{round(statistics.median(pct), 1)}% | "
            f"{min(pct):.0f}% … {max(pct):.0f}% |"
        )
    return "\n".join(out)


def write_report(rows: list[dict], meta: dict, path: Path) -> None:
    header = f"""# Hook A/B benchmark — {meta['date']}

Target repo: `{meta['repo']}` · model: `{meta['model']}` · hook: `{meta['commit']}`
· `mode = {meta['mode']}` · `{meta['reps']}` runs per arm per scenario.

Arms: **A** = hook off (`CODEGRAPH_HOOKS=off`), **C** = hook on (the target
repo's `.codegraph/config.toml`).

## Aggregate

| Scenario | Arm | Correct | Tokens (mean) | Tokens (median) | Turns | Input | Cache read | Output | Seconds |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
{aggregate(rows)}

## Paired C − A (same rep, same scenario)

| Scenario | Pairs | Median Δ tokens | Median Δ % | Range |
|---|---:|---:|---:|---:|
{paired_table(rows)}

## Scenarios

| Scenario | What the agent is asked | Graded by |
|---|---|---|
| `lookup` | Return the callee of `into_data` and its caller in `report.rs` as JSON | exact strings |
| `lookup_unittest` | Same lookup, framed as "I'm writing a unit test for `check_closeness`" | exact strings |
| `write_test` | Add `#[cfg(test)]` tests for `IntoPadding::into_padding` in `pad.rs` | `cargo test -p burn-tensor --lib pad` + production code unchanged |
| `fix_bug` | Fix the tuple padding bug so `cargo test --test pad_tuple_mapping` passes | `cargo test --test pad_tuple_mapping` + test file unchanged |

## Known limits

- Small sample: {meta['reps']} runs per arm per scenario. Paired differences are
  reported without a confidence interval; with this sample size a single
  outlier moves the mean.
- One model, one target repo. Results describe this pair, not hooks in general.
- `fix_bug` runs can stop at `--max-turns`; a cap hit is a censored run, not a
  failure. Compare `turns` against `--max-turns` before reading a cost gap.
- The hook only sees tool calls while the index is fresh. After an agent edit
  the index is stale until re-indexed, so C runs usually get only one block.

Raw per-session outputs are in `bench/hooks/results/`.
"""
    path.write_text(header)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", required=True, help="target repo to benchmark")
    ap.add_argument("--scenarios", default="all",
                    help="comma list of scenarios, or 'all'")
    ap.add_argument("--reps", type=int, default=3)
    ap.add_argument("--max-turns", type=int, default=15)
    ap.add_argument("--model", default="sensenova")
    ap.add_argument("--out", default=str(RESULTS / "matrix-results.json"))
    ap.add_argument("--report", default=None,
                    help="markdown report path (default: docs/benchmarks/hook-ab.md)")
    ap.add_argument("--commit", default="")
    ap.add_argument("--allow-dirty", action="store_true",
                    help="run even when tracked files are modified (the temp-commit "
                         "method needs a clean tree, so this is discouraged)")
    args = ap.parse_args()

    repo = Path(args.repo).resolve()
    if not (repo / ".codegraph/index.stamp").exists():
        print("target repo has no .codegraph/index.stamp — run `codegraph init` first",
              file=sys.stderr)
        return 1
    if not tracked_clean(repo) and not args.allow_dirty:
        print(
            "target repo has uncommitted tracked changes; commit or stash them "
            "first (use --allow-dirty only when you understand the mutation "
            "harness will reset tracked fixture files)",
            file=sys.stderr,
        )
        return 1
    base = git_head(repo)
    if base is None:
        print("target repo is not a git checkout; the mutation harness needs one",
              file=sys.stderr)
        return 1

    scenarios = SCENARIOS if args.scenarios == "all" else args.scenarios.split(",")
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    rows: list[dict] = []
    order = [(s, i) for s in scenarios for i in range(1, args.reps + 1)]
    random.shuffle(order)
    for scenario, rep in order:
        for arm in "AC":
            setup(repo, scenario)
            if scenario == "fix_bug":
                # Hide the injected bug from `git diff`: commit it so the tree
                # looks clean to the agent, then drop the commit afterwards.
                if not temp_commit(repo, [PAD_REL, TEST_REL],
                                   "bench: temporary mutation (reset after run)"):
                    print("warning: could not hide the mutation in a temp commit; "
                          "the agent may see it in git diff", file=sys.stderr)
            try:
                data, elapsed = run_agent(repo, scenario, arm, args.max_turns,
                                          args.model, out_path.parent, str(rep))
                usage = data.get("usage", {})
                graded = grade(repo, scenario, data)
                row = {
                    "scenario": scenario, "rep": rep, "arm": arm,
                    "max_turns": args.max_turns, "seconds": elapsed,
                    "turns": data.get("num_turns"), "sessionId": data.get("sessionId"),
                    "tokens": usage.get("total_tokens"),
                    "input": usage.get("input_tokens"),
                    "cache_read": usage.get("cache_read_input_tokens"),
                    "output": usage.get("output_tokens"),
                    **graded,
                }
                rows.append(row)
                print(json.dumps(row), flush=True)
            finally:
                # Restore fixtures, drop the temp commit (removes the injected
                # test file with it), and re-sync the stamp so the next run is
                # fresh again.
                shutil.copyfile(FIXTURES / "pad.rs.orig", repo / PAD_REL)
                (repo / TEST_REL).unlink(missing_ok=True)
                reset_hard(repo, base)
                sync_stamp(repo, PAD_REL)
            time.sleep(3)

    out_path.write_text(json.dumps(rows, indent=1))

    mode = "unknown"
    config = repo / ".codegraph/config.toml"
    if config.exists():
        m = re.search(r'^mode\s*=\s*"([^"]+)"', config.read_text(), re.M)
        if m:
            mode = m.group(1)
    meta = {
        "date": time.strftime("%Y-%m-%d"),
        "repo": repo.name,
        "model": args.model,
        "commit": args.commit or "(unset)",
        "mode": mode,
        "reps": args.reps,
    }
    report = Path(args.report) if args.report else (HERE.parent.parent / "docs/benchmarks/hook-ab.md")
    write_report(rows, meta, report)
    print(f"wrote {out_path} and {report}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
