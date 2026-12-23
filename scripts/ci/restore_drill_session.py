"""The stand part of the restore drill (4-07 S24): Session and the runners of scenarios a, b and d.

NEVER EXECUTED by its author: written from the code and the existing S1/S7 harnesses. Offline logic is in
restore_drill_logic.py. Names and their sources are listed in the docstring of restore_drill.py."""
from __future__ import annotations

import importlib.util
import json
import os
import secrets
import shutil
import subprocess
import sys
import time
import uuid
from collections.abc import Mapping
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType


def load_script(name: str, relative: str) -> ModuleType:
    """A script by path relative to this file, loaded once (`python3 -I` puts no script dir on sys.path).
    The S1/S7 harnesses register the same names, so the instances are shared."""
    if name not in sys.modules:
        path = (Path(__file__).parent / relative).resolve()
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


LOGIC = load_script("restore_drill_logic", "restore_drill_logic.py")
LEVERS = load_script("metrilark_stand_levers", "../dev/stand_levers.py")
PROXY = load_script("restore_drill_proxy", "restore_drill_proxy.py")
BOOTSTRAP = load_script("metrilark_stand_bootstrap", "../dev/stand_bootstrap.py")
ROOT = Path(__file__).resolve().parents[2]
E2E_SQL = ROOT / "tests/e2e-golden/sql"  # the e2e's own queries: checkpoints and torn parts (faults_runtime.rs:50-52)
DATABASE = "metrilark"
RAW_TABLES = ("events_raw", "events_raw_staging")
EVENT_NAME = "restore_drill"
CANARY_TABLE = "public.restore_drill_canary"
CANARY_ROWS, CANARY_INTERVAL_SECONDS, AFTER_MARKER = 4, 5, 99
RESTORE_DIR, RESTORE_PORT = "/tmp/restore-drill-pitr", 5445
EVENTS_BEFORE_COPY, EVENTS_AFTER_COPY, CATCH_UP_SECONDS = 20, 10, 180
ARCHIVE_LAG_WAIT_SECONDS = 150  # archive_timeout is 60 s: more than 150 s without an archived segment is a finding
CHECKPOINT_WAIT_SECONDS = 14 * 60  # the overlap is 10 min; the stand must not wait much longer than that
CHECKPOINT_POLL_SECONDS = 30
ISO_UTC = "'YYYY-MM-DD\"T\"HH24:MI:SS.US'"


