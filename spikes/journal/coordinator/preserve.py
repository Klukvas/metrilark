"""Archive raw bytes first, then resolve exact or explicitly ambiguous freeze provenance."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import time
from typing import Iterable, Any


def parsed(path: Path) -> dict[str, Any] | None:
    try:
        value = json.loads(path.read_bytes())
        return value if isinstance(value, dict) else None
    except (ValueError, UnicodeError):
        return None


def preserve_before_write(
    paths: Iterable[Path], freeze: Path | None = None
) -> Path | None:
    existing = tuple(path for path in paths if path.exists())
    if not existing:
        return None
    directory = existing[0].parent / "history" / "overwrites" / str(time.time_ns())
    directory.mkdir(parents=True, exist_ok=False)
    records = []

    def archive(source: Path) -> None:
        raw = source.read_bytes()
        with (directory / source.name).open("xb") as output:
            output.write(raw)
        records.append(
            {
                "original_path": str(source),
                "archive_name": source.name,
                "sha256": hashlib.sha256(raw).hexdigest(),
            }
        )

    for source in existing:
        archive(source)
    data = next(
        (
            value
            for path in existing
            if path.suffix == ".json" and (value := parsed(path)) is not None
        ),
        None,
    )
    candidates = tuple(
        path
        for path in (
            (freeze, *(freeze.parent / "history").glob("strict-freeze-*.json"))
            if freeze is not None
            else ()
        )
        if path is not None and path.exists()
    )
    resolution = "context-only; no embedded provenance in original artifact"
    selected = candidates
    failure = None
    if data and data.get("freeze_sha256"):
        selected = tuple(
            path
            for path in candidates
            if hashlib.sha256(path.read_bytes()).hexdigest() == data["freeze_sha256"]
            and (
                data.get("freeze_run_id") is None
                or (parsed(path) or {}).get("run_id") == data["freeze_run_id"]
            )
        )
        resolution = "exact original freeze content hash/run_id"
        if not selected:
            failure = "original exact freeze unavailable; refusing overwrite"
    elif data and data.get("binary_sha256"):
        selected = tuple(
            path
            for path in candidates
            if (parsed(path) or {}).get("binary_sha256") == data["binary_sha256"]
        )
        resolution = (
            "legacy same-binary candidates; ambiguous, all preserved"
            if len(selected) > 1
            else "legacy single same-binary candidate; exact run identity unproven"
        )
        if not selected:
            failure = (
                "original legacy freeze candidates unavailable; refusing overwrite"
            )
    elif data is None:
        resolution = "invalid/partial JSON preserved as bytes; all available freeze context preserved"
    seen = set()
    for source in selected:
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        if digest not in seen:
            archive(source)
            seen.add(digest)
    (directory / "preservation.json").write_text(
        json.dumps(
            {
                "purpose": "exact before-overwrite JSON/stderr; no guessed freeze identity",
                "freeze_resolution": resolution,
                "failure": failure,
                "files": records,
            },
            indent=2,
        )
        + "\n"
    )
    if failure:
        raise RuntimeError(failure)
    return directory
