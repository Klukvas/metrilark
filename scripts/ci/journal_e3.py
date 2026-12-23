#!/usr/bin/env python3
"""2-01 S3 E3: isolated two-node journal fixture and the registered Rust E3 tests.

Owns two disposable postgres:18.6-bookworm containers (primary + synchronous
physical standby over a streaming slot) on a private network, applies the
journal migrations with `metrilark migrate-journal`, bootstraps e1 with the
product `journal.bootstrap_dataset()`, creates fixture leaves as journal_maint
(product leaves are S5) and runs the `journal_e3` integration tests. The exact
test list and a non-zero pass count with no ignored/filtered tests are checked;
nothing is skipped. Containers and the network are always removed.
"""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
import time
import uuid
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
IMAGE = "postgres:18.6-bookworm"
DATABASE = "journal_e3"
SLOT = "journal_standby"
EXPECTED_TESTS = frozenset({
    "acl::ingest_login_column_insert_without_seq_txid",
    "acl::ingest_login_denies_every_forbidden_write_and_read",
    "acl::ingest_session_settings_and_other_roles_local",
    "acl::lock_keys_refuses_non_read_committed_and_invalid_input",
    "barrier::barrier_timeout_and_null_standby_lsn_close_the_response",
    "barrier::no_insert_response_waits_for_standby_flush_barrier",
    "deadlines::ack_deadline_with_stopped_standby_discards_late_commit_not_acked",
    "deadlines::begin_deadline_two_seconds_from_body",
    "deadlines::local_statement_timeout_five_then_zero_before_commit",
    "deadlines::transaction_eight_seconds_role_and_engine_guard",
    "discard::dropped_future_discards_connection_without_pool_reuse",
    "discard::eof_before_and_during_commit_is_unavailable_and_discarded",
    "discard::no_cancel_request_is_ever_sent",
    "discard::process_kill_after_commit_keeps_exactly_one_record",
    "epoch::the_writer_refuses_a_foreign_epoch_and_writes_for_its_own",
    "metrics::cleaner_mismatch_is_counted_only_after_the_ack",
    "partitions::missing_keytable_partition_is_partition_missing",
    "payload::missing_partition_and_foreign_origin_refused",
    "payload::payload_format_1_record_roundtrips_exact_columns",
    "product::product_writer_decides_on_the_business_window_edges",
    "product::product_writer_decides_on_the_event_window_edges",
    "product::product_writer_stores_the_record_and_its_keys_column_by_column",
    "races::concurrent_same_key_inserts_exactly_once",
    "races::lock_keys_samples_received_at_before_waiting",
    "races::lock_timeout_two_seconds_is_race_retry_after_one",
    "races::repeat_duplicate_and_conflict_insert_if_absent",
    "refusals::known_refusals_roll_back_and_reuse_the_connection",
    "refusals::session_invariant_refusal_closes_the_connection",
    "stats::analyze_keeps_sensitive_statistics_empty",
    "windows::business_kid_b_matches_stored_kid_a",
    "windows::business_window_microsecond_bounds_fresh_snapshot",
    "windows::event_window_microsecond_bounds_fresh_snapshot",
    "windows::lookup_groups_environments_without_cartesian_or_kid_predicate",
})
# Same closed logging as the CP harness and ADR-0001 §12; resources of T18a.
SERVER_SETTINGS = ("log_parameter_max_length=0", "log_parameter_max_length_on_error=0", "log_error_verbosity=terse",
                   "log_statement=none", "log_min_duration_statement=-1", "max_connections=60",
                   "max_locks_per_transaction=1024", "max_prepared_transactions=0", "hot_standby_feedback=off",
                   "wal_level=replica", "max_wal_senders=4", "max_replication_slots=4", "archive_mode=off",
                   "max_slot_wal_keep_size=4GB")
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e3"]
# Read by crates/ingestion/tests/journal_e3/adapter.rs (also used by E4).
ADAPTER_RERUN = "METRILARK_JOURNAL_ADAPTER"
# Fixture leaves: hourly UTC like the product (S5); keys cover W=168 h + 3 h.
LEAVES = """DO $leaves$
DECLARE
  base timestamptz := date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC';
  h timestamptz;
  suffix text;
BEGIN
  FOR h IN SELECT generate_series(base - interval '171 hours', base + interval '4 hours', interval '1 hour') LOOP
    suffix := to_char(h AT TIME ZONE 'UTC', 'YYYYMMDDHH24');
    EXECUTE format('CREATE TABLE journal.%I PARTITION OF journal.dedup_event_key FOR VALUES FROM (%L) TO (%L)', 'e3_dek_' || suffix, h, h + interval '1 hour');
    EXECUTE format('CREATE TABLE journal.%I PARTITION OF journal.dedup_business_key FOR VALUES FROM (%L) TO (%L)', 'e3_dbk_' || suffix, h, h + interval '1 hour');
    IF h >= base - interval '3 hours' THEN
      EXECUTE format('CREATE TABLE journal.%I PARTITION OF journal.event FOR VALUES FROM (%L) TO (%L)', 'e3_event_' || suffix, h, h + interval '1 hour');
    END IF;
  END LOOP;
END
$leaves$;
DO $owners$
DECLARE leaf record;
BEGIN
  FOR leaf IN SELECT c.relname, a.attname FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
      JOIN pg_attribute a ON a.attrelid = c.oid
      WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind = 'r' AND a.attnum > 0 AND NOT a.attisdropped
        AND a.atttypid IN ('text'::regtype, 'bytea'::regtype) LOOP
    EXECUTE format('ALTER TABLE journal.%I ALTER COLUMN %I SET STATISTICS 0', leaf.relname, leaf.attname);
  END LOOP;
  FOR leaf IN SELECT c.relname FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
      WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind = 'r' LOOP
    EXECUTE format('ALTER TABLE journal.%I OWNER TO journal_maint', leaf.relname);
  END LOOP;
END
$owners$;
SELECT count(*) FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
  WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind = 'r' AND pg_get_userbyid(c.relowner) = 'journal_maint';
"""