class Session:
    """The full stand with pgBackRest provisioned (S7 harness), the ClickHouse sidecar (S1 harness)
    and the CLI environment. Use as a context manager: it puts the stand back as it found it."""

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = state_dir = state_dir.resolve()
        self.pgmod = load_script("metrilark_stand_pg_backup", "stand_pg_backup_checks.py")
        self.chmod_ = self.pgmod.common()  # scripts/ci/stand_backup_checks.py
        self.smoke = load_script("metrilark_staging_smoke", "staging_smoke.py")
        self.processes = load_script("metrilark_stack_processes", "../dev/stack_processes.py")
        self.pg, self.ch = self.pgmod.Stand(state_dir), self.chmod_.Stand(state_dir)
        self.module = self.pg.module
        self.live = state_dir / "live"
        self.stack = self.smoke.read_env_file(self.live / "stack.env")
        self.env: dict[str, str] = {}
        self.writer = self.reader = self.state_dir
        self.full_label = ""
        self.running: set[str] = set()
        # stack_processes keeps its state path in a module global that is "." until configured; set it before
        # anything can fail, so a cleanup after a failed __enter__ reads the stand's state, not the cwd.
        self.processes.configure(self.live / "stack.env", self.live / "logs")

    @property
    def services(self) -> dict[str, str]:
        """The stand's services as the S7 helper last read them back: recreating or restarting a container
        moves its published port (Stand.rediscover), so a copy taken at construction would go stale."""
        return self.pg.services

    def refresh_clickhouse(self) -> object:
        """After the stand's ClickHouse restarted: its new published port, for both harnesses."""
        self.pg.rediscover()
        self.ch.services = dict(self.pg.services)
        return self.ch.source()

    @property
    def project(self) -> str:
        """The demo project as the stores keep it: journal.event.project_id is uuid and ClickHouse's is UUID,
        while stack.env holds the API's TypeID (prj_...); stand_levers.typeid_uuid converts it."""
        return LEVERS.typeid_uuid(self.stack["METRILARK_LIVE_DEMO_PROJECT_ID"], "prj", "METRILARK_LIVE_DEMO_PROJECT_ID")

    def __enter__(self) -> Session:
        mode = self.module.journal_mode(self.services)
        if mode != LOGIC.JOURNAL_MODE:
            raise RuntimeError(f"the stand runs the {mode} journal, the drill needs {LOGIC.JOURNAL_MODE}")
        self.chmod_.stop_host_processes(self.state_dir)
        try:
            self.pg.provision()
            self.env = self.cli_environment(self.pg.operator_logins())
            self.pgmod.backup(self.pg, self.env, "full", "drill-pg-full")
            self.full_label = self.pgmod.backups_by_repo(self.pg.info())[1][-1][1]
            self.chmod_.build_image()
            self.writer, self.reader = self.ch.provision()
            self.ch.manifest_env = self.env
        except BaseException as error:
            self.__exit__(type(error), error, error.__traceback__)
            raise
        return self

    def cleanup_steps(self) -> list[tuple[str, object]]:
        return [("stop host processes", lambda: self.stop(*sorted(self.running))),
                ("clear cp_restore and failover", self.pg.clear_logins),
                ("clear cp_failover", lambda: self.pg.sql("control-pg", DATABASE,
                                                          "ALTER ROLE cp_failover PASSWORD NULL")),
                ("unprovision pgBackRest", self.pg.unprovision)]

    def __exit__(self, error_type: object = None, *_: object) -> None:
        """Every step runs even when an earlier one fails, and the work directories (they hold the temporary
        passwords) always go. A cleanup failure is printed; it is raised only when no error is in flight, so it
        never hides the error that ended the drill."""
        failures = []
        for name, step in self.cleanup_steps():
            try:
                step()  # type: ignore[operator]
            except Exception as failure:  # noqa: BLE001 - each step is reported, the next one still runs
                failures.append(f"{name}: {LOGIC.describe_error(failure)}")
        for work in (self.pg.work, self.ch.work):
            shutil.rmtree(work, ignore_errors=True)
        for failure in failures:
            print(f"restore-drill: cleanup: {failure}", file=sys.stderr)
        if failures and error_type is None:
            raise RuntimeError(f"restore-drill: cleanup failed: {'; '.join(failures)}")

    def cli_environment(self, base: Mapping[str, str], clickhouse_port: str | None = None) -> dict[str, str]:
        """`operator_logins()` (cp_restore, journal failover, buckets) plus what steps 1, 12, 13 and verify
        read: cp_failover (temporary password), ClickHouse admin/maint/builder, collector, worker_reader.
        The password is set through the S7 helper (`docker exec ... psql -c`), so it is visible in that child's
        argv on this machine until the role is cleared at exit; the helper is outside this ticket's paths."""
        module, services = self.module, dict(self.services)
        if clickhouse_port:
            services["STAND_CLICKHOUSE_PORT"] = clickhouse_port
        failover_password = secrets.token_hex(24)
        self.pg.set_password("control-pg", DATABASE, "cp_failover", failover_password)
        self.chmod_.write_secret(self.pg.work, "cp-failover", failover_password)
        env = dict(base)
        env |= {"METRILARK__FAILOVER_DB__HOST": "127.0.0.1",
                "METRILARK__FAILOVER_DB__PORT": services["STAND_CONTROL_PG_PORT"],
                "METRILARK__FAILOVER_DB__DATABASE": DATABASE,
                "METRILARK__FAILOVER_DB__PASSWORD_FILE": str(self.pg.work / "cp-failover")}
        env |= {"METRILARK__CLICKHOUSE__URL": f"http://127.0.0.1:{services['STAND_CLICKHOUSE_PORT']}",
                "METRILARK__CLICKHOUSE__USER": "metrilark",
                "METRILARK__CLICKHOUSE__DATABASE": module.CLICKHOUSE_DATABASE,
                "METRILARK__CLICKHOUSE__PASSWORD_FILE": str(Path(services["STAND_SECRETS_DIR"]) / "clickhouse-admin")}
        # check 1 of `restore verify` reads versioned objects strictly unless told this is a single-version
        # (local Garage) stand; staging and production reject the key, so it is set for this stand only.
        env["METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND"] = "true"
        for section in (module.clickhouse(services, "METRILARK__CLICKHOUSE_MAINT", "maint", "clickhouse-maint"),
                        module.clickhouse(services, "METRILARK__CLICKHOUSE_BUILDER", "builder", "clickhouse-builder"),
                        module.postgres(services, "METRILARK__COLLECTOR_DB", module.CONTROL, "cp_collector",
                                        "control-pg-cp-collector"),
                        module.postgres(services, "METRILARK__JOURNAL_WORKER_DB", module.JOURNAL, "worker_reader",
                                        "journal-worker-reader")):
            env |= section
        return env

    def operator_events(self, since: datetime) -> list[dict]:
        query = ("SELECT coalesce(json_agg(json_build_object('at', at, 'action', action, 'details', details) "
                 "ORDER BY at), '[]') FROM public.operator_event WHERE action = 'restore.run' "
                 f"AND at >= '{since.isoformat()}'")
        return json.loads(self.pg.sql("control-pg", DATABASE, query))

    def journal_sql(self, statement: str) -> str:
        return self.smoke.journal_query(self.services, self.module, statement).strip()

    def journal_ids(self, prefix: str) -> list[str]:
        rows = self.journal_sql(f"SELECT DISTINCT event_id FROM journal.event WHERE project_id = '{self.project}' "
                                f"AND event_id LIKE '{prefix}%' ORDER BY event_id")
        return rows.split()

    def journal_cursor_seq(self) -> int | None:
        value = self.journal_sql("SELECT seq FROM journal.journal_cursor")
        return int(value) if value else None

    def clickhouse_ids(self, clickhouse: object, prefix: str) -> dict[str, list[str]]:
        """event_id rows per table after FINAL, the way the product counts a ReplacingMergeTree."""
        return {table: clickhouse.query(  # type: ignore[attr-defined]
            f"SELECT event_id FROM {DATABASE}.{table} FINAL WHERE project_id = {{p:UUID}} "
            "AND event_id LIKE {e:String} ORDER BY event_id", {"p": self.project, "e": f"{prefix}%"}).split()
            for table in RAW_TABLES}

    def shred_dry_run(self) -> int:
        """export_keys_shred(true) as cp_failover over the published port (pg_hba admits the operator's host).
        The password goes through the child's environment (PGPASSWORD), never its argv."""
        environment = LOGIC.allowed_environment(os.environ, {"PGPASSWORD": (self.pg.work / "cp-failover").read_text()})
        result = subprocess.run(
            ["psql", "-X", "-At", "-h", "127.0.0.1", "-p", self.services["STAND_CONTROL_PG_PORT"], "-U", "cp_failover",
             "-d", DATABASE, "-c", "SELECT public.export_keys_shred(true)"],
            env=environment, text=True, capture_output=True, timeout=60, check=False, cwd=ROOT)
        if result.returncode:
            raise RuntimeError(f"export_keys_shred(dry_run) failed: {result.stderr.strip()[-300:]}")
        return int(result.stdout.strip())

    def common_measures(self) -> dict[str, object]:
        age = self.pgmod.oldest_full_age_days(self.pg.info(), datetime.now(timezone.utc).timestamp())
        return {"journal_mode": self.module.journal_mode(self.services),
                "export_keys_shred_dry_run": self.shred_dry_run(), "oldest_pg_copy_days": age}

    def cli(self, *args: str, env: Mapping[str, str] | None = None) -> str:
        what = f"metrilark {args[0]} {args[1] if len(args) > 1 else ''}"
        environment = LOGIC.allowed_environment(os.environ, env or self.env)
        return self.chmod_.checked([str(self.pg.binary), *args], what, env=environment, cwd=ROOT)

    def start(self, role: str, clickhouse_port: str | None = None) -> None:
        services = dict(self.services)
        if clickhouse_port:
            services["STAND_CLICKHOUSE_PORT"] = clickhouse_port
        state = self.processes.read_state()
        binary = self.module.binaries(services)[role]
        self.module.start_service(self.processes, role, binary, services, state, self.live / "logs")
        self.running.add(role)

    def stop(self, *roles: str) -> None:
        if not roles:
            return
        state = self.processes.read_state()
        for role in roles:
            self.processes.stop_process(*self.processes.recorded_process(state, role))
            self.running.discard(role)

    def wait_for_proxy_route(self) -> None:
        """After (re)starting ingest: until Caddy routes to it again. start() waits only for the local /readyz."""
        public_id = self.stack["METRILARK_LIVE_DEMO_PUBLIC_ID"]
        waited = PROXY.wait_for_proxy_route(lambda: BOOTSTRAP.probe_ingest(self.services, self.processes, public_id))
        print(f"restore-drill: Caddy routes to ingest again after {waited:.1f} s", flush=True)

    def send_events(self, count: int, prefix: str) -> None:
        for _ in range(count):
            body = json.dumps({"schema_version": 1, "event_id": f"{prefix}{uuid.uuid4().hex}", "name": EVENT_NAME,
                               "occurred_at": datetime.now(timezone.utc).isoformat(timespec="milliseconds")}).encode()
            status, answer = self.smoke.post_event(self.services, self.stack["METRILARK_LIVE_DEMO_PUBLIC_ID"], body)
            if status != 202:
                raise RuntimeError(f"ingest answered {status}: {answer[:200]!r}")

    def wait_clickhouse(self, clickhouse: object, prefix: str) -> None:
        """Until ClickHouse holds every journal event of the prefix."""
        deadline = time.monotonic() + CATCH_UP_SECONDS
        while True:
            wanted = set(self.journal_ids(prefix))
            present = {item for ids in self.clickhouse_ids(clickhouse, prefix).values() for item in ids}
            if wanted and wanted <= present:
                return
            if time.monotonic() > deadline:
                raise RuntimeError(f"ClickHouse holds {len(present & wanted)} of {len(wanted)} events "
                                   f"after {CATCH_UP_SECONDS} s")
            time.sleep(3)

    def checkpoints(self, clickhouse: object) -> list[object]:
        sql = (E2E_SQL / "checkpoints.ch.sql").read_text()
        answer = clickhouse.query(sql, {"stream": LOGIC.STREAM},  # type: ignore[attr-defined]
                                  database=self.chmod_.DATABASE)
        return LOGIC.checkpoints_from_answer(answer)

    def wait_overlap_checkpoint(self, clickhouse: object, prefix: str) -> object:
        """Restore step 4 and the unclean start need a checkpoint written 10 min before the newest one. The e2e
        gets it by running that long (faults_runtime.rs:479-493); so does the drill: heartbeat events keep the
        worker writing checkpoints, and the wait is printed. No row is faked."""
        deadline, started = time.monotonic() + CHECKPOINT_WAIT_SECONDS, time.monotonic()
        while True:
            rows = self.checkpoints(clickhouse)
            if (overlap := LOGIC.positioned_overlap(rows)) is not None:
                return overlap
            if time.monotonic() > deadline:
                found = "one without a journal position" if LOGIC.overlap_checkpoint(rows) else "none"
                span = (rows[-1].written_micros - rows[0].written_micros) / 1e6 if rows else 0  # type: ignore
                raise LOGIC.PreconditionError(
                    f"no positioned ingest_checkpoint 10 min older than the newest after {CHECKPOINT_WAIT_SECONDS} s "
                    f"({len(rows)} rows spanning {span:.0f} s, overlap row: {found}): the worker does not write "
                    "checkpoints on this stand")
            print(f"restore-drill: waiting for 10 min of checkpoint history, {time.monotonic() - started:.0f} s, "
                  f"{len(rows)} checkpoints", flush=True)
            self.send_events(1, prefix)
            time.sleep(CHECKPOINT_POLL_SECONDS)

    def torn_part_paths(self, clickhouse: object, overlap: object) -> list[str]:
        """Parts written after the overlap checkpoint: the scope of the e2e (faults_runtime.rs:500-540)."""
        if overlap.txid is None or overlap.seq is None:  # type: ignore[attr-defined]
            raise LOGIC.PreconditionError("the overlap checkpoint has no journal position")
        params = {"txid": str(overlap.txid), "seq": str(overlap.seq)}  # type: ignore[attr-defined]
        paths: list[str] = []
        for table, name in zip(RAW_TABLES, ("torn_parts.ch.sql", "torn_parts_staging.ch.sql")):
            sql = (E2E_SQL / name).read_text()
            paths += clickhouse.query(sql, {"table": table, **params},  # type: ignore[attr-defined]
                                      database=self.chmod_.DATABASE).split()
        return paths

    def tear_clickhouse_parts(self, clickhouse: object, overlap: object) -> tuple[int, object]:
        """Truncate the data files of the parts newer than the overlap checkpoint, restart ClickHouse, and
        return how many `broken*` detached parts it reports (the signal startup.rs:67-75 reads) with the
        client of the restarted server (its published port is new)."""
        paths = self.torn_part_paths(clickhouse, overlap)
        if not paths:
            raise LOGIC.PreconditionError("no raw part is newer than the overlap checkpoint: nothing to tear")
        container = self.ch.compose("ps", "-q", "clickhouse").strip()
        for path in paths:
            self.chmod_.checked(["docker", "exec", container, "find", path, "-name", "*.bin", "-exec", "truncate",
                                 "-s", "0", "{}", "+"], f"tear {path}")
        self.pg.keep_container_log("clickhouse", "restart")
        self.ch.compose("restart", "clickhouse")
        clickhouse = self.refresh_clickhouse()
        self.wait_ready(clickhouse)
        broken = int(clickhouse.query(  # type: ignore[attr-defined]
            "SELECT count() FROM system.detached_parts WHERE database = 'metrilark' AND startsWith(name, 'broken') "
            "AND table IN ('events_raw', 'events_raw_staging', 'quarantine')").strip())
        if broken == 0:
            raise LOGIC.PreconditionError("ClickHouse reports no broken detached part after the tear: not unclean")
        return broken, clickhouse

    def wait_ready(self, clickhouse: object) -> None:
        deadline = time.monotonic() + 120
        while True:
            try:
                clickhouse.query("SELECT 1")  # type: ignore[attr-defined]
                return
            except (OSError, RuntimeError):
                if time.monotonic() > deadline:
                    raise
                time.sleep(2)

    def worker_refusal(self, clickhouse_port: str) -> tuple[str | None, str | None]:
        """Start the worker on the unclean ClickHouse. A refusal is a start-up exit (ProcessExited): read its log."""
        log = self.live / "logs/worker.log"
        offset = log.stat().st_size if log.exists() else 0
        try:
            self.start("WORKER", clickhouse_port)
        except RuntimeError:
            return LOGIC.refusal_in_log(self.processes.log_since(log, offset))
        self.stop("WORKER")
        return None, None


