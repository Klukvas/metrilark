#!/usr/bin/env python3
"""Orphaned cargo cache volumes of deleted worktrees.

    python3 -I scripts/ci/cache_prune.py             dry run: what `--apply` would remove
    python3 -I scripts/ci/cache_prune.py --apply     `docker volume rm` of the orphans only
    python3 -I scripts/ci/cache_prune.py --warn      one line when orphans are heavy (never fails)

The Docker-building CI steps name their cargo cache volume after the absolute
root of the worktree (`journal_e5.cache_volume`, steps e5, s8 and the stand
build). Nothing removed a volume with its worktree: on 2026-12-22 22 of them
held 146 GB and filled the Docker VM disk. A volume is an orphan when its tag
belongs to no existing worktree of `git worktree list`. Only names of exactly
that shape are looked at; data volumes, other projects and anonymous volumes
never match. No `-f`, no prune command: a volume in use is reported and kept.
"""
from __future__ import annotations

import argparse
import importlib.util
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Callable, Sequence

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WARN_THRESHOLD_GIB = 20
DOCKER_TIMEOUT_SECONDS = 120
# --warn runs inside other steps: all its docker and git calls together stay under this.
WARN_BUDGET_SECONDS = 15.0
SENTINEL_STEP = "@step@"
SENTINEL_ROOT = "/"
UNITS = {"B": 1, "KB": 10**3, "MB": 10**6, "GB": 10**9, "TB": 10**12,
         "KIB": 2**10, "MIB": 2**20, "GIB": 2**30, "TIB": 2**40}

Runner = Callable[[Sequence[str]], "subprocess.CompletedProcess[str]"]


@dataclass(frozen=True)
class Volume:
    name: str
    tag: str
    size_bytes: int | None


def sibling(name: str) -> ModuleType:
    """A neighbouring script, loaded once under its own name (as journal_e8.py does)."""
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {name}.py next to cache_prune.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def cache_steps() -> tuple[str, ...]:
    """Every build step that names a cache volume, read from the scripts that own them."""
    return (sibling("journal_e5").CACHE_STEP, sibling("journal_e8").CACHE_STEP,
            sibling("staging_build").LINUX_CACHE_STEP)


def cache_pattern(steps: Sequence[str] | None = None) -> re.Pattern[str]:
    """The exact shape of `journal_e5.cache_volume`, cut out of its own output."""
    journal = sibling("journal_e5")
    name = journal.cache_volume(SENTINEL_STEP, SENTINEL_ROOT)
    tag = journal.root_tag(SENTINEL_ROOT)
    head, tail = name.split(SENTINEL_STEP)
    if not tail.endswith(tag):
        raise RuntimeError(f"unexpected cache volume name shape: {name}")
    step_alternatives = "|".join(re.escape(step) for step in (cache_steps() if steps is None else steps))
    return re.compile(
        rf"^{re.escape(head)}(?:{step_alternatives}){re.escape(tail[:-len(tag)])}([0-9a-f]{{{len(tag)}}})$")


def docker(argv: Sequence[str], timeout: float = DOCKER_TIMEOUT_SECONDS) -> "subprocess.CompletedProcess[str]":
    return subprocess.run(["docker", *argv], text=True, capture_output=True, timeout=timeout)


def git(argv: Sequence[str], timeout: float = DOCKER_TIMEOUT_SECONDS) -> "subprocess.CompletedProcess[str]":
    return subprocess.run(["git", "-C", str(ROOT), *argv], text=True, capture_output=True, timeout=timeout)


def within_budget(runs: Sequence[Callable[..., "subprocess.CompletedProcess[str]"]], budget_seconds: float,
                  clock: Callable[[], float] = time.monotonic) -> list[Runner]:
    """The `runs` whose calls together share one time budget; an exhausted budget is a timeout."""
    deadline = clock() + budget_seconds

    def limited(run: Callable[..., "subprocess.CompletedProcess[str]"]) -> Runner:
        def call(argv: Sequence[str]) -> "subprocess.CompletedProcess[str]":
            remaining = deadline - clock()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(list(argv), budget_seconds)
            return run(argv, timeout=remaining)
        return call
    return [limited(run) for run in runs]


def live_worktree_tags(run_git: Runner = git, exists: Callable[[Path], bool] | None = None) -> set[str]:
    """Tags of every registered worktree whose directory still exists."""
    result = run_git(["worktree", "list", "--porcelain"])
    if result.returncode:
        raise RuntimeError(f"git worktree list failed: {result.stderr.strip()[:300]}")
    journal = sibling("journal_e5")
    tags: set[str] = set()
    own_tags = {journal.root_tag(ROOT), journal.root_tag(ROOT.resolve())}
    for line in result.stdout.splitlines():
        if not line.startswith("worktree "):
            continue
        root = Path(line.removeprefix("worktree "))
        if (exists or Path.is_dir)(root):
            tags.update(journal.root_tag(path) for path in (root, root.resolve()))
    # An unrecognised listing would make every volume look orphaned: refuse instead of guessing.
    if not tags:
        raise RuntimeError("git worktree list named no existing worktree; refusing to treat every cache volume as orphaned")
    if not tags & own_tags:
        raise RuntimeError(f"this checkout ({ROOT}) is not in `git worktree list`; "
                           "refusing to treat every cache volume as orphaned")
    return tags


