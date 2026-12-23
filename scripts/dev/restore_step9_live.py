#!/usr/bin/env python3
"""Exercise the step 9 operator against two disposable PostgreSQL 18 clusters.

Run from the checkout with python3 -I scripts/dev/restore_step9_live.py.
Uses only a local Docker socket and cached images and Rust dependencies.
The default peer supplies fixture replies. Add --physical to check the real
primary and a paused physical standby through the same local peer.
Add --retained for a complete retained interval, a real accounting cycle
with a lost operator reply and an interrupted mirror write on a disposable journal.
Use --selected with a fresh control database or --pitr to replay a verified
base backup to a named point before recovering the missing ledger day.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import json
import runpy
import os
import secrets
import shutil
import subprocess
import tempfile
import time
import uuid
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TEST = "held::remote::process::step_nine_across_process_exits"
IMAGE = "postgres:18.6-bookworm"


def build(*, library: bool = False) -> str:
    target = "metrilark_ops" if library else "restore_step9_live"
    selection = ["-p", "metrilark-metering", "--lib"] if library else ["--test", target]
    args = [
        "cargo", "test", "--offline", "--locked", "--all-features",
        "-p", "metrilark-ops", "-p", "metrilark-ingestion",
        *selection, "--no-run", "--message-format=json-render-diagnostics",
    ]
    env = dict(os.environ, SQLX_OFFLINE="true", CARGO_NET_OFFLINE="true")
    output = subprocess.check_output(args, cwd=ROOT, text=True, env=env)
    paths = []
    for line in output.splitlines():
        obj = json.loads(line)
        if (obj.get("reason") == "compiler-artifact" and obj.get("executable")
                and obj["target"]["name"] == target):
            paths.append(obj["executable"])
    binary, = paths
    return binary


def detached(docker: list[str], args: list[str], env: dict[str, str], timeout: int | None = None) -> str:
    """Start `docker run -d` and return the container id.

    Docker writes the id to a cidfile as soon as the container exists, so an
    interruption before `run` returns still finds and removes it. Under the
    CI step `restore-live` (scripts/ci/restore_live.py) every container also
    carries that step's label, so the step can remove whatever a mode left.
    """
    label = os.environ.get("METRILARK_RESTORE_LIVE_LABEL")
    labels = ["--label", f"metrilark.restore-live={label}"] if label else []
    with tempfile.TemporaryDirectory(prefix="docker-cid-") as scratch:
        cidfile = Path(scratch) / "id"
        try:
            return subprocess.check_output(
                [*docker, "run", "--cidfile", str(cidfile), *labels, *args],
                text=True, env=env, timeout=timeout,
            ).strip()
        except BaseException:
            if cidfile.exists() and (node := cidfile.read_text().strip()):
                subprocess.run([*docker, "rm", "-f", node], stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=30)
            raise


def check_result(output: str, case: str) -> None:
    """The outer test must have run exactly once and passed.

    An `--exact` filter that matches nothing exits 0 with `0 passed`.
    """
    results = [line for line in output.splitlines() if line.startswith("test result: ")]
    if not results or not results[-1].startswith("test result: ok. 1 passed; 0 failed"):
        raise RuntimeError(f"step 9 case {case} did not run exactly one passing test")


@contextmanager
def cluster(docker: list[str], database: str, *, standby: bool = False, pitr: bool = False):
    recovery = runpy.run_path(str(Path(__file__).with_name("restore_ledger_pitr.py"))) if pitr else None
    limit = "1400m" if pitr else "640m"
    password = secrets.token_hex(24)
    node = detached(
        docker,
        ["--pull=never", "--rm", "-d", "--tmpfs",
         f"/var/lib/postgresql:rw,nosuid,nodev,size={limit}",
         "-e", "POSTGRES_PASSWORD", "-e", f"POSTGRES_DB={database}",
         "-p", "127.0.0.1::5432", *(["-p", "127.0.0.1::5444"] if standby or pitr else []), IMAGE,
         *(recovery["options"]() if recovery else [])],
        dict(os.environ, POSTGRES_PASSWORD=password),
    )
    try:
        addr = subprocess.check_output([*docker, "port", node, "5432/tcp"], text=True).strip()
        host, port = addr.split(":")
        if host != "127.0.0.1" or not port.isdecimal():
            raise RuntimeError("expected a local port")
        for _ in range(60):
            result = subprocess.run(
                [*docker, "exec", node, "pg_isready", "-h", host, "-U", "postgres", "-d", database],
                stdout=subprocess.DEVNULL,
            )
            if result.returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("temporary PostgreSQL failed to start")
        yield node, port, password
    finally:
        subprocess.run([*docker, "stop", "--time", "2", node],
                       stdout=subprocess.DEVNULL, check=True)


def populate(docker: list[str], node: str, database: str, password: str) -> None:
    execute(docker, node, database, journal_setup(password))


def journal_setup(password: str) -> str:
    sql = []
    for path in sorted((ROOT / "migrations/journal").glob("*.up.sql")):
        sql.extend(["BEGIN;", path.read_text(), "COMMIT;"])
    sql.append(f"ALTER ROLE failover PASSWORD '{password}';")
    sql.append(f"ALTER ROLE journal_guard PASSWORD '{password}';")
    sql.append(f"ALTER ROLE budget_sampler PASSWORD '{password}';")
    # Match ordinary_seal() and operation() in the control-plane fixture.
    sql.append("""
