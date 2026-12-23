"""Owned Docker fixtures, monotonic state barriers, and durable small evidence."""

from __future__ import annotations

import json
from functools import wraps
from pathlib import Path
import subprocess
import time
from typing import Callable, Any
from wire import Pg

ROOT = Path(__file__).resolve().parents[1]
PROJECT = "metrilark-spike-journal-200"
IMAGE = "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5"


def docker(*args: str) -> str:
    return subprocess.check_output(["docker", *args], text=True, timeout=50).strip()


def compose(*args: str) -> str:
    return docker(
        "compose", "--env-file", "/dev/null", "-f", str(ROOT / "compose.yml"), *args
    )


def owned(service: str) -> str:
    container = compose("ps", "-aq", service)
    data = json.loads(docker("inspect", container))[0]
    labels = data["Config"]["Labels"]
    assert labels["com.docker.compose.project"] == PROJECT
    assert labels["metrilark.spike.owner"] == "journal-200"
    assert data["Config"]["Image"] == IMAGE
    return container


def until(predicate: Callable[[], Any], timeout: float = 10) -> Any:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.025)
    raise TimeoutError("state precondition not observed before monotonic deadline")


def receiver_signal(signal: str) -> int:
    container = owned("standby")
    with Pg(port=26433) as standby:
        assert standby.scalar("SHOW server_version_num") == "180006"
        assert standby.scalar("SELECT pg_is_in_recovery()") == "t"
        pid = int(standby.scalar("SELECT pid FROM pg_stat_wal_receiver") or "0")
    assert pid > 1
    docker(
        "exec", container, "bash", "-c", 'kill -"$1" "$2"', "signal", signal, str(pid)
    )
    return pid


def sync_ready() -> None:
    owned("primary")
    owned("standby")

    def pair_ready() -> bool:
        try:
            with Pg(port=26433) as standby, Pg() as primary:
                assert standby.scalar("SHOW server_version_num") == "180006"
                assert standby.scalar("SELECT pg_is_in_recovery()") == "t"
                assert standby.scalar(
                    "SELECT system_identifier::text FROM pg_control_system()"
                ) == primary.scalar(
                    "SELECT system_identifier::text FROM pg_control_system()"
                )
            return True
        except (OSError, EOFError, RuntimeError):
            return False

    until(pair_ready, 30)
    with Pg() as observer:
        assert observer.scalar("SHOW server_version_num") == "180006"
        until(
            lambda: observer.scalar(
                "SELECT count(*) FROM pg_stat_replication WHERE application_name='journal_standby' AND state='streaming' AND sync_state='sync' AND flush_lsn>=pg_current_wal_flush_lsn()"
            )
            == "1",
            30,
        )


def waiting(pid: int, event: str = "SyncRep") -> dict[str, Any]:
    with Pg() as observer:
        return until(
            lambda: observer.query(
                f"SELECT pid,wait_event,backend_xid::text,backend_xmin::text,xact_start::text FROM pg_stat_activity WHERE pid={pid} AND wait_event='{event}'"
            )["rows"]
        )


def save(name: str, value: object) -> None:
    path = ROOT / "evidence" / f"{name}.json"
    if isinstance(value, dict):
        value = {"run_id": time.time_ns(), "version": "180006", **value}
    if path.exists():
        old = json.loads(path.read_text())
        history = ROOT / "evidence" / "history"
        history.mkdir(exist_ok=True)
        (history / f"{name}-{old.get('run_id', time.time_ns())}.json").write_text(
            path.read_text()
        )
    path.write_text(json.dumps(value, indent=2) + "\n")


def resume_receiver_after(function: Callable[..., Any]) -> Callable[..., Any]:
    """Cover precondition/setup exceptions as well as the main experiment body."""

    @wraps(function)
    def guarded(*arguments: Any, **keywords: Any) -> Any:
        try:
            return function(*arguments, **keywords)
        finally:
            receiver_signal("CONT")

    return guarded
