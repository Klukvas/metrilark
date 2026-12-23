#!/usr/bin/env python3
"""Bounded pinned artifact writer, owned/reaped by the independent writer guardian."""
from __future__ import annotations

import hashlib
import json
import os
import sys
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from vm.bootstrap import ARTIFACTS, BASE
from vm.control import RUNTIME, Blocked, owned_path
from vm.disk import MONITOR_HEADROOM, require_space


def download(config: dict) -> dict:
    directory = owned_path(Path(config["directory"]), RUNTIME)
    relative = config["artifact"]
    if relative not in ARTIFACTS or config["sha256"] != ARTIFACTS[relative]:
        raise Blocked("download must match an embedded official artifact checksum")
    target = owned_path(Path(config["target"]), directory)
    partial = owned_path(Path(config["partial"]), directory)
    if target.exists() or target.is_symlink():
        raise Blocked("refusing to replace an existing complete artifact")
    require_space(1024**3, phase="independently owned download allocation")
    with urllib.request.urlopen(BASE + relative, timeout=30) as response, partial.open("xb") as output:
        while chunk := response.read(1024 * 1024):
            if output.tell() + len(chunk) > 1024**3:
                raise Blocked("pinned bootstrap artifact exceeded the 1 GiB bound")
            require_space(MONITOR_HEADROOM + len(chunk), phase="download chunk allocation")
            output.write(chunk)
    with partial.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if digest != config["sha256"]:
        raise Blocked("download checksum mismatch")
    # A no-replace commit preserves any pre-existing/foreign target. If the owner
    # dies between link/unlink, the guardian removes only the partial name; the
    # complete verified artifact is preserved.
    os.link(partial, target)
    partial.unlink()
    return {"sha256": digest, "bytes": target.stat().st_size, "url": BASE + relative}


def main() -> None:
    print(json.dumps(download(json.loads(Path(sys.argv[1]).read_text()))), flush=True)


if __name__ == "__main__":
    main()
