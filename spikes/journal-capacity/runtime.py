"""Owned disposable fixture and append-only evidence helpers; no foreign cleanup."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import time
from typing import Any

ROOT = Path(__file__).resolve().parent
COMPOSE = ["docker", "compose", "-f", str(ROOT / "compose.yml")]
PROJECT = "metrilark-spike-journal-210"
RUN = ROOT / "results" / "stage1-20261113"


def digest(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def save(name: str, data: Any, *, raw: bool = False) -> Path:
    folder = RUN / "raw" if raw else RUN
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / f"{name}.json"
    if path.exists():
        raise FileExistsError(f"evidence already exists: {path}")
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
    return path


def disk_guard() -> int:
    result = subprocess.run(
        ["df", "-h", "/"], capture_output=True, text=True, check=True
    )
    print(result.stdout, flush=True)
    free = shutil.disk_usage(ROOT).free
    if free < 10 * 1024**3:
        raise RuntimeError("STOP: free disk below 10GiB")
    return free


def command(arguments: list[str], *, timeout: float = 30) -> str:
    return subprocess.run(
        arguments, check=True, capture_output=True, text=True, timeout=timeout
    ).stdout


def owned(service: str) -> str:
    if service not in ("primary", "standby", "control"):
        raise ValueError("foreign service")
    identifier = command([*COMPOSE, "ps", "-q", service]).strip()
    info = json.loads(command(["docker", "inspect", identifier]))[0]
    if info["Config"]["Labels"].get("com.docker.compose.project") != PROJECT:
        raise RuntimeError("foreign project")
    return identifier


def sql(statement: str, *, service: str = "primary", user: str = "postgres") -> str:
    return command(
        [
            "docker",
            "exec",
            owned(service),
            "psql",
            "-X",
            "-v",
            "ON_ERROR_STOP=1",
            "-At",
            "-U",
            user,
            "-d",
            "journal",
            "-c",
            statement,
        ],
        timeout=300,
    )


def execute(connection: Any, statement: str) -> dict[str, Any]:
    result = connection.query(statement)
    if result.get("errors") or result.get("eof"):
        raise RuntimeError(result)
    return result


def wait_sync() -> dict[str, Any]:
    from wire import Pg

    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        with Pg() as connection:
            rows = execute(
                connection,
                "SELECT state,sync_state,application_name FROM pg_stat_replication",
            )["rows"]
        if rows == [["streaming", "sync", "journal_standby"]]:
            return {"replication": rows, "utc_us": time.time_ns() // 1000}
        time.sleep(0.2)
    raise RuntimeError("synchronous standby not reachable in 60s")