# --- runners ---------------------------------------------------------------------------

def measure_archive_lag(session: Session) -> float | None:
    """Seconds from a commit to the archiving of its WAL segment, with NO forced switch: only archive_timeout
    (60 s) ships it. None when the archiver does not get there within ARCHIVE_LAG_WAIT_SECONDS."""
    pg = session.pg
    pg.sql("control-pg", DATABASE, f"INSERT INTO {CANARY_TABLE} (n) VALUES (0)")
    wanted = pg.sql("control-pg", DATABASE, "SELECT pg_walfile_name(pg_current_wal_insert_lsn())").strip()
    started = time.monotonic()
    while time.monotonic() - started <= ARCHIVE_LAG_WAIT_SECONDS:
        archived = pg.sql("control-pg", DATABASE,
                          "SELECT coalesce(last_archived_wal, '') FROM pg_stat_archiver").strip()
        if LOGIC.wal_reached(archived, wanted):
            return round(time.monotonic() - started, 1)
        time.sleep(2)
    return None


def run_pitr(session: Session) -> dict[str, object]:
    """control-plane-pitr.md Действия 2-3: archive lag without a forced switch, then restore to T into an
    isolated directory (WAL switch forced only so that the PITR itself can be read) and read the canary there."""
    pg = session.pg
    pg.sql("control-pg", DATABASE,
           f"CREATE TABLE {CANARY_TABLE} (n int, at timestamptz NOT NULL DEFAULT clock_timestamp())")
    try:
        lag = measure_archive_lag(session)
        for number in range(1, CANARY_ROWS + 1):
            pg.sql("control-pg", DATABASE, f"INSERT INTO {CANARY_TABLE} (n) VALUES ({number})")
            time.sleep(CANARY_INTERVAL_SECONDS)
        target = pg.sql("control-pg", DATABASE, f"SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', {ISO_UTC}) "
                        "|| '+00:00'").strip()
        time.sleep(1)
        pg.sql("control-pg", DATABASE, f"INSERT INTO {CANARY_TABLE} (n) VALUES ({AFTER_MARKER})")
        if problems := session.pgmod.wal_problems(pg):
            raise RuntimeError("; ".join(problems))
        row = restore_and_read(session, target)
        last, after = row.split("|")
        return {"target_at": target, "last_recovered_commit_at": last or None, "archive_lag_seconds": lag,
                "after_row_absent": after == "0"}
    finally:
        pg.sql("control-pg", DATABASE, f"DROP TABLE IF EXISTS {CANARY_TABLE}")