def docker(*args: str, check: bool = True, timeout: int = 120) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(["docker", *args], text=True, capture_output=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr.strip()[:400]}")
    return result


class TwoNode:
    """Primary + synchronous physical standby; removed on exit in every case."""

    def __init__(self) -> None:
        suffix = uuid.uuid4().hex[:12]
        self.network = f"metrilark-journal-e3-{suffix}"
        self.primary = f"{self.network}-primary"
        self.standby = f"{self.network}-standby"
        self.port = 0

    def __enter__(self) -> TwoNode:
        try:
            docker("network", "create", self.network)
            self.start_primary()
            self.start_standby()
            self.enable_sync()
        except BaseException:
            self.close()
            raise
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        for name in (self.standby, self.primary):
            docker("rm", "-f", "-v", name, check=False)
        docker("network", "rm", self.network, check=False)

    def psql(self, sql: str, database: str = DATABASE) -> str:
        result = subprocess.run(["docker", "exec", "-i", self.primary, "psql", "-X", "-q", "-h", "127.0.0.1", "-U", "postgres",
                                 "-d", database, "-v", "ON_ERROR_STOP=1", "-A", "-t"],
                                input=sql, text=True, capture_output=True, timeout=120)
        if result.returncode:
            raise RuntimeError(f"fixture SQL failed: {result.stderr.strip()[:600]}")
        return result.stdout.strip()

    def start_primary(self) -> None:
        settings = [item for setting in SERVER_SETTINGS for item in ("-c", setting)]
        docker("run", "-d", "--name", self.primary, "--network", self.network, "--network-alias", "journal-primary",
               "--cpus", "1", "--memory", "1g", "-p", "127.0.0.1::5432", "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
               "-e", f"POSTGRES_DB={DATABASE}", IMAGE, *settings)
        wait(lambda: docker("exec", self.primary, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", check=False).returncode == 0,
             "primary ready")
        published = docker("port", self.primary, "5432").stdout.strip().splitlines()[0]
        self.port = int(published.rsplit(":", 1)[1])
        docker("exec", self.primary, "bash", "-c", "echo 'host replication postgres all trust' >> \"$PGDATA/pg_hba.conf\"")
        self.psql(f"SELECT pg_reload_conf(); SELECT pg_create_physical_replication_slot('{SLOT}')", "postgres")

    def start_standby(self) -> None:
        settings = " ".join(f"-c {setting}" for setting in SERVER_SETTINGS if not setting.startswith("archive_mode"))
        script = (
            'set -e; if [ ! -s "$PGDATA/PG_VERSION" ]; then '
            f'pg_basebackup -h journal-primary -U postgres -D "$PGDATA" -X stream -S {SLOT} -R -c fast; '
            'chmod 700 "$PGDATA"; '
            f"echo \"primary_conninfo = 'host=journal-primary port=5432 user=postgres application_name={SLOT}'\" "
            '>> "$PGDATA/postgresql.auto.conf"; fi; '
            f'exec postgres -D "$PGDATA" -c hot_standby=on {settings}'
        )
        # Published on loopback for E4 (journal-guard on the standby node).
        docker("run", "-d", "--name", self.standby, "--network", self.network, "--cpus", "1", "--memory", "512m",
               "-p", "127.0.0.1::5432", "--user", "postgres", "--entrypoint", "bash", IMAGE, "-c", script)

    def enable_sync(self) -> None:
        wait(lambda: self.psql("SELECT count(*) FROM pg_stat_replication WHERE application_name = 'journal_standby' AND state = 'streaming'", "postgres") == "1",
             "standby streaming")
        self.psql("ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'; SELECT pg_reload_conf()", "postgres")
        wait(lambda: self.psql("SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'sync' AND state = 'streaming'", "postgres") == "1",
             "standby synchronous")


def wait(predicate, label: str, seconds: float = 90) -> None:
    deadline = time.monotonic() + seconds
    while True:
        try:
            if predicate():
                return
        except (RuntimeError, subprocess.TimeoutExpired):
            pass
        if time.monotonic() > deadline:
            raise RuntimeError(f"journal-e3 fixture: {label} timed out")
        time.sleep(0.3)


def migrate(nodes: TwoNode) -> None:
    env = {**os.environ, **{f"METRILARK__JOURNAL_MIGRATION_DB__{key}": value for key, value in {
        "HOST": "127.0.0.1", "PORT": str(nodes.port), "USER": "postgres", "DATABASE": DATABASE,
        "PASSWORD": "throwaway-ci", "MAX_CONNECTIONS": "2"}.items()}}
    result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate-journal"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=120)
    if (result.returncode, result.stdout) != (0, "journal migrations applied\n"):
        # Server log lines carry SQLSTATE/messages only (closed logging, no parameters).
        sys.stderr.write(docker("logs", "--tail", "20", nodes.primary, check=False).stderr[-3000:])
        raise RuntimeError(f"journal-e3: migrate-journal failed: {result.stderr.strip()}")
    applied = nodes.psql("SELECT count(*) FROM _sqlx_migrations WHERE success")
    expected = len(list((ROOT / "migrations/journal").glob("*.up.sql")))
    assert applied == str(expected), (applied, expected)
    ids = nodes.psql("SELECT dataset_id FROM journal.bootstrap_dataset()")
    assert re.fullmatch(r"[0-9a-f-]{36}", ids), ids
    leaves = int(nodes.psql(LEAVES).splitlines()[-1])
    assert leaves == 2 * 176 + 8, leaves
    print(f"journal-e3-fixture: primary+sync standby, {expected} migrations via metrilark migrate-journal, "
          f"bootstrap e1, {leaves} journal_maint leaves with stats 0", flush=True)


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"journal-e3: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def run_tests(nodes: TwoNode) -> int:
    # 3-02 S1: worker_reader EXECUTE standby_flush_lsn on this fixture (К-2).
    # Runs before the Rust suite so a red LSN ends early; the standby is
    # restarted inside the probe for the ingest barrier tests that follow.
    worker = sibling_worker()
    lsn = worker.worker_lsn(nodes, database=DATABASE)
    print(f"journal-e3: worker_reader standby_flush_lsn={lsn} (NULL when standby stopped) PASS", flush=True)
    base = f"postgres://{{}}@127.0.0.1:{nodes.port}/{DATABASE}"
    env = {**os.environ, "SQLX_OFFLINE": "true", "METRILARK_E3_ADMIN_URL": base.format("postgres"),
           "METRILARK_E3_INGEST_URL": base.format("ingest_writer"), "METRILARK_E3_STANDBY_CONTAINER": nodes.standby}
    names = selected_tests(env)
    result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=1800)
    sys.stdout.write(result.stdout[-12000:])
    sys.stderr.write(result.stderr[-4000:])
    summary = parse_summary(result.stdout)
    if result.returncode or summary != (len(names), 0, 0, 0):
        raise RuntimeError(f"journal-e3: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    # The same scenarios again, every fixture write through the product
    # PgJournalWriter (support::adapter) instead of the reference resolver.
    adapter_env = {**env, ADAPTER_RERUN: "1"}
    adapter = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=adapter_env, text=True,
                             capture_output=True, timeout=1800)
    sys.stdout.write(adapter.stdout[-4000:])
    sys.stderr.write(adapter.stderr[-2000:])
    adapter_summary = parse_summary(adapter.stdout)
    if adapter.returncode or adapter_summary != (len(names), 0, 0, 0):
        raise RuntimeError(
            "journal-e3: rerun through PgJournalWriter failed: "
            f"exit={adapter.returncode} summary={adapter_summary}"
        )
    print(f"journal-e3: rerun through PgJournalWriter, {adapter_summary[0]}/{len(names)} PASS", flush=True)
    # 2-26: the real ingest binary on this journal plus a control-plane PostgreSQL.
    real_path().run_tests(nodes, DATABASE)
    return summary[0]


