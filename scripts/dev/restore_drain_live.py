#!/usr/bin/env python3
"""Exercise the host drain SQL on a disposable primary and physical standby.

python3 -I scripts/dev/restore_drain_live.py
Uses psql on local sockets inside one network-isolated, ephemeral container.
No SSH, existing databases, credentials, ports or host mounts are used.
"""
from __future__ import annotations

import os
from pathlib import Path
import re
import secrets
import select
import subprocess
import time

ROOT = Path(__file__).resolve().parents[2]
DATABASE = "metrilark_journal"
SOCKET = "/var/run/postgresql"
REPLICA = "/var/lib/postgresql/standby"
ROLES = ("ingest_writer", "worker_reader", "ledger_journal",
         "budget_sampler", "journal_guard", "journal_maint")


def statement() -> str:
    text = (ROOT / "crates/ingestion/src/journal_guard/sql.rs").read_text()
    query, = re.findall(r'pub async fn writer_sessions\([^{]+\{\s*let row = sqlx::query\("([^"]+)"\)', text)
    if not query.startswith("SELECT pg_catalog.pg_is_in_recovery(), ") or ";" in query:
        raise RuntimeError("unrecognized guard observation")
    return query


def physical_statement() -> str:
    text = (ROOT / "crates/ingestion/src/journal_guard/sql.rs").read_text()
    physical, = re.findall(r'pub async fn recovery_observation\([^{]+\{\s*let row = sqlx::query\("([^"]+)"\)', text)
    if not physical.startswith("SELECT cs.system_identifier, ") or ";" in physical:
        raise RuntimeError("unrecognized physical observation")
    return physical


def check(exec_pg: list[str], port: int, standby: bool) -> tuple[str, str, str, int]:
    query = statement()
    physical = physical_statement()

    def psql(role: str) -> list[str]:
        return [*exec_pg, "psql", "-XAtqw", "-v", "ON_ERROR_STOP=1",
                "-h", SOCKET, "-d", DATABASE, "-p", str(port), "-U", role]

    def observe(count: int) -> tuple[str, str, str, int]:
        expected = f"{'t' if standby else 'f'}|{count}"
        value = subprocess.check_output(
            [*psql("journal_guard"), "-c", query], text=True, timeout=15,
        ).strip()
        if value != expected:
            raise RuntimeError(f"expected {expected}, got {value!r} on {port}")
        system, timeline, oid, started, role, wal, writers = subprocess.check_output(
            [*psql("journal_guard"), "-c", physical], text=True, timeout=15,
        ).strip().split("|")
        if (f"{role}|{writers}" != expected or not started or not int(system)
                or int(timeline) < 1 or int(oid) < 1):
            raise RuntimeError("invalid physical observation")
        hi, lo = wal.split("/")
        return system, timeline, oid, (int(hi, 16) << 32) + int(lo, 16)

    first = observe(0)
    for sql in (query, physical):
        if subprocess.check_output([*psql("postgres"), "-c", sql], text=True, timeout=15).strip():
            raise RuntimeError("wrong observer was accepted")
    for role in ROLES:
        # Keep a real idle session, including another journal_guard.
        with subprocess.Popen(psql(role), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True) as peer:
            try:
                peer.stdin.write("SELECT session_user;\n")
                peer.stdin.flush()
                if not select.select([peer.stdout], [], [], 10)[0] or peer.stdout.readline().strip() != role:
                    raise RuntimeError(f"{role} did not connect")
                observe(1)
            finally:
                peer.stdin.close()
                if peer.wait(timeout=10) != 0:
                    raise RuntimeError(f"{role} disconnected unexpectedly")
        observe(0)
    print(f"standby={standby}: all six idle logins detected, disconnects and observer checked")
    last = observe(0)
    if first[:3] != last[:3] or last[3] < first[3] or first[3] == 0:
        raise RuntimeError("physical identity changed or WAL moved backwards")
    return first