def restore_and_read(session: Session, target: str) -> str:
    pg = session.pg
    pg.exec("control-pg", "rm", "-rf", RESTORE_DIR)
    try:
        pg.pgbackrest("--repo=1", f"--set={session.full_label}", f"--pg1-path={RESTORE_DIR}", "--type=time",
                      f"--target={target.replace('T', ' ')}", "--target-action=promote", "restore")
        pg.exec("control-pg", "pg_ctl", "-D", RESTORE_DIR, "-w", "-t", "120", "-o",
                f"-p {RESTORE_PORT} -c archive_mode=off -c hot_standby=off -c listen_addresses=''", "start")
        return pg.exec("control-pg", "psql", "-X", "-At", "-p", str(RESTORE_PORT), "-d", DATABASE, "-F", "|", "-c",
                       f"SELECT to_char(max(at) FILTER (WHERE n BETWEEN 1 AND {AFTER_MARKER - 1}) AT TIME ZONE 'UTC', "
                       f"{ISO_UTC}) || '+00:00', count(*) FILTER (WHERE n = {AFTER_MARKER}) "
                       f"FROM {CANARY_TABLE}").strip()
    finally:
        pg.exec("control-pg", "sh", "-c", f"pg_ctl -D {RESTORE_DIR} -m fast stop >/dev/null 2>&1; rm -rf {RESTORE_DIR}")


