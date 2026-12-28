#!/usr/bin/env python3
"""Check sealed, raw and quarantined hours with disposable local databases.

Run with python3 -I scripts/dev/restore_ledger_live.py. Uses only cached
images and dependencies, temporary passwords and loopback ports. Object
version history is served by an in-process read-only S3 test fixture.
"""
from __future__ import annotations

from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from pathlib import Path
import runpy
import secrets
import subprocess
import time
from uuid import UUID

HERE = Path(__file__).resolve().parent
step = runpy.run_path(str(HERE / "restore_step9_live.py"))
services = runpy.run_path(str(HERE / "restore_services_live.py"))
IMAGE = "clickhouse/clickhouse-server:26.8"
TEST = "ledger_comparison::compare_three_stores"


def schema(name: str, day: str, *, paired: bool = False) -> str:
    directory = HERE.parents[1] / "migrations/clickhouse"
    tables = (directory / "0001_analytics_tables.sql").read_text()
    alter = (directory / "0003_quarantine_journal_fields.sql").read_text()
    ddl = [f"CREATE DATABASE {name}; USE {name};"]
    for table in ["events_raw", "quarantine"]:
        start = tables.index(f"CREATE TABLE IF NOT EXISTS {table} (")
        ddl.append(tables[start:tables.index(";", start) + 1])
    ddl.append(alter)
    # `rebuild_schema` copies this table whole into the fully migrated one.
    engagement = (directory / "0006_engagement.sql").read_text()
    start = engagement.index("ALTER TABLE events_raw\n")
    ddl.append(engagement[start:engagement.index(";", start) + 1])
    ddl.append(f"GRANT SELECT ON {name}.events_raw TO worker;")
    ddl.append(f"GRANT SELECT ON {name}.quarantine TO worker;")

    def events(table: str, hour: int, n: int, label: str, *, org: int = 7,
               project: int = 8, env: int = 9, kind: str = "production", bill: str = "billable"):
        field, value = (",env_kind", f",'{kind}'") if table == "quarantine" else ("", "")
        ddl.append(f"""
INSERT INTO {table}
    (organization_id,project_id,environment_id,source_class,event_id,
     accepted_at,analytic_date,ver,bill_class{field})
SELECT toUUID('{UUID(int=org)}'),toUUID('{UUID(int=project)}'),toUUID('{UUID(int=env)}'),
       'public_browser',concat('{label}',toString(number)),
       toDateTime64('{day} {hour:02d}:00:00',6,'UTC'),toDate('{day}'),1,'{bill}'{value}
FROM numbers({n});
""")

    events("events_raw", 11, 12, "earlier")
    events("events_raw", 11, 12, "earlier")  # FINAL must collapse repeated delivery.
    events("quarantine", 11, 1, "held")
    events("events_raw", 12, 3, "later")
    events("events_raw", 13, 1, "outside")
    events("events_raw", 12, 1, "bot", bill="bot")
    events("events_raw", 12, 1, "other-env", env=55)
    events("quarantine", 12, 1, "staging", kind="staging")
    if paired:
        events("events_raw", 12, 3, "second", project=18, env=19)
        events("quarantine", 12, 1, "held-second", project=18, env=19)
        if name == "drift":
            events("events_raw", 12, 1, "extra-second", project=18, env=19)
    elif name == "drift":
        events("quarantine", 12, 1, "extra")
    if name == "foreign":
        events("events_raw", 12, 1, "unknown", org=17, project=18)
    return "\n".join(ddl)


