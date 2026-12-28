"""Shared helpers for the hook A/B harness.

Two problems this module solves:

* The hook only enriches while `.codegraph/index.stamp` matches the working
  tree. The harness rewrites fixture files, so it must write their real
  mtime/size back into the stamp — that is what a re-index would record.
* A benchmark that mutates a tracked file leaves an obvious `git diff` for the
  agent to find. The mutation is committed to a temporary commit so the tree
  looks clean, then `git reset --hard <base>` removes it after the run.
"""

from __future__ import annotations

import json
import subprocess
from pathlib import Path


def sh(cmd: list[str], cwd: Path, timeout: int = 900):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr


def sync_stamp(repo: Path, rel: str) -> None:
    """Record `rel`'s current mtime/size in `.codegraph/index.stamp`."""
    stamp = repo / ".codegraph/index.stamp"
    path = repo / rel
    if not stamp.exists() or not path.exists():
        return
    try:
        data = json.loads(stamp.read_text())
    except Exception:
        return
    target = str(path.resolve())
    st = path.stat()
    changed = False
    for entry in data.get("files", []):
        if entry.get("path") == target:
            entry["mtime_ms"] = int(st.st_mtime * 1000)
            entry["size"] = st.st_size
            changed = True
    if changed:
        stamp.write_text(json.dumps(data))


def git(repo: Path, *args: str, timeout: int = 120):
    return sh(["git", "-C", str(repo), *args], repo, timeout)


def git_head(repo: Path) -> str | None:
    rc, out = git(repo, "rev-parse", "HEAD")
    return out.strip() if rc == 0 else None


def tracked_clean(repo: Path) -> bool:
    """True when no tracked file has uncommitted changes.

    Untracked files (editor state, raw results) do not affect `git diff`, so
    they are allowed; requiring them away would make the harness unusable in a
    working clone.
    """
    rc, out = git(repo, "status", "--porcelain", "--untracked-files=no")
    return rc == 0 and out.strip() == ""


def temp_commit(repo: Path, paths: list[str], message: str) -> bool:
    """Commit only `paths` so the mutation is invisible to `git diff`."""
    rc, _ = git(repo, "add", "--", *paths)
    if rc != 0:
        return False
    rc, _ = git(
        repo,
        "-c",
        "user.name=hook-bench",
        "-c",
        "user.email=hook-bench@local",
        "commit",
        "-m",
        message,
        "--no-verify",
    )
    return rc == 0


def reset_hard(repo: Path, rev: str) -> None:
    git(repo, "reset", "--hard", rev)