def copy_with_history(session: Session, prefix: str, copy_id: str, stand_ch: object) -> object:
    """Events, 10 min of checkpoint history, the copy, more events; the workers stop. Returns the overlap checkpoint."""
    session.start("INGEST")
    session.start("WORKER")
    session.wait_for_proxy_route()
    session.send_events(EVENTS_BEFORE_COPY, prefix)
    session.wait_clickhouse(stand_ch, prefix)
    overlap = session.wait_overlap_checkpoint(stand_ch, prefix)
    session.wait_clickhouse(stand_ch, prefix)
    session.ch.backup_stand(session.writer, copy_id)
    session.send_events(EVENTS_AFTER_COPY, prefix)
    session.wait_clickhouse(stand_ch, prefix)
    session.stop("WORKER", "INGEST")
    return overlap


def run_replay(session: Session, scenario_id: str) -> dict[str, object]:
    """clickhouse-restore.md: copy, more events, load into a clean ClickHouse, worker replay, both phases.
    Scenario d tears the stand's ClickHouse first and checks the worker refuses to start on it."""
    ch, prefix = session.ch, LOGIC.event_prefix(scenario_id)
    copy_id, stand_ch = f"drill-{scenario_id}-{uuid.uuid4().hex[:8]}", session.ch.source()
    overlap = copy_with_history(session, prefix, copy_id, stand_ch)
    measured: dict[str, object] = {}
    if scenario_id == "d":
        measured["torn_parts"], stand_ch = session.tear_clickhouse_parts(stand_ch, overlap)
        code, reason = session.worker_refusal(str(stand_ch.port))
        measured |= {"refusal_code": code, "refusal_reason": reason}
    with ch.scratch(f"drill-{copy_id}") as (container, scratch):
        port = str(scratch.port)
        env = session.cli_environment(session.env, clickhouse_port=port)
        started_at = datetime.now(timezone.utc).isoformat()
        flags = ("--ch", copy_id, "--started-at", started_at)
        load = ("--load-target", container, "--load-port", port, "--load-network", ch.network,
                "--load-image", session.chmod_.IMAGE, "--load-secrets", str(session.reader))
        session.cli("restore", "run", "--step", "1", "--reason", "restore drill", env=env)
        measured["cursor_before"] = session.journal_cursor_seq()
        before = session.cli("restore", "run", "--step", "12", "--phase", "before-replay", *flags, *load, env=env)
        measured["cursor_after_rollback"] = session.journal_cursor_seq()
        session.start("WORKER", port)
        session.wait_clickhouse(scratch, prefix)
        session.stop("WORKER")
        after = session.cli("restore", "run", "--step", "12", "--phase", "after-replay", *flags, env=env)
        session.cli("restore", "run", "--step", "13", env=env)
        measured |= {"journal_ids": session.journal_ids(prefix),
                     "clickhouse_ids": session.clickhouse_ids(scratch, prefix),
                     "step12_documents": [LOGIC.last_json_with(before, "phase"), LOGIC.last_json_with(after, "phase")],
                     "started_at": started_at}
    return measured


def run_scenario(session: Session, scenario: object) -> dict[str, object]:
    started = datetime.now(timezone.utc)
    sid = scenario.id  # type: ignore[attr-defined]
    try:
        measured = run_pitr(session) if sid == "a" else run_replay(session, sid)
    except LOGIC.PreconditionError as error:
        return {"scenario": sid, "fields": {}, "manual": list(scenario.manual),  # type: ignore[attr-defined]
                "problems": [f"precondition: {error}"], "precondition": True}
    measured |= session.common_measures()
    rows = session.operator_events(started)
    moments = LOGIC.step_moments(rows)
    return {"scenario": sid, "fields": LOGIC.derived_fields(scenario, measured, moments),
            "problems": LOGIC.scenario_problems(scenario, measured, moments, rows),
            "manual": list(scenario.manual)}  # type: ignore[attr-defined]
