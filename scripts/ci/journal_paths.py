#!/usr/bin/env python3
"""Decide whether the journal live gate is required, including local changes."""
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PREFIXES = (
    "migrations/journal/", "crates/ingestion/src/budget_sampler/",
    "crates/ingestion/src/journal_", "crates/ingestion/tests/journal_",
    "scripts/ci/journal_",
    # The binaries that run the journal jobs: their tests on real databases
    # (real path, the assembled stack) exist only in the live gate.
    "crates/ingest/", "crates/worker/", "scripts/ci/ingest_",
)
EXACT = frozenset({
    "scripts/ci/lib.sh", "scripts/ci/steps.sh", "scripts/ci.sh",
    "docker-compose.dev.yml",
})


class GitError(Exception):
    """Git cannot establish a safe diff; require live acceptance."""


def classify(paths: list[str], merge_base: str) -> str:
    changed = sorted(path for path in set(paths) if path in EXACT or path.startswith(PREFIXES))
    if changed:
        # repr keeps unusual git filenames on the single output line.
        return f"required: journal path changed: {changed[0]!r}"
    return f"deferred: no journal paths changed since {merge_base}"


def git(*args: str) -> str:
    try:
        return subprocess.run(
            ["git", *args], cwd=ROOT, capture_output=True, text=True, check=True,
        ).stdout
    except (OSError, UnicodeError, subprocess.CalledProcessError) as error:
        raise GitError("git inspection failed") from error


def resolves(ref: str) -> bool:
    try:
        result = subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet", ref], cwd=ROOT, capture_output=True,
        )
    except OSError as error:
        raise GitError("git ref resolution failed") from error
    if result.returncode not in (0, 1):
        raise GitError(f"git ref resolution failed (exit {result.returncode})")
    return result.returncode == 0


def decision() -> str:
    explicit = os.environ.get("CI_BASE_REF")
    base = explicit or next((ref for ref in ("origin/main", "main") if resolves(ref)), None)
    if base is None or (explicit and not resolves(explicit)):
        return "required: base ref unresolved; journal live gate fails closed"
    merge_base = git("merge-base", base, "HEAD").strip()
    if not merge_base:
        return "required: merge base unresolved; journal live gate fails closed"
    if merge_base == git("rev-parse", "HEAD").strip():
        # On the base itself the branch diff is empty by construction, so judge the
        # commit that just landed: the first parent of a merge spans all it brought in.
        if not resolves("HEAD^1"):
            return "required: no parent commit to compare; journal live gate fails closed"
        merge_base = git("rev-parse", "HEAD^1").strip()
    # A move out of the journal still changes its old path and requires live CI.
    paths = git("diff", "--no-renames", "--name-only", "-z", merge_base, "--").split("\0")
    untracked = git("ls-files", "--others", "--exclude-standard", "-z").split("\0")
    return classify([path for path in (*paths, *untracked) if path], merge_base)


def main() -> int:
    try:
        reason = decision()
    except GitError:
        reason = "required: git inspection failed; journal live gate fails closed"
    except Exception as error:
        print(f"journal-paths: classifier error: {error}", file=sys.stderr)
        print("required: journal path classifier error")
        return 2
    print(reason)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