def parse_size(text: str) -> int | None:
    match = re.fullmatch(r"([0-9]+(?:\.[0-9]+)?)\s*([A-Za-z]+)", text.strip())
    if not match or match.group(2).upper() not in UNITS:
        return None
    return int(float(match.group(1)) * UNITS[match.group(2).upper()])


def volume_sizes(run_docker: Runner = docker) -> dict[str, int]:
    """Sizes from the text table of `docker system df -v`; empty when it cannot be read."""
    result = run_docker(["system", "df", "-v"])
    if result.returncode:
        return {}
    sizes: dict[str, int] = {}
    in_volumes = False
    for line in result.stdout.splitlines():
        if line.startswith("Local Volumes space usage"):
            in_volumes = True
        elif in_volumes and not line.strip():
            if sizes:
                break
        elif in_volumes:
            fields = line.split()
            size = parse_size(fields[-1]) if len(fields) == 3 else None
            if size is not None:
                sizes[fields[0]] = size
    return sizes


def cache_volumes(run_docker: Runner = docker) -> list[Volume]:
    listing = run_docker(["volume", "ls", "--quiet"])
    if listing.returncode:
        raise RuntimeError(f"docker volume ls failed: {listing.stderr.strip()[:300]}")
    pattern = cache_pattern()
    matches = [(name, found.group(1)) for name in listing.stdout.split()
               if (found := pattern.match(name))]
    sizes = volume_sizes(run_docker) if matches else {}
    return [Volume(name, tag, sizes.get(name)) for name, tag in sorted(matches)]


def orphans(volumes: Sequence[Volume], live_tags: set[str]) -> list[Volume]:
    return [volume for volume in volumes if volume.tag not in live_tags]


def format_size(size_bytes: int | None) -> str:
    return "size unknown" if size_bytes is None else f"{size_bytes / 2**30:.1f} GiB"


def total_known_gib(volumes: Sequence[Volume]) -> float:
    return sum(volume.size_bytes or 0 for volume in volumes) / 2**30


def report(volumes: Sequence[Volume], kept: int, verb: str) -> None:
    for volume in volumes:
        print(f"  {volume.name}  {format_size(volume.size_bytes)}")
    print(f"cache-prune: {len(volumes)} orphaned cache volume(s), {total_known_gib(volumes):.1f} GiB known; "
          f"{kept} kept for existing worktrees; {verb}")


def remove_volumes(volumes: Sequence[Volume], run_docker: Runner = docker) -> tuple[list[str], list[str]]:
    """`docker volume rm` one by one; returns (removed, kept because in use). Other failures raise."""
    removed: list[str] = []
    in_use: list[str] = []
    for volume in volumes:
        result = run_docker(["volume", "rm", volume.name])
        message = result.stderr.strip()
        if result.returncode == 0 or "no such volume" in message.lower():
            removed.append(volume.name)
        elif "in use" in message.lower():
            in_use.append(volume.name)
        else:
            raise RuntimeError(f"docker volume rm {volume.name} failed: {message[:300]}")
    return removed, in_use


def warning_line(run_docker: Runner = docker, run_git: Runner = git) -> str | None:
    """One line when orphans are heavy (or their size is unreadable); None when nothing to say."""
    found = orphans(cache_volumes(run_docker), live_worktree_tags(run_git))
    if not found:
        return None
    unknown = any(volume.size_bytes is None for volume in found)
    if total_known_gib(found) < WARN_THRESHOLD_GIB and not unknown:
        return None
    names = ", ".join(volume.name for volume in found)
    return (f"cache-prune: {len(found)} orphaned cargo cache volume(s) of deleted worktrees "
            f"({total_known_gib(found):.1f} GiB known{', some sizes unknown' if unknown else ''}): {names}; "
            f"run `python3 -I scripts/ci/cache_prune.py --apply`")


def run_warn(run_docker: Runner = docker, run_git: Runner = git) -> int:
    try:
        line = warning_line(run_docker, run_git)
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        print(f"cache-prune: cannot check cache volumes: {error}", file=sys.stderr)
        return 0
    if line:
        print(line, file=sys.stderr)
    return 0


def run_prune(apply: bool, run_docker: Runner = docker, run_git: Runner = git) -> int:
    volumes = cache_volumes(run_docker)
    live_tags = live_worktree_tags(run_git)
    found = orphans(volumes, live_tags)
    kept = len(volumes) - len(found)
    if not apply:
        print("cache-prune: volumes of OTHER clones of this repository on this machine look orphaned here too "
              "(only build cache is lost: a slower rebuild)")
        report(found, kept, "dry run, nothing removed (--apply removes them)")
        return 0
    removed, in_use = remove_volumes(found, run_docker)
    for name in in_use:
        print(f"cache-prune: {name} is in use, kept")
    report([v for v in found if v.name in removed], kept,
           f"removed {len(removed)}, kept in use {len(in_use)}")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true", help="remove the orphaned volumes (default: dry run)")
    mode.add_argument("--warn", action="store_true", help="print one line when orphans are heavy; always exit 0")
    args = parser.parse_args(argv)
    # Resolved here, not as default arguments, so a caller can substitute both.
    if args.warn:
        return run_warn(*within_budget((docker, git), WARN_BUDGET_SECONDS))
    try:
        return run_prune(args.apply, docker, git)
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        print(f"cache-prune: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
