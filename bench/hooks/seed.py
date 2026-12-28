#!/usr/bin/env python3
"""Generate mutation seeds for a repository.

A seed is a small change to production code that turns a test red. It gives
the benchmark a ground truth without a hand-written answer key: the failing
test, the mutated function and the mutation itself are all produced by
running the repo.

Usage:

  python3 bench/hooks/seed.py --repo ../burn --out bench/hooks/fixtures/seeds.json

For each file that contains `#[cfg(test)]`, the generator mutates one line of
a production function in that file, runs that module's tests, and keeps the
mutation only when a test fails. The file is restored after every probe.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

# (old, new, description). Each replacement is applied to one line only.
MUTATIONS = [
    (" <= ", " < ", "relax <="),
    (" >= ", " > ", "relax >="),
    (" < ", " <= ", "tighten <"),
    (" > ", " >= ", "tighten >"),
    (" == ", " != ", "negate =="),
    (" != ", " == ", "negate !="),
    (" + 1", " + 2", "off-by-one +"),
    (" - 1", " - 2", "off-by-one -"),
    ("Some(", "None(", "drop Some"),
    ("Ok(", "Err(", "flip Ok/Err"),
]


def sh(cmd: list[str], cwd: Path, timeout: int = 600):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr


def module_of(repo: Path, path: Path) -> str | None:
    """`crates/burn-tensor/src/tensor/module.rs` -> `tensor::module`."""
    try:
        rel = path.relative_to(repo / "crates")
    except ValueError:
        return None
    parts = list(rel.parts)
    if len(parts) < 3 or parts[1] != "src":
        return None
    mod = parts[2:-1] + [parts[-1][:-3]]
    if mod[-1] == "mod":
        mod = mod[:-1]
    return "::".join(mod)


def production_range(lines: list[str]) -> tuple[int, int]:
    """Lines before the first `#[cfg(test)]`, i.e. the production code."""
    for i, line in enumerate(lines):
        if "#[cfg(test)]" in line:
            return 0, i
    return 0, len(lines)


def enclosing_function(lines: list[str], line_no: int) -> tuple[str, int] | None:
    """Nearest `fn NAME` above `line_no`."""
    for i in range(line_no, -1, -1):
        m = re.search(r"\bfn\s+(\w+)", lines[i])
        if m:
            return m.group(1), i + 1
    return None


def doc_comment(lines: list[str], fn_line: int) -> str:
    """The `///` doc block directly above a function."""
    out = []
    i = fn_line - 2
    while i >= 0 and lines[i].lstrip().startswith("///"):
        out.append(lines[i].strip()[3:].strip())
        i -= 1
    return " ".join(reversed(out))


def run_module_tests(repo: Path, pkg: str, module: str):
    return sh(["cargo", "test", "-q", "-p", pkg, "--lib", module, "--", "--test-threads=1"],
              repo, timeout=600)


def generate(repo: Path, max_seeds: int) -> list[dict]:
    seeds: list[dict] = []
    files = sorted(p for p in (repo / "crates").rglob("*.rs") if p.is_file())
    for path in files:
        text = path.read_text()
        if "#[cfg(test)]" not in text or "#[test]" not in text:
            continue
        module = module_of(repo, path)
        if module is None:
            continue
        pkg = pkg_of(repo, path)
        if pkg is None:
            continue
        lines = text.splitlines(keepends=True)
        prod_end = production_range(lines)[1]
        tried = 0
        for line_no in range(prod_end):
            if tried >= 3:
                break
            for old, new, desc in MUTATIONS:
                if old not in lines[line_no]:
                    continue
                # Skip declarations and signature lines: a mutation there either
                # does not compile or is not an edge-case bug.
                if re.search(r"\b(Vec|fn |let |struct |enum |use |impl|->|:\s*&?mut?\s*\w+\s*[,)])", lines[line_no]):
                    continue
                mutated = lines[:line_no] + [lines[line_no].replace(old, new, 1)] + lines[line_no + 1:]
                path.write_text("".join(mutated))
                try:
                    rc, out = run_module_tests(repo, pkg, module)
                finally:
                    path.write_text(text)
                tried += 1
                if rc == 0:
                    continue
                if "test result: FAILED" not in out and "panicked at" not in out:
                    continue
                fn = enclosing_function(lines, line_no)
                if fn is None:
                    continue
                failure = ""
                for l in out.splitlines():
                    if "panicked at" in l or "assertion" in l or "FAILED" in l:
                        failure = l.strip()
                        break
                seed = {
                    "package": pkg,
                    "module": module,
                    "file": str(path.relative_to(repo)),
                    "line": line_no + 1,
                    "function": fn[0],
                    "function_line": fn[1],
                    "old": old,
                    "new": new,
                    "description": desc,
                    "doc": doc_comment(lines, fn[1]),
                    "failure": failure,
                    "mutation": lines[line_no].strip(),
                }
                seeds.append(seed)
                print(json.dumps(seed), flush=True)
                if len(seeds) >= max_seeds:
                    return seeds
    return seeds


def pkg_of(repo: Path, path: Path) -> str | None:
    """Package name from the nearest Cargo.toml."""
    d = path.parent
    while d != repo:
        toml = d / "Cargo.toml"
        if toml.exists():
            m = re.search(r'^name\s*=\s*"([^"]+)"', toml.read_text(), re.M)
            return m.group(1) if m else None
        d = d.parent
    return None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--max-seeds", type=int, default=4)
    args = ap.parse_args()
    repo = Path(args.repo).resolve()
    seeds = generate(repo, args.max_seeds)
    Path(args.out).write_text(json.dumps(seeds, indent=1))
    print(f"wrote {len(seeds)} seeds to {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