def rebuild_schema(directory: Path, day: str) -> str:
    """The day builder uses the qualified metrilark and build_tmp tables."""
    ddl = ["CREATE DATABASE metrilark; USE metrilark;"]
    ddl.extend(path.read_text() for path in sorted(directory.glob("*.sql")))
    ddl.extend([
        "INSERT INTO metrilark.events_raw SELECT * FROM normal.events_raw;",
        "INSERT INTO metrilark.quarantine SELECT * FROM normal.quarantine;",
        "GRANT CREATE TABLE, DROP TABLE, SELECT, INSERT ON build_tmp.* TO builder, catchup;",
        "GRANT OPTIMIZE ON metrilark.events_raw TO floor_check;",
    ])
    for table in ("events_raw", "events_raw_staging", "dirty_days", "ingest_checkpoint", "diag_purge"):
        ddl.append(f"GRANT SELECT ON metrilark.{table} TO builder, catchup;")
    for table in ("visits", "agg_day", "agg_15m", "agg_dim_daily", "diag_daily"):
        ddl.append(f"GRANT SELECT, INSERT, ALTER DELETE ON metrilark.{table} TO builder, catchup;")
    # The deletion registry is present before the first replay pass.
    for table in ("events_raw", "events_raw_staging", "visits", "agg_day", "agg_15m",
                      "agg_dim_daily", "diag_daily", "diag_purge", "dirty_days", "quarantine"):
        ddl.append(f"GRANT SELECT ON metrilark.{table} TO maint;")
    # One closed day has two pageviews, a custom event, and a stale marker.
    ddl.append(f"""
INSERT INTO metrilark.events_raw
(organization_id,project_id,environment_id,generation,source_class,event_id,
 accepted_at,analytic_date,project_tz,journal_txid,journal_seq,ver,visitor_id,
 name,occurred_at,t_raw,path,bill_class)
SELECT toUUID('{UUID(int=7)}'),toUUID('{UUID(int=8)}'),toUUID('{UUID(int=9)}'),1,
 'public_browser',concat('restore-closed-day-',toString(number)),
 stamp,toDate(stamp),'UTC',100+number,100+number,1,404,
 if(number=1,'signup','pageview'),stamp,stamp,'/example','billable'
FROM (SELECT number, toDateTime64('{day} 12:00:00',6,'UTC') - INTERVAL 1 DAY
 + toIntervalMinute(number) AS stamp FROM numbers(3));
INSERT INTO metrilark.agg_day
 (organization_id,project_id,environment_id,generation,analytic_date,metrics_v,
 source_epoch,source_txid,source_seq,built_at,visitors,visits,pageviews,events)
 SELECT toUUID('{UUID(int=7)}'),toUUID('{UUID(int=8)}'),toUUID('{UUID(int=9)}'),1,
 toDate('{day}')-1,1,1,102,102,toDateTime('{day} 02:00:00','UTC'),900,901,902,903;
""")
    return "\n".join(ddl)


def restore_schema(day: str, rebuild: bool = False) -> str:
    """One project has an older aggregate, one has only raw data."""
    directory = HERE.parents[1] / "migrations/clickhouse"
    database = "metrilark" if rebuild else "normal"
    if rebuild:
        schema_sql = rebuild_schema(directory, day)
    else:
        tables = (directory / "0001_analytics_tables.sql").read_text()
        statements = []
        for table in ("agg_day", "ingest_checkpoint", "dirty_days"):
            start = tables.index(f"CREATE TABLE IF NOT EXISTS {table} (")
            statements.append(tables[start:tables.index(";", start) + 1])
        statements.append((directory / "0005_staging_raw_floor.sql").read_text())
        statements.append(f"""
INSERT INTO agg_day(organization_id,project_id,environment_id,analytic_date)
 SELECT toUUID('{UUID(int=7)}'), toUUID('{UUID(int=8)}'), toUUID('{UUID(int=9)}'), toDate('{day}')-1;
""")
        schema_sql = "\n".join(statements)
    return f"""
USE normal;
{schema_sql}
USE {database};
GRANT INSERT ON {database}.events_raw TO replay_writer;
GRANT INSERT ON {database}.dirty_days TO replay_writer;
GRANT INSERT ON {database}.ingest_checkpoint TO replay_writer;
INSERT INTO ingest_checkpoint
    (dataset_id,activation_id,stream,journal_epoch,position_kind,journal_txid,journal_seq,
     accepted_at,processed_until,written_at)
SELECT toUUID('{UUID(int=81)}'), toUUID('{UUID(int=82)}'), item.1, 1, 'known', item.2, item.2,
       toDateTime64('{day} 12:00:00',6,'UTC'),
       toDateTime64('{day} 12:00:00.123456',6,'UTC'),
       toDateTime64('{day} 12:30:00',6,'UTC') - toIntervalMinute(item.3)
FROM (SELECT arrayJoin([('main',150,15),('main',202,0),('changed',201,0),
                        ('ambiguous',201,0),('ambiguous',202,0)]) AS item);
GRANT SELECT ON {database}.ingest_checkpoint TO floor_check;
GRANT SELECT ON {database}.ingest_checkpoint TO maint;
GRANT SELECT ON {database}.events_raw TO floor_check;
GRANT SELECT ON {database}.agg_day TO floor_check;
GRANT INSERT ON {database}.staging_raw_floor TO floor_check;
"""


