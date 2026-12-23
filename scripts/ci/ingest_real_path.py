#!/usr/bin/env python3
"""2-26: the real `ingest` binary on real databases.

Adds a disposable control-plane PostgreSQL (postgres:18.6-bookworm, the
migrations of migrations/postgres applied in order) to the two-node journal
fixture of journal_e3.py and runs the registered `real_path` tests of
metrilark-ingest: the binary starts under `cp_ingest`, `ingest_writer` and
`budget_sampler`, and every assertion follows a request to `journal.event`.
Nothing but the binary's own sampler writes the budget snapshot (2-30). The
exact test list and `N passed; 0 failed; 0 ignored; 0 filtered` are required;
nothing is skipped.
Standalone it owns the journal fixture too; journal_e3.run_tests calls it on
the fixture it already has. The control container is always removed.
"""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DATABASE = "metrilark_real"
EXPECTED_TESTS = frozenset({
    "backend_event_is_stored_once_then_duplicate_then_conflict",
    "clients_behind_the_trusted_proxy_get_their_own_visitor_ids",
    "control_read::cold_record_load_fits_min_read_on_the_real_control_plane",
    "control_read::paired_cold_and_hot_http_reads_are_diagnostic",
    "deleted_property_key_never_reaches_the_journal",
    "durability::exhausted_real_writer_pool_is_transient_503_and_recovers",
    "durability::killed_ingest_in_sync_rep_has_no_ack_and_retries_as_duplicate",
    "epoch::changed_epoch_stops_runtime_with_invariant_failure",
    "forwarded_address_of_an_untrusted_peer_is_ignored",
    "paused_environment_answers_429_and_writes_nothing",
    "project_in_deletion_answers_410_for_both_keys",
    "public_purchase_stays_public_and_revoked_backend_key_stops_within_ttl",
    "quota_rows::the_binary_publishes_twelve_quota_rows_for_the_tenant_window",
    "quota_mirror::binary_mirror_splits_over_2500_states_then_confirmed_snapshot_sends_empty_heartbeat",
    "quota_mirror::binary_mirror_counter_regression_isolated_from_other_organizations",
    "quota_anomaly::actual_hourly_detector_reports_each_cp_anomaly_once_after_retry",
    "quota_admission::own_commit_stops_public_before_sampler_publish_and_trusted_duplicate_survives",
    "quota_admission::disconnect_before_commit_has_no_usage_then_retry_is_accepted_once_and_duplicate",
    "quota_seed::actual_cp_ingest_quota_seed_uses_a_local_timeout_and_one_snapshot",
    "same_event_id_is_independent_across_environments_and_source_classes",
    "sampler::a_refused_sampler_session_leaves_ingestion_answering_and_recovers",
    "sampler::a_sampler_that_cannot_log_in_keeps_trying_and_recovers",
    "sampler::the_binary_alone_keeps_the_budget_snapshot_fresh",
    "startup::logged_salt_storage_refuses_before_binding",
    "startup::mismatched_epoch_refuses_before_binding",
    "startup::no_active_meta_refuses_before_binding",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingest", "--features", "test-hooks", "--test", "real_path"]
PLAN_DECODE_TEST = "pg_control::tests::plans::malformed_plan_rows_keep_their_http_refusal_reason"


def sibling(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(name, module)
    spec.loader.exec_module(module)
    return module


def control_plane() -> Any:
    """Owned PostgreSQL with every control-plane migration, as in auth_ci.py."""
    cluster = sibling("cp_postgres").Postgres()
    cluster.__enter__()
    try:
        cluster.run(f"CREATE DATABASE {DATABASE}")
        for migration in sorted((ROOT / "migrations/postgres").glob("*.up.sql")):
            subprocess.run(cluster.command(database=DATABASE) + ["-1"], input=migration.read_text(), text=True,
                           check=True, capture_output=True, timeout=120)
    except BaseException:
        cluster.close()
        raise
    return cluster


def environment(journal_port: int, journal_database: str, control_port: int) -> dict[str, str]:
    journal = f"postgres://{{}}@127.0.0.1:{journal_port}/{journal_database}"
    return {**os.environ, "SQLX_OFFLINE": "true", "METRILARK_REAL_JOURNAL_URL": journal.format("postgres"),
            "METRILARK_REAL_CONTROL_URL": f"postgres://postgres@127.0.0.1:{control_port}/{DATABASE}"}


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"ingest-real-path: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def parse_summary(output: str) -> tuple[int, int, int, int] | None:
    """(passed, failed, ignored, filtered) of the single test binary."""
    found = re.findall(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out", output, re.M)
    if len(found) != 1:
        return None
    return tuple(int(value) for value in found[0])  # type: ignore[return-value]


def run_tests(nodes: Any, journal_database: str) -> int:
    """`nodes`: the migrated TwoNode of journal_e3.py (port, standby)."""
    cluster = control_plane()
    try:
        env = environment(nodes.port, journal_database, cluster.port)
        plan = subprocess.run(
            ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--lib", PLAN_DECODE_TEST,
             "--", "--exact", "--ignored", "--nocapture"],
            cwd=ROOT, env=env, text=True, capture_output=True, timeout=1800,
        )
        sys.stdout.write(plan.stdout[-12000:])
        sys.stderr.write(plan.stderr[-4000:])
        plan_summary = parse_summary(plan.stdout)
        if (plan.returncode or plan_summary is None or plan_summary[:3] != (1, 0, 0)
                or f"test {PLAN_DECODE_TEST} ... ok" not in plan.stdout):
            raise RuntimeError(f"ingest-real-path: plan decode test failed or incomplete: exit={plan.returncode} summary={plan_summary}")
        names = selected_tests(env)
        result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=env, text=True,
                                capture_output=True, timeout=1800)
        sys.stdout.write(result.stdout[-12000:])
        sys.stderr.write(result.stderr[-4000:])
        summary = parse_summary(result.stdout)
        if result.returncode or summary != (len(names), 0, 0, 0):
            raise RuntimeError(f"ingest-real-path: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    finally:
        cluster.close()
    print(f"ingest-real-path: real ingest binary on control-pg + two-node journal, {summary[0]}/{len(names)} PASS", flush=True)
    return summary[0]


def keep_for_debugging() -> int:
    """Local debugging only: leave both fixtures up and print their environment."""
    e3 = sibling("journal_e3")
    nodes = e3.TwoNode().__enter__()
    try:
        e3.migrate(nodes)
        cluster = control_plane()
    except BaseException:
        nodes.close()
        raise
    env = environment(nodes.port, e3.DATABASE, cluster.port)
    exports = " ".join(f"{key}={env[key]}" for key in ("METRILARK_REAL_JOURNAL_URL", "METRILARK_REAL_CONTROL_URL"))
    print(f"export {exports}  # cleanup: docker rm -f -v {cluster.name} {nodes.standby} {nodes.primary}; "
          f"docker network rm {nodes.network}", flush=True)
    return 0


def main() -> int:
    e3 = sibling("journal_e3")
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT,
                   env={**os.environ, "SQLX_OFFLINE": "true"}, check=True)
    if sys.argv[1:] == ["--keep"]:
        return keep_for_debugging()
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        return run_tests(nodes, e3.DATABASE)


if __name__ == "__main__":
    if sys.argv[1:] not in ([], ["--keep"]):
        raise SystemExit("usage: ingest_real_path.py [--keep]")
    result = main()
    raise SystemExit(0 if result == len(EXPECTED_TESTS) or (result == 0 and sys.argv[1:] == ["--keep"]) else 1)
