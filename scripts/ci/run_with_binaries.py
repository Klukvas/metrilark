#!/usr/bin/env python3
"""Runs a command while the named binaries listen on the CI ports.

Usage: python3 -I scripts/ci/run_with_binaries.py api [ingest] -- command args…
Binaries come from CI_BIN_DIR; ports and bind address from the CI env that
scripts/ci.sh loads. Each binary must report ready on /readyz within 30 s.
"""
from __future__ import annotations

import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

PORTS = {
    "api": ("METRILARK__API__LISTEN_ADDR", "CI_API_PORT", "METRILARK__API__OPS_LISTEN_ADDR", "CI_API_OPS_PORT"),
    "ingest": ("METRILARK__INGEST__LISTEN_ADDR", "CI_INGEST_PORT", "METRILARK__INGEST__OPS_LISTEN_ADDR", "CI_INGEST_OPS_PORT"),
}


def ready(port: str) -> bool:
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/readyz", timeout=2) as response:
            return response.status == 200
    except (urllib.error.URLError, OSError):
        return False


def main() -> int:
    if "--" not in sys.argv:
        print(__doc__, file=sys.stderr)
        return 2
    split = sys.argv.index("--")
    names, command = sys.argv[1:split], sys.argv[split + 1:]
    bind = os.environ.get("CI_BIND", "127.0.0.1")
    children = []
    try:
        for name in names:
            listen, port, ops_listen, ops_port = PORTS[name]
            child_env = {**os.environ, listen: f"{bind}:{os.environ[port]}", ops_listen: f"{bind}:{os.environ[ops_port]}"}
            children.append(subprocess.Popen([str(Path(os.environ["CI_BIN_DIR"]) / name)], env=child_env))
            deadline = time.monotonic() + 30
            while not ready(os.environ[ops_port]):
                if time.monotonic() > deadline:
                    print(f"run_with_binaries: {name} not ready in 30 s", file=sys.stderr)
                    return 1
                time.sleep(0.5)
        return subprocess.run(command, check=False).returncode
    finally:
        for child in children:
            child.terminate()
            child.wait(timeout=15)


if __name__ == "__main__":
    sys.exit(main())
