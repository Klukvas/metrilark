"""Reserve bootstrap headroom and stop exact owned writer processes at the floor."""
from __future__ import annotations

import shutil
import json
import select
import subprocess
import sys
import time
import uuid
from pathlib import Path

from harness import ROOT
from vm.control import Blocked
from vm.lifecycle import write_owned_json, stop_safe_cleanup, raise_if_stopped

GIB = 1024**3
DISK_FLOOR = 10 * GIB
BOOTSTRAP_HEADROOM = 8 * GIB
RUNTIME_HEADROOM = 2 * GIB
MONITOR_HEADROOM = 64 * 1024**2


def require_space(allocation: int = 0, *, phase: str) -> int:
    available = shutil.disk_usage(ROOT).free
    if available < DISK_FLOOR + allocation:
        raise Blocked(f"host disk budget unavailable during {phase}: free={available}, "
                      f"floor={DISK_FLOOR}, reserved_allocation={allocation}")
    return available


def guarded_operation(config: dict, directory: Path) -> dict:
    raise_if_stopped()
    operation_id = uuid.uuid4().hex
    config = {**config, "directory": str(directory), "run_id": directory.name,
              "operation_id": operation_id}
    path = directory / f"writer-{operation_id}.json"
    write_owned_json(path, config, directory.name, create=True)
    guardian = subprocess.Popen([sys.executable, str(Path(__file__).with_name("writer.py")), str(path)],
                                 cwd=directory, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL, text=True, start_new_session=True)
    try:
        assert guardian.stdout is not None
        started = time.monotonic()
        last_update = started
        while True:
            readable, _, _ = select.select([guardian.stdout], [], [], 0.5)
            if readable:
                line = guardian.stdout.readline()
                if not line:
                    raise Blocked("independent bootstrap guardian exited without a result")
                result = json.loads(line)
                guardian.wait(timeout=30)
                if result.get("status") != "DONE":
                    raise Blocked(f"independent bootstrap operation blocked: {result}")
                return result["result"]
            if time.monotonic() - started > config["timeout"] + 60:
                raise Blocked("bootstrap guardian exceeded operation plus cleanup timeout")
            if time.monotonic() - last_update >= 30:
                print("WIP | role=developer | phase=prepare | action=waiting for owned bootstrap guardian", flush=True)
                last_update = time.monotonic()
    finally:
        # EOF is also delivered by the kernel on owner SIGKILL. The independent
        # guardian retains ownership of/reaps the actual writer and cleans its claims.
        with stop_safe_cleanup():
            try:
                if guardian.stdin is not None and not guardian.stdin.closed:
                    guardian.stdin.close()
            finally:
                with stop_safe_cleanup():
                    guardian.wait(timeout=30)


def monitored_writer(argv: list[str], *, allocation: int, timeout: float, directory: Path,
                     cleanup_paths: tuple[Path, ...] = ()) -> str:
    require_space(allocation, phase=f"before {argv[0]}")
    result = guarded_operation({"kind": "command", "argv": argv, "allocation": allocation,
                                "timeout": timeout, "cleanup_paths": [str(path) for path in cleanup_paths]}, directory)
    return result["stdout"]
