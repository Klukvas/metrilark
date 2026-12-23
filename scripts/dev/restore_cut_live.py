"""Physical replay fixture for restore_step9_live.py --physical.

Both postmasters are disposable, share one tmpfs and use a local socket
for replication. The peer can only ask for fixed observations. It gets no
database secrets, container access, commands or configurable SQL.
"""
from __future__ import annotations

import json
import re
import runpy
import socketserver
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

drain = runpy.run_path(str(Path(__file__).with_name("restore_drain_live.py")))
DATABASE = drain["DATABASE"]
SOCKET = drain["SOCKET"]
REPLICA = drain["REPLICA"]


def lsn(value: str) -> int:
    if not re.fullmatch(r"[0-9A-F]{1,8}/[0-9A-F]{1,8}", value):
        raise RuntimeError("bad fixture LSN")
    hi, lo = value.split("/")
    return (int(hi, 16) << 32) + int(lo, 16)


class Pair:
    def __init__(self, docker: list[str], node: str):
        self.pg = [*docker, "exec", "-i", "--user", "postgres", node]
        self.query = drain["physical_statement"]()
        self.resumed = False
        self.lag_seen = False
        self.after = set()

    def sql(self, port: int, role: str, query: str) -> str:
        return subprocess.check_output(
            [*self.pg, "psql", "-XAtqw", "-v", "ON_ERROR_STOP=1",
             "-h", SOCKET, "-d", DATABASE, "-p", str(port), "-U", role, "-c", query],
            text=True, timeout=10,
        ).strip()

    def wait(self, condition: str) -> None:
        end = time.monotonic() + 10
        while self.sql(5444, "postgres", "SELECT " + condition) != "t":
            if time.monotonic() >= end:
                raise RuntimeError("standby did not reach expected state")
            time.sleep(0.1)

    def cut(self) -> str:
        value = self.sql(5432, "postgres", "SELECT pg_current_wal_flush_lsn()")
        lsn(value)
        return value

    def pause(self) -> None:
        self.sql(5444, "postgres", "SELECT pg_wal_replay_pause()")
        self.wait("pg_get_wal_replay_pause_state()='paused'")
        self.sql(5432, "postgres", "CHECKPOINT")
        cut = self.cut()
        self.target = lsn(cut)
        self.wait(f"pg_last_wal_receive_lsn() >= '{cut}'::pg_lsn")

    def resume(self) -> None:
        if self.resumed or not self.lag_seen:
            raise RuntimeError("unexpected test transition")
        cut = self.cut()
        self.sql(5444, "postgres", "SELECT pg_wal_replay_resume()")
        self.wait(f"pg_last_wal_replay_lsn() >= '{cut}'::pg_lsn")
        self.resumed = True

    def observe(self, slot: bytes) -> bytes:
        port = {b"A": 5432, b"B": 5444}[slot]
        system, timeline, oid, started, role, wal, writers = self.sql(
            port, "journal_guard", self.query,
        ).split("|")
        if role != ("t" if slot == b"B" else "f"):
            raise RuntimeError("unexpected journal role")
        if not self.resumed and slot == b"B":
            if lsn(wal) >= self.target:
                raise RuntimeError("fixture lost replay pause")
            self.lag_seen = True
        if self.resumed and lsn(wal) >= self.target:
            self.after.add(slot)
        return json.dumps({
            "system": int(system) % (1 << 64), "timeline": int(timeline), "database": int(oid),
            "started": datetime.fromisoformat(started).isoformat(), "standby": role == "t",
            "durable": lsn(wal), "writers": int(writers),
        }).encode()


@contextmanager
def physical(docker: list[str], node: str):
    pair = Pair(docker, node)
    subprocess.run([*pair.pg, "pg_basebackup", "-D", REPLICA, "-c", "fast",
                    "-U", "postgres", "-h", SOCKET, "-R"], check=True, timeout=60)
    ctl = [*pair.pg, "pg_ctl", "-D", REPLICA, "-w", "-t", "30"]
    subprocess.run([*ctl, "-l", "/var/lib/postgresql/standby.log", "-o",
                    "-p 5444 -c listen_addresses=''", "start"], check=True, timeout=40)
    try:
        pair.pause()

        class Observe(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(10)
                self.request.sendall(pair.observe(self.request.recv(1)))

        class Resume(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(10)
                if self.request.recv(1) == b"R":
                    pair.resume()
                    self.request.sendall(b"ok")

        with tempfile.TemporaryDirectory(prefix="step9-", dir="/tmp") as directory:
            read = directory + "/observe"
            control = directory + "/resume"
            with (socketserver.UnixStreamServer(read, Observe) as observer,
                  socketserver.UnixStreamServer(control, Resume) as switch):
                workers = [threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
                           for server in (observer, switch)]
                for worker in workers:
                    worker.start()
                try:
                    yield {"METRILARK_TEST_STEP9_OBSERVER": read, "METRILARK_TEST_STEP9_RESUME": control}
                finally:
                    observer.shutdown()
                    switch.shutdown()
                    for worker in workers:
                        worker.join()
            if not pair.lag_seen or not pair.resumed or pair.after != {b"A", b"B"}:
                raise RuntimeError("missing observations of physical replay")
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True, timeout=40)
