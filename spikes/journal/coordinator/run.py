"""Reproducible isolated spike coordinator. Writes remain under spikes/journal/."""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from runtime import ROOT, compose, docker, owned, save, sync_ready
from wire import Pg


MODULES = (
    "first_sync",
    "sync_cases",
    "driver",
    "privilege_audit",
    "partitions",
    "ddl_arrivals",
    "statistics",
    "guard_cases",
    "barriers",
    "cache",
)


def invoke(module: str, *arguments: str) -> None:
    subprocess.run(
        [sys.executable, "-B", str(ROOT / "coordinator" / f"{module}.py"), *arguments],
        check=True,
    )


def wait_primary() -> None:
    deadline = time.monotonic() + 30
    while True:
        try:
            with Pg() as primary:
                assert primary.scalar("SHOW server_version_num") == "180006"
                return
        except (OSError, EOFError, RuntimeError):
            if time.monotonic() > deadline:
                raise
            time.sleep(0.1)


def start() -> None:
    # Never load the repository .env. Docker fixture trust auth is disposable/local only.
    existing = compose("ps", "-aq")
    if existing:
        raise RuntimeError(
            "fixture already exists; inspect it, then explicit scoped cleanup first"
        )
    compose("up", "-d", "primary", "control")
    wait_primary()
    compose("up", "-d", "standby")
    with Pg() as primary:
        primary.query("ALTER SYSTEM SET synchronous_standby_names='journal_standby'")
        primary.query("SELECT pg_reload_conf()")
    sync_ready()
    for service in ("primary", "standby", "control"):
        owned(service)
    with Pg() as primary, Pg(port=26433) as standby:
        identifier = primary.scalar(
            "SELECT system_identifier::text FROM pg_control_system()"
        )
        assert identifier == standby.scalar(
            "SELECT system_identifier::text FROM pg_control_system()"
        )
    save(
        "fixture",
        {
            "run_id": time.time_ns(),
            "version": "180006",
            "system_identifier": identifier,
            "base_commit": subprocess.check_output(
                ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
            ).strip(),
            "project": "metrilark-spike-journal-200",
        },
    )


def cleanup() -> None:
    containers = compose("ps", "-aq").splitlines()
    for container in containers:
        item = json.loads(docker("inspect", container))[0]
        assert item["Config"]["Labels"]["metrilark.spike.owner"] == "journal-200"
        # Resume all stopped processes in owned container before stopping it.
        if item["State"]["Running"]:
            docker(
                "exec",
                container,
                "bash",
                "-c",
                'for f in /proc/[0-9]*/status; do p=${f#/proc/}; p=${p%/status}; if [ "$p" -gt 1 ] && test -r "$f" && grep -q "State:.*T" "$f"; then kill -CONT "$p"; fi; done',
            )
    compose("down", "--volumes")
    remaining = compose("ps", "-aq")
    assert not remaining
    save(
        "cleanup",
        {
            "run_id": time.time_ns(),
            "version": "180006",
            "owned_container_ids": containers,
            "scoped_volumes_removed": True,
            "remaining_owned_containers": 0,
            "outcome": "PASS",
        },
    )


def full() -> int:
    start()
    try:
        for module in MODULES:
            print(f"phase=functional module={module}", flush=True)
            invoke(module)
        invoke("seed")
        with Pg() as admin:
            sql = (ROOT / "sql/lock_keys.sql").read_text()
            result = admin.query(sql)
            assert not result["errors"], result
        # Capacity check needs full retained topology and therefore follows seed.
        invoke("lock_capacity")
        invoke("strict_setup")
        invoke("strict_benchmark", "hourly")
        invoke("repartition")
        with Pg() as admin:
            reset_result = admin.query(
                "TRUNCATE "
                + ",".join(f"journal.bench_event_p{hour}" for hour in range(73))
            )
            assert not reset_result["errors"], reset_result
        invoke("strict_benchmark", "4h")
        invoke("diagnose_benchmark")
        invoke("sanitize")
        invoke("promote")
        invoke("replay_policy")
    finally:
        cleanup()
    return subprocess.run(
        [sys.executable, "-B", str(ROOT / "coordinator/validate.py")], check=False
    ).returncode


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=("start", "functional", "full", "cleanup"))
    phase = parser.parse_args(argv).phase
    if phase == "start":
        start()
    elif phase == "cleanup":
        cleanup()
    elif phase == "functional":
        for name in MODULES:
            if name != "lock_capacity":
                invoke(name)
    else:
        return full()
    return 0


if __name__ == "__main__":
    sys.exit(main())