@contextmanager
def analytics(docker: list[str], day: str, runner: str | None = None, *, restore: bool = False, rebuild: bool = False):
    if rebuild and not restore:
        raise ValueError("rebuild requires restore")
    if restore and runner is None:
        raise ValueError("isolated runner required")
    key = secrets.token_hex(24)
    network = ["--network", "container:" + runner] if runner else ["-p", "127.0.0.1::8123"]
    args = [*network, "--tmpfs", "/var/lib/clickhouse:rw,nosuid,nodev,size=768m",
            "--tmpfs", "/var/log/clickhouse-server:rw,noexec,nosuid,nodev,size=64m",
            "--memory", "2g", "--cpus", "2", "-e", "CLICKHOUSE_PASSWORD",
            "-e", "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1", IMAGE]
    with services["temporary"](docker, args, CLICKHOUSE_PASSWORD=secrets.token_hex(24)) as node:
        cmd = [*docker, "exec", "-i", node, "clickhouse-client", "--multiquery"]
        for _ in range(60):
            res = subprocess.run(cmd, input=b"SELECT 1", timeout=5,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if res.returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("local analytics server did not start")
        subprocess.run(cmd, input=f"CREATE USER worker IDENTIFIED WITH sha256_password BY '{key}';",
                       text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
        for name in ("normal", "drift", "foreign"):
            subprocess.run(cmd, input=schema(name, day, paired=runner is not None),
                           text=True, check=True, timeout=35)
        if restore and runner is not None:
            password = secrets.token_hex(24)
            subprocess.run(cmd, input=f"CREATE USER floor_check IDENTIFIED WITH sha256_password BY '{password}';",
                           text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
            maint = secrets.token_hex(24)
            subprocess.run(cmd, input=f"CREATE USER maint IDENTIFIED WITH sha256_password BY '{maint}';",
                           text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
            replay = secrets.token_hex(24)
            subprocess.run(cmd, input=f"CREATE USER replay_writer IDENTIFIED WITH sha256_password BY '{replay}';",
                           text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
            subprocess.run(
                [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
                 'umask 077; cat > "$1"; chmod 0400 "$1"',
                 "prepare", "/run/secrets/replay-writer"],
                input=replay, text=True, timeout=10, check=True,
            )
            accounts = [("restore-analytics", password), ("restore-maint", maint)]
            if rebuild:
                builder = secrets.token_hex(24)
                subprocess.run(cmd, input=f"CREATE USER builder IDENTIFIED WITH sha256_password BY '{builder}';",
                               text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
                accounts.append(("restore-builder", builder))
                catchup = secrets.token_hex(24)
                subprocess.run(cmd, input=f"CREATE USER catchup IDENTIFIED WITH sha256_password BY '{catchup}';",
                               text=True, check=True, timeout=10, stderr=subprocess.DEVNULL)
                subprocess.run(
                    [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
                     'umask 077; cat > "$1"; chmod 0400 "$1"',
                     "prepare", "/run/secrets/verify-catchup"],
                    input=catchup, text=True, timeout=10, check=True,
                )
            subprocess.run(cmd, input=restore_schema(day, rebuild), text=True, check=True, timeout=20)
            for filename, value in accounts:
                subprocess.run(
                    [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
                     'umask 077; cat > "$1"; chmod 0400 "$1"; chown 22006:22006 "$1"',
                     "prepare", "/run/secrets/" + filename],
                    input=value, text=True, timeout=10, check=True,
                )
        port = "8123"
        if runner is None:
            address = subprocess.check_output([*docker, "port", node, "8123/tcp"], text=True).strip()
            host, port = address.split(":")
            if host != "127.0.0.1" or not port.isdecimal():
                raise RuntimeError("local analytics port expected")
        inputs = {"METRILARK_TEST_ANALYTICS_PORT": port, "METRILARK_TEST_ANALYTICS_KEY": key}
        if rebuild:
            verification = runpy.run_path(str(HERE / "restore_verify_fixture.py"))["verification"]
            inputs["verification"] = lambda case: verification(cmd, day, case)
        yield inputs
        if restore:
            # One marker per completed floor write, including the attempt
            # whose final audit insert was refused. Readers use the latest.
            database = "metrilark" if rebuild else "normal"
            query = f"SELECT count(), count(unknown_since) FROM {database}.staging_raw_floor"
            rows = subprocess.check_output(cmd, input=query, text=True, timeout=10)
            if rows.strip().split() != ["2", "2"]:
                raise RuntimeError("expected both staging floor observations")
            query = f"""
SELECT count(), uniqExact(event_id) FROM {database}.events_raw
WHERE event_id IN ('seed-fixture-event-201','seed-fixture-event-202');
SELECT count() FROM {database}.dirty_days WHERE journal_seq=202;
SELECT count() FROM {database}.ingest_checkpoint
 WHERE stream='main' AND journal_seq=202 AND written_at > now() - INTERVAL 1 HOUR;
"""
            counts = subprocess.check_output(cmd, input=query, text=True, timeout=10).split()
            if counts != ["2", "2", "1", "1"]:
                raise RuntimeError(f"unexpected replay rows, days or checkpoints: {counts}")

            if rebuild:
                query = f"""
SELECT count(),sum(visitors),sum(visits),sum(pageviews),sum(events),max(source_seq)
 FROM metrilark.agg_day WHERE analytic_date=toDate('{day}')-1;
SELECT count(),countIf(name='pageview'),uniqExact(visitor_id)
 FROM metrilark.events_raw FINAL WHERE analytic_date=toDate('{day}')-1;
SELECT count() FROM metrilark.visits WHERE analytic_date=toDate('{day}')-1;
"""
                counts = subprocess.check_output(cmd, input=query, text=True, timeout=10).split()
                if counts != ["1", "1", "1", "2", "1", "202", "3", "2", "1", "1"]:
                    raise RuntimeError(f"rebuilt totals disagree with original events: {counts}")


def main() -> None:
    docker = services["local_docker"]()
    binary = step["build"]()
    tests = subprocess.check_output([binary, "--list", "--ignored", "--exact", TEST], text=True)
    if f"{TEST}: test" not in tests.splitlines():
        raise RuntimeError("comparison test missing")
    day = (datetime.now(timezone.utc).date() - timedelta(days=3)).isoformat()
    with step["cluster"](docker, "metrilark") as (_, port, secret), analytics(docker, day) as env:
        subprocess.run(
            [binary, "--exact", TEST, "--ignored", "--nocapture", "--test-threads=1"],
            check=True, timeout=110,
            env={**env, "METRILARK_TEST_STEP9_DAY": day,
                 "METRILARK__CONTROL_DB__HOST": "127.0.0.1", "METRILARK__CONTROL_DB__PORT": port,
                 "METRILARK__CONTROL_DB__DATABASE": "metrilark", "METRILARK__CONTROL_DB__USER": "postgres",
                 "METRILARK__CONTROL_DB__PASSWORD": secret},
        )


if __name__ == "__main__":
    main()
