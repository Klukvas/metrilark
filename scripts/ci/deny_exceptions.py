#!/usr/bin/env python3
"""Every exception in deny.toml has a reason and an expiry date (ADR-0009).

An exception is any entry of advisories.ignore, licenses.exceptions,
licenses.clarify, bans.skip, bans.skip-tree, bans.deny[].wrappers (as part of
its deny entry), sources.allow-git, sources.allow-org and graph.exclude. Its
`reason` must end with "until YYYY-MM-DD", and the date must not have passed.
A bare string entry has no reason and fails. A control run checks that a
dateless and an expired entry are both caught.

Usage: python3 -I scripts/ci/deny_exceptions.py deny.toml
"""
from __future__ import annotations

import re
import sys
import tomllib
from datetime import date
from pathlib import Path

UNTIL = re.compile(r"until (\d{4}-\d{2}-\d{2})\s*$")
SECTIONS = (
    ("advisories", "ignore"), ("licenses", "exceptions"), ("licenses", "clarify"),
    ("bans", "skip"), ("bans", "skip-tree"), ("sources", "allow-git"), ("sources", "allow-org"),
    ("graph", "exclude"),
)
# Entries here are plain strings or have no reason field in cargo-deny's schema:
# any entry is a policy change for ADR-0009, not a dated exception.
BANNED_WITHOUT_ADR = ("sources.allow-git", "sources.allow-org", "graph.exclude", "licenses.clarify")
CONTROL = {
    "advisories": {"ignore": [{"id": "RUSTSEC-0000-0000", "reason": "no date"}]},
    "bans": {"skip": [{"crate": "x", "reason": "old; until 2000-01-01"}]},
    "sources": {"allow-git": ["https://example.invalid/repo"]},
}


def entries(config: dict) -> list[tuple[str, object]]:
    """Every exception in the config, labelled by where it lives."""
    found = []
    for section, key in SECTIONS:
        value = config.get(section, {}).get(key, [])
        found += [(f"{section}.{key}", entry) for entry in (value if isinstance(value, list) else [value])]
    found += [("bans.deny.wrappers", entry) for entry in config.get("bans", {}).get("deny", [])
              if isinstance(entry, dict) and entry.get("wrappers")]
    return found


def problems(config: dict, today: date) -> list[str]:
    found: list[str] = []
    for where, entry in entries(config):
        name = entry if isinstance(entry, str) else entry.get("id") or entry.get("crate") or entry
        reason = entry.get("reason", "") if isinstance(entry, dict) else ""
        match = UNTIL.search(reason)
        if where in BANNED_WITHOUT_ADR:
            found.append(f"{where}: {name} is not allowed without an ADR-0009 change (no reason field possible)")
        elif not match:
            found.append(f"{where}: {name} has no reason ending in 'until YYYY-MM-DD'")
        elif date.fromisoformat(match.group(1)) < today:
            found.append(f"{where}: {name} expired on {match.group(1)}")
    return found


def main() -> int:
    if len(problems(CONTROL, date(2026, 1, 1))) != 3:
        print("deny exceptions: control entries were not all caught, the check is broken", file=sys.stderr)
        return 1
    path = Path(sys.argv[1] if len(sys.argv) > 1 else "deny.toml")
    found = problems(tomllib.loads(path.read_text()), date.today())
    for problem in found:
        print(f"deny exceptions: {problem}", file=sys.stderr)
    if not found:
        print("deny exceptions: every exception has a reason and a future date")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
