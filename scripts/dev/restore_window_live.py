#!/usr/bin/env python3
"""Read the same original status across multiple sampler sessions and journal mutations."""
from contextlib import contextmanager
from pathlib import Path
import runpy
import secrets
import subprocess
import uuid
from datetime import datetime, timedelta, timezone

TEST = "restore::services::live_window::tests::physical::original_status_on_a_new_connection"


@contextmanager
def standby(docker: list[str], node: str, database: str):
    """Keep the original cursor visible on a real hot standby."""
    drain = runpy.run_path(str(Path(__file__).with_name("restore_drain_live.py")))
    replica, socket = drain["REPLICA"], drain["SOCKET"]
    pg = [*docker, "exec", "-i", "--user", "postgres", node]
    subprocess.run([*pg, "pg_basebackup", "-D", replica, "-c", "fast",
                    "-U", "postgres", "-h", socket, "-R"], check=True, timeout=60)
    ctl = [*pg, "pg_ctl", "-D", replica, "-w", "-t", "30"]
    subprocess.run([*ctl, "-l", "/var/lib/postgresql/standby.log", "-o",
                    "-p 5444", "start"], check=True, timeout=40)
    try:
        addr = subprocess.check_output([*docker, "port", node, "5444/tcp"], text=True)
        host, port = addr.strip().split(":")
        if host != "127.0.0.1" or not port.isdecimal():
            raise RuntimeError("expected a local standby port")
        observation = subprocess.check_output(
            [*pg, "psql", "-XAtqw", "-h", socket, "-d", database, "-p", "5444",
             "-U", "budget_sampler", "-c",
             "SELECT pg_is_in_recovery(),txid::text,seq FROM journal.sampler_cursor"],
            text=True, timeout=10,
        ).strip()
        if observation != "t|202|202":
            raise RuntimeError("standby does not carry the original sampler state")
        yield port
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True, timeout=40)


def main() -> None:
    kit = runpy.run_path(str(Path(__file__).with_name("restore_step9_live.py")))
    host = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
        text=True,
    ).strip()
    if not host.startswith("unix:///"):
        raise RuntimeError("local Docker socket required")
    docker = ["docker", "--host", host]
    binary = kit["build"](library=True)
    tests = subprocess.check_output([binary, "--list", "--ignored", "--exact", TEST], text=True)
    if f"{TEST}: test" not in tests.splitlines():
        raise RuntimeError("sampler status test missing")
    database = "step9_" + uuid.uuid4().hex
    password = secrets.token_hex(24)
    with kit["cluster"](docker, database, standby=True) as (node, port, _):
        kit["populate"](docker, node, database, password)
        hour = (datetime.now(timezone.utc) - timedelta(hours=24)).replace(
            minute=0, second=0, microsecond=0,
        ).isoformat()
        # Cross the 512-key page boundary. Neither outside hour belongs to the proof.
        kit["execute"](docker, node, database, f"""
            INSERT INTO journal.quota_usage
            SELECT '00000000-0000-0000-0000-000000000007',lpad(to_hex(n),32,'0')::uuid,
                   1,1,1,'{hour}'::timestamptz,n FROM generate_series(1,513) n;
            INSERT INTO journal.quota_usage
            SELECT organization_id,project_id,1,1,kind,hour_utc + delta,n
            FROM journal.quota_usage CROSS JOIN (VALUES
                (2,interval '0',500), (3,interval '0',17),
                (1,interval '-1 hour',600), (1,interval '1 hour',700)
            ) extra(kind,delta,n) WHERE count=1;
        """)
        last = "project_id='00000000-0000-0000-0000-000000000201'"
        cases = [
            ("initial", ""),
            ("trailing", ""),
            ("advanced", "UPDATE journal.sampler_cursor SET txid='203'::xid8, seq=203"),
            ("regressed", "UPDATE journal.sampler_cursor SET txid='201'::xid8, seq=201"),
            ("different-operation", """
                UPDATE journal.sampler_cursor SET txid='202'::xid8, seq=202;
                UPDATE journal.journal_meta SET operation_id=gen_random_uuid()
            """),
            ("foreign-activation", """
                UPDATE journal.journal_meta SET operation_id=NULL,activation_id=gen_random_uuid()
            """),
            ("restored", """
                UPDATE journal.journal_meta SET activation_id='00000000-0000-0000-0000-000000000052'
            """),
            ("changed-last", "UPDATE journal.quota_usage SET count=514 WHERE " + last),
            ("missing-last", "DELETE FROM journal.quota_usage WHERE " + last),
            ("at-limit", f"""
                INSERT INTO journal.quota_usage
                SELECT '00000000-0000-0000-0000-000000000007',lpad(to_hex(n),32,'0')::uuid,
                       1,1,1,'{hour}'::timestamptz,n FROM generate_series(513,19998) n
            """),
            ("too-many", f"""
                INSERT INTO journal.quota_usage
                VALUES ('00000000-0000-0000-0000-000000000007',lpad(to_hex(19999),32,'0')::uuid,
                        1,1,1,'{hour}'::timestamptz,19999)
            """),
            ("empty", f"DELETE FROM journal.quota_usage WHERE hour_utc='{hour}'::timestamptz"),
            ("missing", "DELETE FROM journal.sampler_cursor"),
        ]

        def exercise(case: str, local_port: str) -> None:
            print(f"Sampler status ({case})", flush=True)
            subprocess.run(
                [binary, "--exact", TEST, "--ignored", "--nocapture", "--test-threads=1"],
                cwd=kit["ROOT"], timeout=20, check=True,
                env={
                    "WINDOW_PORT": local_port, "WINDOW_DATABASE": database,
                    "WINDOW_PASSWORD": password, "WINDOW_CASE": case, "WINDOW_HOUR": hour,
                },
            )

        with standby(docker, node, database) as replica:
            exercise("replica", replica)
        for case, sql in cases:
            if sql:
                kit["execute"](docker, node, database, sql)
            exercise(case, port)


if __name__ == "__main__":
    main()