CREATE TABLE journal.event_test PARTITION OF journal.event
    FOR VALUES FROM ('2026-01-01T12:00:00Z') TO ('2026-01-01T13:00:00Z');
INSERT INTO journal.journal_meta
    (dataset_id,generation,epoch,activation_id,phase,active_slot,incarnation,
     operation_id,maint_paused_at,maint_pause_reason)
VALUES ('00000000-0000-0000-0000-000000000051',1,1,'00000000-0000-0000-0000-000000000052',
        'active','slot_a','00000000-0000-0000-0000-00000000004d',NULL,now(),'test');
INSERT INTO journal.ledger_position(dataset_id,activation_id,epoch,txid,seq,at)
SELECT dataset_id,activation_id,epoch,'150'::xid8,150,now() FROM journal.journal_meta;
INSERT INTO journal.sampler_cursor(dataset_id,activation_id,epoch,txid,seq)
SELECT dataset_id,activation_id,epoch,'202'::xid8,202 FROM journal.journal_meta;
INSERT INTO journal.budget_snapshot
    (scope,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,
     organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,
     n_live,horizon_lag_ms,written_at)
VALUES ('global',0,0,0,0,0,0,0,'degraded',1,0,now());
INSERT INTO journal.processing_highwater
    (dataset_id,origin_activation_id,epoch,txid,seq,closed_h,cycle_id,exposure_state,
     exposure_dataset_id,exposure_activation_id,exposure_epoch,exposure_txid,exposure_seq,
     qualified_floor_p,exposure_continuity_id,exposure_continuity_sha256)
SELECT dataset_id,activation_id,1,'150'::xid8,150,'155'::xid8,gen_random_uuid(),'known_clear',
       dataset_id,activation_id,1,'150'::xid8,150,'2026-01-01T12:00:00Z',
       '00000000-0000-0000-0000-000000000066',decode(repeat('a2',32),'hex')
FROM journal.journal_meta;
""")
    sql.append(events(201, 202))
    return "\n".join(sql)


def events(first: int, last: int) -> str:
    return f"""
INSERT INTO journal.event
    (txid,seq,accepted_at,organization_id,project_id,environment_id,env_kind,source_class,
     bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,
     cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload)
OVERRIDING SYSTEM VALUE
SELECT n::text::xid8,n,'2026-01-01T12:00:00Z','00000000-0000-0000-0000-000000000007',
       '00000000-0000-0000-0000-000000000008','00000000-0000-0000-0000-000000000009',
       1,1,1,'seed-fixture-event-'||n,1,'2026-01-01',1,1,1,1,0,121,false,false,false,'x'::bytea