def stalled_replay(exec_pg: list[str]) -> None:
    """Only on the disposable local physical pair created by run()."""
    def sql(port: int, role: str, statement: str) -> str:
        return subprocess.check_output(
            [*exec_pg, "psql", "-XAtqw", "-v", "ON_ERROR_STOP=1",
             "-h", SOCKET, "-d", DATABASE, "-p", str(port), "-U", role, "-c", statement],
            text=True, timeout=10,
        ).strip()

    def wait_for(condition: str) -> None:
        end = time.monotonic() + 10
        while sql(5444, "postgres", "SELECT " + condition) != "t":
            if time.monotonic() >= end:
                raise RuntimeError("standby did not reach expected state")
            time.sleep(0.1)

    physical = physical_statement()

    def applied() -> int:
        wal = sql(5444, "journal_guard", physical).split("|")[5]
        hi, lo = wal.split("/")
        return (int(hi, 16) << 32) + int(lo, 16)

    sql(5444, "postgres", "SELECT pg_wal_replay_pause()")
    try:
        wait_for("pg_get_wal_replay_pause_state()='paused'")
        sql(5432, "postgres", "CHECKPOINT")
        target = sql(5432, "postgres", "SELECT pg_current_wal_flush_lsn()")
        if not re.fullmatch(r"[0-9A-F]+/[0-9A-F]+", target):
            raise RuntimeError("invalid test LSN")
        wait_for(f"pg_last_wal_receive_lsn() >= '{target}'::pg_lsn")
        hi, lo = target.split("/")
        cut = (int(hi, 16) << 32) + int(lo, 16)
        if applied() >= cut:
            raise RuntimeError("received but unapplied WAL was accepted")
    finally:
        sql(5444, "postgres", "SELECT pg_wal_replay_resume()")
    wait_for(f"pg_last_wal_replay_lsn() >= '{target}'::pg_lsn")
    if applied() < cut:
        raise RuntimeError("applied WAL was not confirmed")
    print("Paused replay stayed below the received cut and caught up after resume")


def run(exec_pg: list[str]) -> None:
    for _ in range(60):
        # The entrypoint uses only sockets until database creation finishes.
        ready = subprocess.run(
            [*exec_pg, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", "-d", DATABASE],
            stdout=subprocess.DEVNULL, timeout=5,
        )
        if ready.returncode == 0:
            break
        time.sleep(0.5)
    else:
        raise RuntimeError("temporary primary did not start")
    paths = sorted((ROOT / "migrations/journal").glob("*.up.sql"))
    sql = "\n".join(f"BEGIN;\n{p.read_text()}\nCOMMIT;" for p in paths)
    subprocess.run([*exec_pg, "psql", "-Xqw", "-v", "ON_ERROR_STOP=1", "-U", "postgres",
                    "-d", DATABASE, "-h", SOCKET], text=True, input=sql,
                   check=True, stdout=subprocess.DEVNULL, timeout=90)
    subprocess.run([*exec_pg, "pg_basebackup", "-D", REPLICA, "-c", "fast",
                    "-U", "postgres", "-h", SOCKET, "-R"], check=True, timeout=60)
    ctl = [*exec_pg, "pg_ctl", "-D", REPLICA, "-w", "-t", "30"]
    subprocess.run([*ctl, "-l", "/var/lib/postgresql/standby.log", "-o",
                    "-p 5444 -c listen_addresses=''", "start"], check=True, timeout=40)
    try:
        primary = check(exec_pg, 5432, False)
        replica = check(exec_pg, 5444, True)
        if primary[:3] != replica[:3] or replica[3] < primary[3]:
            raise RuntimeError("standby did not confirm the original primary cut")
        print("System, timeline, database and replay through primary flush confirmed")
        stalled_replay(exec_pg)
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True, timeout=40)


def main() -> None:
    host = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
        text=True,
    ).strip()
    if not host.startswith("unix:///"):
        raise RuntimeError("expected local Docker socket")
    docker = ["docker", "--host", host]
    node = subprocess.check_output(
        [*docker, "run", "--pull=never", "--rm", "-d", "--network", "none",
         "--tmpfs", "/var/lib/postgresql:rw,nosuid,nodev,size=640m",
         "-e", "POSTGRES_PASSWORD", "-e", f"POSTGRES_DB={DATABASE}", "postgres:18.6-bookworm"],
        env=dict(os.environ, POSTGRES_PASSWORD=secrets.token_hex(24)), text=True,
    ).strip()
    try:
        run([*docker, "exec", "-i", "--user", "postgres", node])
    finally:
        subprocess.run([*docker, "stop", "--time", "2", node],
                       stdout=subprocess.DEVNULL, check=True)


if __name__ == "__main__":
    main()
