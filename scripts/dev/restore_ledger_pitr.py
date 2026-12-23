"""Disposable PostgreSQL control-plane recovery for restore_step9_live.py."""
from __future__ import annotations

import re
import socketserver
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager

ROOT = "/var/lib/postgresql"
COPY = ROOT + "/point-copy"
ARCHIVE = ROOT + "/point-archive"
SOCKET = "/var/run/postgresql"


def options() -> list[str]:
    return ["-c", "archive_mode=on", "-c",
            f'archive_command=mkdir -p {ARCHIVE} && cp "%p" "{ARCHIVE}/%f"']


@contextmanager
def recover(docker: list[str], node: str):
    """Use only the control container that the caller has just created."""
    pg = [*docker, "exec", "-i", "--user", "postgres", node]
    port = subprocess.check_output([*docker, "port", node, "5444/tcp"], text=True).strip()
    if not re.fullmatch(r"127\.0\.0\.1:[0-9]{1,5}", port):
        raise RuntimeError("expected local recovery port")

    def sql(at: int, statement: str) -> str:
        return subprocess.check_output([*pg, "psql", "-XAtqw", "-v", "ON_ERROR_STOP=1",
                                        "-U", "postgres", "-d", "metrilark", "-h", SOCKET,
                                        "-p", str(at), "-c", statement], text=True, timeout=10).strip()

    if sql(5432, "SHOW archive_mode") != "on":
        raise RuntimeError("WAL archiving disabled")
    original = sql(5432, "SELECT system_identifier FROM pg_control_system()")
    subprocess.run([*pg, "pg_basebackup", "-D", COPY, "-c", "fast", "-X", "stream",
                    "-U", "postgres", "-h", SOCKET], check=True, timeout=60)
    subprocess.run([*pg, "pg_verifybackup", COPY], check=True, timeout=60)
    ctl = [*pg, "pg_ctl", "-D", COPY, "-w", "-t", "30"]
    started = False
    confirmed = False

    def promote() -> None:
        nonlocal started, confirmed
        segment = sql(5432, "SELECT pg_walfile_name(pg_switch_wal())")
        if not re.fullmatch("[0-9A-F]{24}", segment):
            raise RuntimeError("unexpected WAL name")
        until = time.monotonic() + 20
        while sql(5432, f"SELECT last_archived_wal >= '{segment}' FROM pg_stat_archiver") != "t":
            if time.monotonic() > until:
                raise RuntimeError("WAL archive did not reach the recovery target")
            time.sleep(0.1)
        # A named restore point follows the baseline rows and precedes
        # the additional ledger day. Do not start streaming replication.
        config = f"""
restore_command = 'cp "{ARCHIVE}/%f" "%p"'
recovery_target_name = 'ledger-before-next-day'
recovery_target_action = 'promote'
"""
        subprocess.run([*pg, "sh", "-eu", "-c",
                        f"cat >>{COPY}/postgresql.auto.conf; touch {COPY}/recovery.signal"],
                       input=config, text=True, check=True, timeout=5)
        try:
            subprocess.run([*ctl, "-l", ROOT + "/point.log", "-o",
                            "-p 5444 -c archive_mode=off -c hot_standby=off", "start"],
                           check=True, timeout=40)
        except subprocess.CalledProcessError:
            subprocess.run([*pg, "tail", "-20", ROOT + "/point.log"], timeout=5)
            raise
        started = True
        if sql(5444, "SELECT system_identifier FROM pg_control_system()") != original:
            raise RuntimeError("foreign PostgreSQL system")
        if sql(5444, "SELECT NOT pg_is_in_recovery() AND timeline_id > 1 "
                     "AND pg_last_wal_replay_lsn() IS NOT NULL FROM pg_control_checkpoint()") != "t":
            raise RuntimeError("point-in-time recovery incomplete")
        confirmed = True
        print("Control database recovered to the named point on a new timeline", flush=True)

    class Resume(socketserver.BaseRequestHandler):
        def handle(self):
            self.request.settimeout(10)
            if self.request.recv(1) == b"R" and not started:
                promote()
                self.request.sendall(port.split(":")[1].encode())

    try:
        with tempfile.TemporaryDirectory(prefix="step9-", dir="/tmp") as directory:
            path = directory + "/point"
            with socketserver.UnixStreamServer(path, Resume) as server:
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    yield {"METRILARK_TEST_PITR_SOCKET": path}
                    if not confirmed:
                        raise RuntimeError("recovery was not exercised")
                finally:
                    server.shutdown()
                    thread.join()
    finally:
        if started:
            subprocess.run([*ctl, "stop", "-m", "fast"], check=True, timeout=40)
