#!/usr/bin/env python3
"""Rehearsal of the release job's build half in `ci` (job release-build).

Runs the `run:` script of a step of .github/workflows/release.yml (job
`release`) exactly as written, so the rehearsal cannot drift from the release:
the calling ci.yml step provides the values the release step reads through its
`env:`, and a name it does not provide stops the rehearsal before the script
runs. No secret and no host is involved: the steps that log in, upload or
deploy are never run here.

The single profile only accepts a bare Docker Hub namespace, so the
rehearsal sends the push to a registry on the runner by putting its address in
front of every image reference (`local-refs`), and takes the address off the
pinned lock again before the bundle (`hub-lock`). The digests stay the
registry's own.

Usage (in the CI venv, PyYAML):
  release_rehearsal.py run "<release step name>"
  release_rehearsal.py local-refs <registry> <images.refs>
  release_rehearsal.py hub-lock <registry> <images.lock>
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release.yml"
REGISTRY = re.compile(r"^(localhost|127\.0\.0\.1):[0-9]{1,5}$")
LOCK_LINE = re.compile(r"^(images\.[a-z_]+) (\S+)$")
UNSUPPORTED_KEYS = {"shell", "working-directory"}


class RehearsalError(Exception):
    pass


def release_step(name: str, workflow: Path = WORKFLOW) -> dict:
    steps = yaml.safe_load(workflow.read_text())["jobs"]["release"]["steps"]
    found = [step for step in steps if step.get("name") == name]
    if len(found) != 1 or "run" not in found[0]:
        raise RehearsalError(f"release.yml has no single run step named {name!r}")
    # The rehearsal runs every script with bash -e from the checkout root: a step
    # that sets its own shell or directory would run differently here.
    unsupported = sorted(set(found[0]) & UNSUPPORTED_KEYS)
    if unsupported:
        raise RehearsalError(f"{name!r} sets {', '.join(unsupported)}, which the rehearsal does not reproduce")
    return found[0]


def run_step(name: str, environ: dict[str, str], workflow: Path = WORKFLOW) -> int:
    step = release_step(name, workflow)
    missing = sorted(set(step.get("env", {})) - set(environ))
    if missing:
        raise RehearsalError(f"the rehearsal of {name!r} does not provide: {' '.join(missing)}")
    # Same as a run step without `shell:` on a Linux runner: bash -e.
    return subprocess.run(["bash", "-e", "-c", step["run"]], env=environ, check=False).returncode


def checked_registry(registry: str) -> str:
    if not REGISTRY.match(registry):
        raise RehearsalError(f"not a registry on the runner: {registry!r}")
    return registry


def local_refs(registry: str, text: str) -> str:
    """`<key> <ref>` lines of images.refs, each ref under the runner's registry."""
    prefix = checked_registry(registry) + "/"
    lines = []
    for line in text.splitlines():
        key, ref = line.split(" ", 1)
        if ref.startswith(prefix):
            raise RehearsalError(f"{key} is already under {registry}")
        lines.append(f"{key} {prefix}{ref}")
    return "".join(f"{line}\n" for line in lines)


def hub_lock(registry: str, text: str) -> str:
    """images.lock as the release writes it: the runner's registry taken off every ref."""
    prefix = checked_registry(registry) + "/"
    lines = []
    for line in text.splitlines():
        match = LOCK_LINE.match(line)
        if match is None or not match.group(2).startswith(prefix):
            raise RehearsalError(f"not a lock line under {registry}: {line!r}")
        lines.append(f"{match.group(1)} {match.group(2)[len(prefix):]}")
    return "".join(f"{line}\n" for line in lines)


def rewrite(path: Path, transform) -> None:
    path.write_text(transform(path.read_text()))


def main(argv: list[str]) -> int:
    try:
        if len(argv) == 2 and argv[0] == "run":
            return run_step(argv[1], dict(os.environ))
        if len(argv) == 3 and argv[0] == "local-refs":
            rewrite(Path(argv[2]), lambda text: local_refs(argv[1], text))
            return 0
        if len(argv) == 3 and argv[0] == "hub-lock":
            rewrite(Path(argv[2]), lambda text: hub_lock(argv[1], text))
            return 0
    except RehearsalError as error:
        print(f"release-rehearsal: {error}", file=sys.stderr)
        return 1
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