def real_path() -> ModuleType:
    """scripts/ci/ingest_real_path.py, loaded on use (it loads this module standalone)."""
    spec = importlib.util.spec_from_file_location("ingest_real_path", Path(__file__).with_name("ingest_real_path.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sibling_worker() -> ModuleType:
    """scripts/ci/journal_worker.py — worker_reader LSN / ACL helpers for E1."""
    spec = importlib.util.spec_from_file_location("journal_worker", Path(__file__).with_name("journal_worker.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def parse_summary(output: str) -> tuple[int, int, int, int] | None:
    """(passed, failed, ignored, filtered) of the single test binary."""
    found = re.findall(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out", output, re.M)
    if len(found) != 1:
        return None
    return tuple(int(value) for value in found[0])  # type: ignore[return-value]


def keep_for_debugging() -> int:
    """Local debugging only: leave the migrated fixture up and print its environment.

    The caller removes the two containers and the network afterwards; CI never passes --keep.
    """
    nodes = TwoNode().__enter__()
    try:
        migrate(nodes)
    except BaseException:
        nodes.close()
        raise
    base = f"postgres://{{}}@127.0.0.1:{nodes.port}/{DATABASE}"
    print(f"export METRILARK_E3_ADMIN_URL={base.format('postgres')} METRILARK_E3_INGEST_URL={base.format('ingest_writer')} "
          f"METRILARK_E3_STANDBY_CONTAINER={nodes.standby}  # cleanup: docker rm -f -v {nodes.standby} {nodes.primary}; "
          f"docker network rm {nodes.network}", flush=True)
    return 0


def main() -> int:
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT,
                   env={**os.environ, "SQLX_OFFLINE": "true"}, check=True)
    if sys.argv[1:] == ["--keep"]:
        return keep_for_debugging()
    with TwoNode() as nodes:
        migrate(nodes)
        passed = run_tests(nodes)
    print(f"journal-e3: two-node PG18.6 primary + synchronous standby, {passed}/{len(EXPECTED_TESTS)} E3 tests PASS", flush=True)
    return passed


if __name__ == "__main__":
    if sys.argv[1:] not in ([], ["--keep"]):
        raise SystemExit("usage: journal_e3.py [--keep]")
    result = main()
    raise SystemExit(0 if result == len(EXPECTED_TESTS) or (result == 0 and sys.argv[1:] == ["--keep"]) else 1)