FROM generate_series({first},{last}) n;
"""


def execute(docker: list[str], node: str, database: str, sql: str, *, port: int = 5432) -> None:
    subprocess.run(
        [*docker, "exec", "-i", node, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1",
         "-p", str(port), "-U", "postgres", "-d", database],
        input=sql, text=True, check=True, stdout=subprocess.DEVNULL,
    )


def hourly_setup(password: str) -> str:
    return f"""
ALTER ROLE ledger_journal PASSWORD '{password}';
INSERT INTO journal.journal_cursor
    (dataset_id,activation_id,epoch,txid,seq,certificate_kind,closed_h,
     timestamp_state,accepted_at,processed_until)
SELECT dataset_id,activation_id,epoch,'202'::xid8,202,'processed','203'::xid8,
       'known','2026-01-01T12:00:00Z','2026-01-01T12:00:01Z' FROM journal.journal_meta;
"""


def recent_setup(password: str, day: str, *, retained: bool) -> str:
    # Date only the fixture rows. Never rewrite a migration.
    schema, data = journal_setup(password).split("CREATE TABLE journal.event_test", 1)
    if retained:
        # Derive the independent sampler input from the full fixture.
        data += events(148, 150) + """
INSERT INTO journal.quota_usage
SELECT organization_id, project_id, env_kind, source_class, bill_class,
       date_trunc('hour', accepted_at, 'UTC'), count(*)
FROM journal.event
GROUP BY 1, 2, 3, 4, 5, 6;
"""
    else:
        data += """
UPDATE journal.journal_meta SET designated_target='slot_b',
    target_incarnation='00000000-0000-0000-0000-00000000004e',
    assignment_id='00000000-0000-0000-0000-00000000004f';
