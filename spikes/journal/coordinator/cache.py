"""Separate control-plane fixture and real 60s backend revocation boundary."""

from __future__ import annotations

from dataclasses import dataclass
import subprocess
import time
from typing import Any
from runtime import docker, owned, save, sync_ready, until


def command(sql: str, application: str = "cache_spike") -> list[str]:
    return [
        "docker",
        "exec",
        "-e",
        f"PGAPPNAME={application}",
        owned("control"),
        "psql",
        "-X",
        "-At",
        "-v",
        "ON_ERROR_STOP=1",
        "-U",
        "postgres",
        "-d",
        "control",
        "-c",
        sql,
    ]


def cp(sql: str, timeout: float = 5) -> str:
    return subprocess.check_output(
        command(sql), text=True, timeout=timeout, stderr=subprocess.PIPE
    ).strip()


@dataclass(frozen=True)
class Entry:
    sent_at: float
    known: bool
    revoked: bool


def read_key(key: int, delay: float = 0, invalid: bool = False) -> Entry:
    sent_at = time.monotonic()
    query = (
        "SELECT nonexistent"
        if invalid
        else f"SELECT revoked FROM cache_keys WHERE id={key}"
    )
    if delay:
        query = f"SELECT revoked,pg_sleep({delay}) FROM cache_keys WHERE id={key}"
    raw = cp(query, timeout=0.5)
    return Entry(sent_at, bool(raw), raw.split("|")[0] == "t")


def status(
    key: int,
    entry: Entry | None,
    received_at: float,
    delay: float = 0,
    invalid: bool = False,
) -> tuple[int, Entry | None]:
    if entry is None or received_at - entry.sent_at >= 60:
        try:
            entry = read_key(key, delay, invalid)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            return 503, entry
    return (401 if not entry.known or entry.revoked else 200), entry


def run() -> dict[str, Any]:
    cp(
        "CREATE TABLE cache_keys(id int PRIMARY KEY,revoked boolean NOT NULL); INSERT INTO cache_keys VALUES(1,false),(2,false)"
    )
    sent_at = time.monotonic()
    delayed = subprocess.Popen(
        command(
            "SELECT revoked,pg_sleep(2) FROM cache_keys WHERE id=1", "cache_delayed"
        ),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    until(
        lambda: cp(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name='cache_delayed' AND wait_event='PgSleep'"
        )
        == "1"
    )
    before_commit = time.monotonic()
    cp("UPDATE cache_keys SET revoked=true WHERE id=1")
    committed_at = time.monotonic()
    output, error = delayed.communicate(timeout=5)
    response_at = time.monotonic()
    assert delayed.returncode == 0 and output.strip() == "f|", error
    pre_revoke = Entry(sent_at, True, False)
    backend_outage = read_key(2)
    unknown, _ = status(999, None, time.monotonic())
    query_error, _ = status(1, None, time.monotonic(), invalid=True)
    query_timeout, _ = status(1, None, time.monotonic(), delay=1)
    assert (unknown, query_error, query_timeout) == (401, 503, 503)
    # This is one wall-time boundary, not a virtual clock substitute.
    until(lambda: time.monotonic() >= sent_at + 59.2, 60)
    preflight_at = time.monotonic()
    preflight_status, _ = status(1, pre_revoke, preflight_at)
    assert preflight_status == 200
    print("cache real TTL boundary approaching; delayed body in progress", flush=True)
    until(lambda: time.monotonic() >= sent_at + 60.1, 2)
    received_at = time.monotonic()
    after_body, refreshed = status(1, pre_revoke, received_at)
    assert after_body == 401 and refreshed is not None
    until(lambda: time.monotonic() >= backend_outage.sent_at + 60.1, 5)
    sync_ready()
    container = owned("control")
    docker("stop", container)
    try:
        outage_at = time.monotonic()
        expired_status, _ = status(2, backend_outage, outage_at)
        cold_status, _ = status(999, None, outage_at)
        sync_ready()
        assert expired_status == cold_status == 503
    finally:
        docker("start", container)
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "prototype": "stdlib backend cache policy; no product cache implementation",
        "delayed_query_sent_at": sent_at,
        "revocation_commit_bracket": [before_commit, committed_at],
        "delayed_pre_revocation_response": output.strip(),
        "response_at": response_at,
        "configured_delay_seconds": 2,
        "expiry": sent_at + 60,
        "preflight_at": preflight_at,
        "preflight_status": preflight_status,
        "received_at": received_at,
        "after_body_status": after_body,
        "elapsed_received_since_commit": received_at - committed_at,
        "negative_cases": {
            "unknown": unknown,
            "query_error": query_error,
            "query_timeout": query_timeout,
            "expired_backend_during_outage": expired_status,
            "cold_outage": cold_status,
        },
        "actual_cp_container_stopped": container,
        "journal_healthy_during_outage": True,
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("cache", result)
    print("cache", result["outcome"], flush=True)
