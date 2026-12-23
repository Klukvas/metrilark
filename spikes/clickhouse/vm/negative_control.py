"""Guest-only dirty-page control; imported by unit tests without touching files."""
from __future__ import annotations

import hashlib
import json
import os
import platform
import sys
import time
from pathlib import Path
from typing import BinaryIO

SIZE = 4 * 1024 * 1024


def write_and_verify(target: BinaryIO, data: bytes) -> dict:
    view = memoryview(data)
    written = 0
    calls = 0
    while written < len(view):
        count = target.write(view[written:])
        calls += 1
        if count is None or not 0 < count <= len(view) - written:
            raise RuntimeError("dirty control write made no progress or returned an invalid count")
        written += count
    target.seek(0)
    observed = target.read(len(data) + 1)
    expected_hash = hashlib.sha256(data).hexdigest()
    actual_hash = hashlib.sha256(observed).hexdigest()
    if len(observed) != len(data) or actual_hash != expected_hash:
        raise RuntimeError("guest-visible control content does not match the complete requested write")
    return {"bytes": len(data), "written_bytes": written, "write_calls": calls,
            "sha256": expected_hash, "guest_visible_sha256": actual_hash,
            "guest_visible_bytes": len(observed), "complete_write_verified": True}


def main() -> None:
    if platform.system() != "Linux" or not Path("/etc/metrilark-powercut/config.xml").is_file():
        raise RuntimeError("negative control may run only inside the prepared private Linux guest")
    phase = sys.argv[1]
    if phase not in {"baseline", "dirty"}:
        raise ValueError("expected baseline or dirty phase")
    data = (b"B" if phase == "baseline" else b"D") * SIZE
    path = Path("/var/lib/clickhouse/powercut-negative.bin")
    with path.open("w+b" if phase == "baseline" else "r+b", buffering=0) as target:
        result = write_and_verify(target, data)
        if phase == "baseline":
            os.fsync(target.fileno())
    if phase == "baseline":
        descriptor = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    print(json.dumps({**result, "phase": phase, "fsync_called": phase == "baseline",
                      "guest_completed_monotonic_ns": time.monotonic_ns()}))


if __name__ == "__main__":
    main()