"""
    return schema + "CREATE TABLE journal.event_test" + (data + hourly_setup(password)).replace("2026-01-01", day)


def selected_setup(password: str, day: str) -> str:
    return recent_setup(password, day, retained=False)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--pitr", action="store_true", help="recover a physical backup to a named restore point")
    modes.add_argument("--selected", action="store_true", help="load a preselected day across database replacement")
    modes.add_argument("--retained", action="store_true", help="run the ledger worker after a retained cut")
    modes.add_argument("--physical", action="store_true", help="use real replay observations")
    modes.add_argument("--hourly", action="store_true", help="replay retained events after step 9 in isolation")
    modes.add_argument("--hourly-fault", choices=("lost", "changed", "pause", "race"),
                       help="fault during the first hourly host reply, in a fresh database")
    args = parser.parse_args()
    host = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
        text=True,
    ).strip()
    if not host.startswith("unix:///"):
        raise RuntimeError("expected local Docker socket")
    docker = ["docker", "--host", host]
    # Each test re-executes itself as several peers. A concurrent local
    # rebuild must not replace the executable between those calls.
    artifact = Path(build())
    with tempfile.TemporaryDirectory(dir=artifact.parent, prefix="step9-") as root:
        binary = shutil.copy2(artifact, Path(root) / artifact.name)
        run_cases(args, docker, binary)


def run_cases(args: argparse.Namespace, docker: list[str], binary: Path) -> None:
    tests = subprocess.check_output([binary, "--list", "--ignored", "--exact", TEST], text=True)
    if f"{TEST}: test" not in tests.splitlines():
        raise RuntimeError("step 9 process test missing")
    database = "metrilark_journal" if args.physical else "step9_" + uuid.uuid4().hex
    password = secrets.token_hex(24)
    with cluster(docker, "metrilark", pitr=args.pitr) as (control, port, secret), cluster(docker, database) as journal:
        node, journal_port, _ = journal
        if args.retained or args.selected or args.pitr:
            day = (datetime.now(timezone.utc).date() - timedelta(days=4)).isoformat()
            execute(docker, node, database, recent_setup(password, day, retained=args.retained))
        else:
            populate(docker, node, database, password)

        def exercise(case: str, extra: dict[str, str]) -> str:
            result = subprocess.run(
                [binary, "--exact", TEST, "--ignored", "--nocapture", "--test-threads=1"],
                cwd=ROOT, check=False, timeout=150, stdout=subprocess.PIPE, text=True,
                env={
                    **extra,
                    "METRILARK__CONTROL_DB__HOST": "127.0.0.1",
                    "METRILARK__CONTROL_DB__PORT": port,
                    "METRILARK__CONTROL_DB__DATABASE": "metrilark",
                    "METRILARK__CONTROL_DB__USER": "postgres",
                    "METRILARK__CONTROL_DB__PASSWORD": secret,
                    "METRILARK_TEST_STEP9_CASE": case,
                    "METRILARK_TEST_STEP9_PORT": journal_port,
                    "METRILARK_TEST_STEP9_DATABASE": database,
                    "METRILARK_TEST_STEP9_PASSWORD": password,
                },
            )
            print(result.stdout, end="", flush=True)
            result.check_returncode()
            check_result(result.stdout, case)
            return result.stdout

        if args.pitr:
            recovery = runpy.run_path(str(Path(__file__).with_name("restore_ledger_pitr.py")))
            with recovery["recover"](docker, control) as extra:
                exercise("selected", {**extra, "METRILARK_TEST_STEP9_DAY": day})
            return
        if args.selected:
            exercise("selected", {"METRILARK_TEST_STEP9_DAY": day})
            return
        if args.retained:
            observer = secrets.token_hex(24)
            execute(docker, node, database, f"ALTER ROLE failover PASSWORD '{observer}';")
            output = exercise("retained", {
                "METRILARK_TEST_STEP9_DAY": day,
                "METRILARK_TEST_STEP9_OBSERVER_PASSWORD": observer,
                "METRILARK_TEST_STEP9_AUDIT_PASSWORD": secrets.token_hex(24),
            })
            if output.count("retained cut and worker retry passed") != 1:
                raise RuntimeError("retained replay test missing")
            return
        if args.hourly or args.hourly_fault:
            execute(docker, node, database, hourly_setup(password))
            extra = {"METRILARK_TEST_HOURS_FAULT": args.hourly_fault} if args.hourly_fault else {}
            exercise("hourly", extra)
            return
        if args.physical:
            # The restored cursor is retained. The legitimate next action
            # after resuming replay is to reserve no correction at all.
            execute(docker, node, database, events(150, 150))
            stand = runpy.run_path(str(Path(__file__).with_name("restore_cut_live.py")))
            with stand["physical"](docker, node) as extra:
                exercise("physical", extra)
            return
        # Mutations are cumulative and confined to this disposable journal.
        cases = [
            ("no-archive", ""), ("skip", ""), ("insert", ""),
            ("pages", events(203, 4300)),
            ("old-rebase", "DELETE FROM journal.event WHERE seq>202;"), ("two-rebases", ""),
            ("default-child", "CREATE TABLE journal.event_other PARTITION OF journal.event DEFAULT"),
            ("long-child", "DROP TABLE journal.event_other; CREATE TABLE journal.event_long PARTITION OF journal.event FOR VALUES FROM ('2026-01-01T13:00:00Z') TO ('2026-01-01T15:00:00Z')"),
            ("equal", "DROP TABLE journal.event_long;" + events(150, 150)), ("covered", events(149, 149)),
            ("stale-seal", ""),
            ("foreign-slot", "UPDATE journal.journal_meta SET active_slot='slot_b'"),
            ("wrong-volume", "UPDATE journal.journal_meta SET active_slot='slot_a', incarnation=gen_random_uuid()"),
            ("foreign-operation", "UPDATE journal.journal_meta SET incarnation='00000000-0000-0000-0000-00000000004d', operation_id=gen_random_uuid()"),
            ("empty", "UPDATE journal.journal_meta SET operation_id=NULL; DELETE FROM journal.event"),
            ("missing-pause", events(201, 202) + "UPDATE journal.journal_meta SET maint_paused_at=NULL, maint_pause_reason=NULL"),
        ]
        if len(cases) != 16:
            raise RuntimeError("expected 16 cumulative step 9 cases")
        for case, setup in cases:
            print(f"Step 9 with separate journal ({case})", flush=True)
            if setup:
                execute(docker, node, database, setup)
            exercise(case, {})
        print(f"Step 9 separate journal: {len(cases)} cases passed", flush=True)


if __name__ == "__main__":
    main()
