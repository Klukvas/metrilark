#!/usr/bin/env python3
"""Changes to wire and storage formats carry a release label (operations,
«Выкат, откат и совместимость версий»).

A change is labelled when the branch touches event.schema.json, or a changed
line in crates/ or migrations/ mentions payload_format, mapping_v or
cleaner_version in any case and with any suffix (PAYLOAD_FORMAT, mapping_v2).
Such a change needs a label starting with "release:" in CI_RELEASE_LABEL
(comma-separated): in GitHub Actions the pull request's labels (O-8), locally
by hand, e.g.
  CI_RELEASE_LABEL=release:payload-format scripts/ci.sh --only release-label

The diff is taken from the merge base with CI_BASE_REF, else origin/main,
else main. On a push to main the diff is empty by construction, so the check
bites on pull requests and branches. Under CI=true a missing base is an error.

Usage: python3 -I scripts/ci/release_label.py
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

WATCHED_FILES = ("docs/contracts/event.schema.json",)
WATCHED_WORDS = re.compile(r"(?<![a-z0-9])(payload_format|mapping_v|cleaner_version)", re.IGNORECASE)
CODE_PATHS = ("crates/", "migrations/")
CONTROLS_CAUGHT = (
    "+pub const PAYLOAD_FORMAT: u8 = 2;",
    "-    mapping_v2 = 3,",
    "+const CLEANER_VERSION: &str = \"2026.11\";",
)
CONTROLS_IGNORED = ("+let payload = format!(\"{x}\");", "+// unrelated mappings")


class BaseRefError(Exception):
    pass


def git(*args: str) -> str:
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def resolves(ref: str) -> bool:
    return subprocess.run(["git", "rev-parse", "--verify", "--quiet", ref], capture_output=True).returncode == 0


def base_ref() -> str | None:
    explicit = os.environ.get("CI_BASE_REF")
    if explicit:
        if not resolves(explicit):
            raise BaseRefError(f"CI_BASE_REF={explicit} does not resolve; fetch it (actions/checkout fetch-depth: 0)")
        return explicit
    return next((ref for ref in ("origin/main", "main") if resolves(ref)), None)


def watched(line: str) -> str | None:
    if line[:1] not in "+-" or line.startswith(("+++", "---")):
        return None
    match = WATCHED_WORDS.search(line)
    return match.group(1) if match else None


def reasons(base: str) -> list[str]:
    merge_base = git("merge-base", base, "HEAD").strip()
    changed = [path for path in git("diff", "--name-only", "-z", merge_base).split("\0") if path]
    found = [f"{path} changed" for path in changed if path in WATCHED_FILES]
    code = [path for path in changed if path.startswith(CODE_PATHS)]
    if code:
        for line in git("diff", "-U0", merge_base, "--", *code).splitlines():
            word = watched(line)
            if word:
                found.append(f"line touches {word}: {line[:100]}")
    return found


def controls_hold() -> bool:
    return all(watched(line) for line in CONTROLS_CAUGHT) and not any(watched(line) for line in CONTROLS_IGNORED)


def main() -> int:
    if not controls_hold():
        print("release label: control lines are misclassified, the pattern is broken", file=sys.stderr)
        return 1
    try:
        base = base_ref()
    except BaseRefError as error:
        print(f"release label: {error}", file=sys.stderr)
        return 1
    if base is None:
        if os.environ.get("CI") == "true":
            print("release label: no base branch to compare with in CI", file=sys.stderr)
            return 1
        print("release label: no base branch to compare with; nothing to check")
        return 0
    found = reasons(base)
    labels = [item.strip() for item in os.environ.get("CI_RELEASE_LABEL", "").split(",")]
    label = next((item for item in labels if item.startswith("release:")), "")
    if not found:
        print(f"release label: no wire or storage format change since {base}")
        return 0
    if label:
        print(f"release label: {label} covers {len(found)} format change(s)")
        return 0
    for reason in found:
        print(f"release label: {reason}", file=sys.stderr)
    print("release label: add a `release:…` label to the PR (locally: CI_RELEASE_LABEL=release:…)", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
