"""Atomic evidence for completed journal gates; pure composition is testable offline."""
from __future__ import annotations

import hashlib
import json
import os
import runpy
import subprocess
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


def compose(root: Path, commit: str, tree_clean: bool, timestamp: str,
            counts: dict[str, int]) -> dict[str, Any]:
    if "ingest-stack" in counts and (type(counts["ingest-stack"]) is not int or counts["ingest-stack"] < 1):
        raise RuntimeError("journal evidence: invalid ingest-stack count")
    policy = json.loads((root / "scripts/ci/journal_policy.json").read_text())
    migrations = {
        str(path.relative_to(root)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted((root / "migrations/journal").glob("*.sql"))
    }
    assert migrations, "journal evidence requires migration hashes"
    return {"commit": commit, "tree_clean": tree_clean, "utc_time": timestamp,
            "policy_version": policy["version"], "migration_sha256": migrations,
            "counts": dict(sorted(counts.items()))}


def encoded(payload: dict[str, Any]) -> bytes:
    return (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode()


def write(root: Path, gate: str, counts: dict[str, int]) -> Path:
    if gate == "journal-live":
        registered = runpy.run_path(str(root / "scripts/ci/ingest_stack.py"))["EXPECTED_TESTS"]
        required = len(registered)
        if type(counts.get("ingest-stack")) is not int or counts["ingest-stack"] != required or required < 1:
            raise RuntimeError("journal-live evidence: ingest-stack count missing or incomplete")
    def git(*args: str) -> str:
        return subprocess.run(["git", *args], cwd=root, text=True,
                              capture_output=True, check=True).stdout.strip()

    payload = compose(root, git("rev-parse", "HEAD"), not git("status", "--porcelain"),
                      datetime.now(timezone.utc).isoformat(), counts)
    data = encoded(payload)
    destination = root / "target/ci/evidence" / f"{gate}.json"
    destination.parent.mkdir(parents=True, exist_ok=True)
    # A same-directory rename keeps readers from observing a partial document.
    temporary: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as stream:
            temporary = Path(stream.name)
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        temporary.replace(destination)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    print(f"journal-evidence: {destination} sha256={hashlib.sha256(data).hexdigest()}", flush=True)
    return destination
