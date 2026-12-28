#!/usr/bin/env python3
"""Discovery scenarios: explain, triage, edge_case.

These three scenarios describe a symptom or a question, never a file or a
function name, so the agent has to find its way around the repository the way
a new maintainer would. Ground truth is produced by running the repo, not by a
hand-written answer key.

  explain    "Which function implements X, where is it, and what does it do?"
             graded on file + function + the identifiers the body actually uses
  triage     "This test fails with this message. Which production function
             causes it?" graded on file + function of the mutated function
  edge_case  "Write tests for this function that would catch a subtle bug."
             graded by a hidden mutation: the agent's tests must pass on the
             clean code and fail on the mutated code

Usage:

  python3 bench/hooks/discover.py --repo ../burn --scenario triage --reps 1

Seeds come from `fixtures/seeds.json` (generate them with `seed.py`).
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

# Words that appear in almost any answer and say nothing about the function.
STOP = {
    "the", "and", "for", "with", "from", "this", "that", "into", "when", "then",
    "else", "return", "result", "input", "output", "value", "values", "self",
    "true", "false", "some", "none", "result", "error", "string", "usize",
    "public", "function", "method", "panic", "check", "assert", "unwrap",
}


def sh(cmd: list[str], cwd: Path, timeout: int = 900):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr


def run_agent(repo: Path, prompt: str, arm: str, model: str, max_turns: int,
              tools: str, out_dir: Path, tag: str):
    out_file = out_dir / f"dv-{tag}-{arm}.json"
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


def extract_json(text: str):
    """First JSON object or array in the answer."""
    for m in re.finditer(r"(\{.*?\}|\[.*?\])", text, re.S):
        try:
            return json.loads(m.group(0))
        except Exception:
            continue
    return None


def apply_mutation(repo: Path, seed: dict) -> str:
    path = repo / seed["file"]
    original = path.read_text()
    lines = original.splitlines(keepends=True)
    i = seed["line"] - 1
    lines[i] = lines[i].replace(seed["old"], seed["new"], 1)
    path.write_text("".join(lines))
    return original


def body_of(repo: Path, seed: dict) -> str:
    """The whole function, signature included, used to derive identifiers."""
    text = (repo / seed["file"]).read_text()
    lines = text.splitlines()
    start = seed["function_line"] - 1
    depth = 0
    out = []
    for line in lines[start:]:
        out.append(line)
        depth += line.count("{") - line.count("}")
        if depth <= 0 and len(out) > 2:
            break
    return "\n".join(out)


def required_identifiers(body: str, seed: dict) -> list[str]:
    """Identifiers the body uses that a correct explanation should mention."""
    names = re.findall(r"\b([A-Za-z_][A-Za-z0-9_]{4,})\b", body)
    freq: dict[str, int] = {}
    for n in names:
        if n.lower() in STOP or n in STOP:
            continue
        if n in ("impl", "self", "Some", "None", "Vec", "Result", "Tensor"):
            continue
        freq[n] = freq.get(n, 0) + 1
    ranked = sorted(freq, key=lambda k: (-freq[k], k))
    return ranked[:3]


def grade_explain(seed: dict, answer: str) -> dict:
    body = body_of(Path(seed["repo"]), seed)
    req = required_identifiers(body, seed)
    hit = [n for n in req if re.search(rf"\b{re.escape(n)}\b", answer)]
    file_ok = seed["file"].split("/")[-1] in answer
    fn_ok = seed["function"] in answer
    # An explanation that names the function and at least one identifier from
    # its body is specific enough; short one-line helpers have few identifiers.
    return {"ok": file_ok and fn_ok and len(hit) >= 1,
            "file_ok": file_ok, "function_ok": fn_ok,
            "identifiers": req, "hits": hit}


def grade_triage(seed: dict, answer: str) -> dict:
    obj = extract_json(answer) or {}
    file_ok = str(obj.get("file", "")).endswith(seed["file"].split("/")[-1])
    fn_ok = obj.get("function") == seed["function"]
    return {"ok": file_ok and fn_ok, "file_ok": file_ok, "function_ok": fn_ok}


def test_filter(seed: dict) -> str:
    """Module filter that runs the tests around a seed."""
    return seed["module"]


def grade_edge_case(repo: Path, seed: dict, tests: list[str]) -> dict:
    """Tests must pass clean and fail on the hidden mutation."""
    rc, out = sh(["cargo", "test", "-q", "-p", seed["package"], "--lib",
                  seed["module"], "--", "--test-threads=1"], repo, timeout=600)
    clean_pass = rc == 0
    original = apply_mutation(repo, seed)
    try:
        rc2, out2 = sh(["cargo", "test", "-q", "-p", seed["package"], "--lib",
                        seed["module"], "--", "--test-threads=1"], repo, timeout=600)
    finally:
        (repo / seed["file"]).write_text(original)
    mutant_killed = rc2 != 0
    return {"ok": clean_pass and mutant_killed,
            "clean_pass": clean_pass, "mutant_killed": mutant_killed}


def prompt_explain(seed: dict) -> str:
    behaviour = seed.get("doc", "").strip()
    if not behaviour:
        behaviour = (f"the function in `{seed['file']}` named `{seed['function']}` "
                     f"and its handling of edge cases")
    return (
        "In this repository, find the function that implements the following "
        "behaviour and explain it.\n\n"
        f"Behaviour: {behaviour}\n\n"
        "Answer as JSON only:\n"
        '{"file":"<path relative to repo root>","function":"<name>",'
        '"explanation":"<2-4 sentences describing what it does and the edge cases it handles>"}\n'
        "Do not edit files."
    )


def failing_test(seed: dict) -> str:
    """Test name parsed out of the recorded failure line."""
    m = re.search(r"([\w:]+) --- FAILED", seed.get("failure", ""))
    return m.group(1) if m else seed.get("failure", "")


def prompt_triage(seed: dict) -> str:
    return (
        "A test in this repository fails with the output below. The failure is "
        "caused by a small change in production code.\n\n"
        f"Failing test: {failing_test(seed)}\n"
        f"Failure: {seed['failure']}\n\n"
        "Which production function causes the failure? Answer as JSON only:\n"
        '{"file":"<path relative to repo root>","function":"<name>"}\n'
        "Do not edit files."
    )


def prompt_edge_case(seed: dict) -> str:
    return (
        f"Add unit tests for `{seed['function']}` in `{seed['file']}` that would "
        "catch a subtle bug in its edge cases (boundary values, empty input, "
        "zero, off-by-one).\n\n"
        "Put the tests in a `#[cfg(test)] mod tests` inside that file, run "
        f"`cargo test -p {seed['package']} --lib {seed['module']}` and make sure "
        "they pass. Do not change production code."
    )


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--scenario", choices=["explain", "triage", "edge_case"], required=True)
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--max-turns", type=int, default=15)
    ap.add_argument("--model", default="sensenova")
    ap.add_argument("--seed-index", type=int, default=0)
    ap.add_argument("--out", default=str(RESULTS / "discover.json"))
    ap.add_argument("--allow-dirty", action="store_true",
                    help="run even when tracked files are modified")
    args = ap.parse_args()

    repo = Path(args.repo).resolve()
    if not tracked_clean(repo) and not args.allow_dirty:
        print(
            "target repo has uncommitted tracked changes; commit or stash them "
            "first (the triage mutation is hidden with a temporary commit)",
            file=sys.stderr,
        )
        return 1
    base = git_head(repo)
    if base is None:
        print("target repo is not a git checkout", file=sys.stderr)
        return 1
    seeds = json.loads((FIXTURES / "seeds.json").read_text())
    seed = seeds[args.seed_index % len(seeds)]
    seed["repo"] = str(repo)

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    rows = []
    for rep in range(1, args.reps + 1):
        for arm in "AC":
            # edge_case needs a clean file; triage applies the mutation
            original = (repo / seed["file"]).read_text()
            if args.scenario == "triage":
                apply_mutation(repo, seed)
                # The hook only enriches a fresh file, and the agent must not
                # see the mutation in `git diff`: stamp it, then commit it.
                sync_stamp(repo, seed["file"])
                if not temp_commit(repo, [seed["file"]],
                                   "bench: temporary triage mutation (reset after run)"):
                    print("warning: could not hide the mutation in a temp commit; "
                          "the agent may see it in git diff", file=sys.stderr)
            try:
                prompt = {
                    "explain": prompt_explain,
                    "triage": prompt_triage,
                    "edge_case": prompt_edge_case,
                }[args.scenario](seed)
                data, elapsed = run_agent(
                    repo, prompt, arm, args.model, args.max_turns,
                    "grep,read_file,run_terminal_cmd" if args.scenario != "edge_case"
                    else "grep,read_file,run_terminal_cmd,write,edit,list_dir",
                    out_path.parent, f"{args.scenario}-{rep}",
                )
                text = data.get("text", "") or ""
                if args.scenario == "explain":
                    graded = grade_explain(seed, text)
                elif args.scenario == "triage":
                    graded = grade_triage(seed, text)
                else:
                    graded = grade_edge_case(repo, seed, [])
                usage = data.get("usage", {})
                row = {"scenario": args.scenario, "rep": rep, "arm": arm,
                       "turns": data.get("num_turns"), "tokens": usage.get("total_tokens"),
                       "seconds": elapsed, **graded}
                rows.append(row)
                print(json.dumps(row), flush=True)
            finally:
                (repo / seed["file"]).write_text(original)
                reset_hard(repo, base)
                sync_stamp(repo, seed["file"])
    out_path.write_text(json.dumps(rows, indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
