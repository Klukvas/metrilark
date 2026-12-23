#!/usr/bin/env python3
"""2-01 S5 E5: key partition lifecycle and product readback on two PG 18.6 nodes.

Owns its own disposable primary + synchronous physical standby
(postgres:18.6-bookworm, database journal_e5; E3 fixture leaves would be
foreign leaves here). The fixed native actor `metrilark-journal-readback` is
built for Linux in the pinned rust image (offline, --locked, release, no
features; cache only in the cargo volume of this worktree, `cache_volume`),
copied into both containers and run there under the PGDATA owner
(`postgres`), with the registered node configuration and a 0700 receipts
directory (on the standby a 1 MiB tmpfs: the no-space control). The registered
`journal_e5` tests run with an exact list and `N passed; 0 failed; 0 ignored;
0 filtered`. Containers and the network are always removed; the cache volume
of this worktree stays (`--drop-cache` removes that one volume).
"""
from __future__ import annotations

import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]


def root_tag(root: str | Path | None = None) -> str:
    """Short stable digest of an absolute worktree root: one root, one tag, every run."""
    return hashlib.blake2s(os.fsencode(str(ROOT if root is None else root)), digest_size=6).hexdigest()


def cache_volume(step: str, root: str | Path | None = None) -> str:
    """Cargo cache volume of one build step in one worktree.

    Worktrees share no cache here. Cargo decides by mtime, so a volume shared
    with another worktree hides this branch's sources behind the other's newer
    build of the same crate: a false red, or a false green on foreign code.
    The older untagged volumes of every worktree are never named again.
    """
    return f"metrilark-journal-{step}-cargo-{root_tag(root)}"


IMAGE = "postgres:18.6-bookworm"
# Same toolchain as rust-toolchain.toml (1.99.1), pinned by tag and digest.
RUST_IMAGE = "rust:1.99.1-slim-bookworm@sha256:f2c004e3d2d8b547e8cf7ffbc29205385f4e71d23e53e4e383065db5e9f822cd"
CACHE_STEP = "e5"
CACHE_VOLUME = cache_volume(CACHE_STEP)
OUT_DIR = ROOT / "target/journal-e5"
ACTOR_NAME = "metrilark-journal-readback"
ACTOR_PATH = "/usr/local/libexec/metrilark/" + ACTOR_NAME
CONFIG_PATH = "/etc/metrilark/journal-readback.conf"
PGDATA = "/var/lib/postgresql/18/docker"
PRIMARY_RECEIPTS = "/var/lib/postgresql/metrilark-readback"
STANDBY_RECEIPTS = "/var/lib/metrilark-readback"
DATABASE = "journal_e5"
SLOT = "journal_standby"
# Read only by a test-hooks build: the release actor must carry neither.
HOOK_MARKERS = (b"METRILARK_TEST_READBACK_CONFIG", b"METRILARK_TEST_LIFECYCLE_SCALE_PERMILLE")
MIN_FREE_GIB = 10
EXPECTED_TESTS = frozenset({
    "budget::interrupted_detach_finalizes_without_a_new_lease",
    "budget::restart_keeps_manifest_operation_and_deadlines",
    "budget::retries_back_off_only_inside_the_original_budget",
    "budget::round_over_budget_is_incident_never_success",
    "canary::canary_absent_from_data_dir_wal_tail_recorded",
    "crash::crash_before_drop_commit_redoes_drop_with_the_same_manifest",
    "crash::unknown_drop_commit_uses_catalog_and_post_recovery_fence",
    "detach_forward::forward_leaves_beside_a_detached_leaf",
    "detach_forward::forward_leaves_beside_a_pending_leaf",
    "drain::eof_ack_and_client_timeout_are_not_a_drain_proof",
    "drain::reader_before_the_threshold_is_not_drained",
    "drain::reader_younger_than_the_guard_never_blocks_the_round",
    "incident::empty_or_incomplete_inventory_is_incident",
    "incident::orphan_nonzero_file_is_incident",
    "incident::pause_never_drops_and_keeps_deadlines",
    "incident::unlink_warning_is_incident",
    "kid::retired_kid_cut_proven_by_rows_and_inflight_bound",
    "kid::unknown_or_late_kid_cut_closes",
    "negatives::dotdot_symlink_and_foreign_tablespace_fail",
    "negatives::foreign_node_or_operation_fails",
    "negatives::missing_index_fork_or_segment_fails",
    "negatives::primary_tombstone_with_blocks_fails",
    "negatives::receipt_create_once_and_unwritable_by_other_uid",
    "negatives::substituted_operation_digest_or_path_fails",
    "partitions::foreign_or_misaligned_leaf_is_incident_and_untouched",
    "partitions::margin_below_forty_eight_hours_is_signalled_and_restored",
    "partitions::new_leaf_statistics_zero_before_data_and_analyze_keeps_none",
    "partitions::precreation_creates_seventy_two_hourly_utc_leaves_without_default",
    "pass_guards::deactivated_journal_mid_pass_creates_no_forward_leaves",
    "pass_guards::lost_lead_mid_pass_creates_no_forward_leaves",
    "pass_guards::regained_lead_rereads_the_rounds_of_the_other_leader",
    "pass_guards::unnoticed_change_of_leader_rereads_the_rounds",
    "pass_start_due::a_pair_maturing_mid_pass_holds_forward_work_and_confirmations",
    "readback::catalog_empty_and_primary_tombstone_or_enoent_after_commit",
    "readback::inventory_nonempty_with_main_bytes_before_drop",
    "readback::retro_business_leaf_is_empty_and_paired",
    "readback::standby_enoent_after_replay_of_the_fence",
    "rights::ingest_writer_reaches_journal_part_leaves_only_through_the_parent",
    "rights::maint_login_has_exactly_readback_execute_and_leaf_ddl",
    "rounds::both_due_leaves_complete_in_one_round_with_measured_budgets",
    "rounds::live_leaf_and_detached_without_drop_fail_the_readback",
    "rounds::round_completes_beside_a_detached_cleanup_leaf",
    "rounds::sql_and_native_are_independent_witnesses",
    "round_error::queue_drives_on_after_a_round_error_past_its_drop",
    "round_error::restart_completes_a_round_stopped_before_complete",
    "round_error::restart_finds_a_standby_wait_older_than_the_lookback",
    "round_error::restart_never_reports_a_recorded_incident_again",
    "round_error::restart_reports_a_new_reason_of_a_recorded_incident",
    "round_error::round_error_holds_forward_and_confirmations_for_an_untaken_pair",
    "round_error::silent_primary_ends_the_pass_at_the_client_limit",
    "schedule::forward_leaves_survive_a_round_error",
    "schedule::forward_work_is_bounded_and_runs_after_the_due_round",
    "schedule::queue_and_old_round_dispatch_within_one_minute",
    "schedule::round_error_keeps_confirmations_and_the_margin_signal",
    "schedule::round_failing_after_drop_resumes_in_the_next_pass",
    "standby::no_space_for_proofs_closes",
    "standby::standby_lag_is_incident_with_the_original_deadline",
    "standby::unreachable_standby_is_incident_and_proofs_kept",
    "standby_wait::forward_error_keeps_standby_confirmations",
    "standby_wait::frozen_standby_waits_never_delay_a_new_due_pair",
    "standby_wait::lagging_standby_keeps_forward_leaves",
    "standby_wait::one_failing_confirmation_never_holds_the_others",
    "standby_wait::restart_keeps_forward_leaves_beside_a_standby_wait",
    "standby_wait::returned_standby_confirms_the_waiting_rounds",
    "standby_wait::unreachable_standby_keeps_forward_leaves",
    "watch::checkpoint_is_only_observed",
    "yield_to_due::actor_step_yields_to_a_near_due_pair",
    "yield_to_due::confirmation_is_not_admitted_before_a_near_due_pair",
    "yield_to_due::witness_step_yields_to_a_near_due_pair",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e5"]


def e3_module() -> Any:
    spec = importlib.util.spec_from_file_location("journal_e3", Path(__file__).with_name("journal_e3.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault("journal_e3", module)
    spec.loader.exec_module(module)
    return module


e3 = e3_module()


def docker(*args: str, check: bool = True, timeout: int = 120, input_text: str | None = None) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(["docker", *args], text=True, capture_output=True, timeout=timeout, input=input_text)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr.strip()[:400]}")
    return result


def check_free_space() -> None:
    free = shutil.disk_usage("/").free / 2**30
    if free < MIN_FREE_GIB:
        raise RuntimeError(f"journal-e5: only {free:.1f} GiB free, the actor build needs {MIN_FREE_GIB} GiB")


def check_markers(binary: bytes) -> None:
    """The release actor carries no test-hooks override (G-26)."""
    for marker in HOOK_MARKERS:
        if marker in binary:
            raise RuntimeError(f"journal-e5: the release actor carries the test hook {marker.decode()}")


def build_argv(name: str, registry: Path, out: Path) -> list[str]:
    """docker argv of the actor build: /target is the cache volume of this worktree."""
    return ["run", "--rm", "--name", name, "-v", f"{ROOT}:/src:ro", "-v", f"{registry}:/usr/local/cargo/registry:ro",
            "-v", f"{CACHE_VOLUME}:/target", "-v", f"{out}:/out", "-e", "CARGO_TARGET_DIR=/target", "-e", "SQLX_OFFLINE=true",
            "-e", "RUSTUP_TOOLCHAIN=1.99.1", "-e", "CARGO_NET_OFFLINE=true", "-e", "CARGO_BUILD_JOBS=4", "-w", "/src", RUST_IMAGE,
            "sh", "-c", f"cargo build --locked --offline --release -p metrilark-ingestion --bin {ACTOR_NAME} && cp /target/release/{ACTOR_NAME} /out/"]


def build_actor() -> Path:
    """Linux actor from the pinned rust image: offline, --locked, release, no features."""
    check_free_space()
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    # Every platform's crates of Cargo.lock into the host registry, read-only for the build.
    subprocess.run(["cargo", "fetch", "--locked"], cwd=ROOT, env=env, check=True)
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    out = OUT_DIR / "out"
    out.mkdir(parents=True, exist_ok=True)
    name = f"metrilark-journal-e5-build-{uuid.uuid4().hex[:12]}"
    docker(*build_argv(name, registry, out), timeout=1800)
    binary = out / ACTOR_NAME
    check_markers(binary.read_bytes())
    print(f"journal-e5-build: {ACTOR_NAME} (linux, release, no features) from {RUST_IMAGE.split('@')[0]}, "
          f"cache volume {CACHE_VOLUME} of {ROOT}", flush=True)
    return binary


class E5Nodes:
    """Primary + synchronous physical standby of E5; removed on exit in every case."""

    def __init__(self) -> None:
        suffix = uuid.uuid4().hex[:12]
        self.network = f"metrilark-journal-e5-{suffix}"
        self.primary = f"{self.network}-primary"
        self.standby = f"{self.network}-standby"
        self.port = 0
        self.standby_port = 0

    def __enter__(self) -> E5Nodes:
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
            docker("unpause", name, check=False)
            docker("rm", "-f", "-v", name, check=False)
        docker("network", "rm", self.network, check=False)

    def psql(self, sql: str, database: str = DATABASE, container: str | None = None) -> str:
        result = subprocess.run(["docker", "exec", "-i", container or self.primary, "psql", "-X", "-q", "-h", "127.0.0.1", "-U", "postgres",
                                 "-d", database, "-v", "ON_ERROR_STOP=1", "-A", "-t"],
                                input=sql, text=True, capture_output=True, timeout=120)
        if result.returncode:
            raise RuntimeError(f"fixture SQL failed: {result.stderr.strip()[:600]}")
        return result.stdout.strip()

    def start_primary(self) -> None:
        settings = [item for setting in e3.SERVER_SETTINGS for item in ("-c", setting)]
        docker("run", "-d", "--name", self.primary, "--network", self.network, "--network-alias", "journal-primary",
               "--cpus", "1", "--memory", "1g", "-p", "127.0.0.1::5432", "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
               "-e", f"POSTGRES_DB={DATABASE}", IMAGE, *settings)
        e3.wait(lambda: docker("exec", self.primary, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", check=False).returncode == 0,
                "primary ready")
        self.port = int(docker("port", self.primary, "5432").stdout.strip().splitlines()[0].rsplit(":", 1)[1])
        docker("exec", self.primary, "bash", "-c", "echo 'host replication postgres all trust' >> \"$PGDATA/pg_hba.conf\"")
        self.psql(f"SELECT pg_reload_conf(); SELECT pg_create_physical_replication_slot('{SLOT}')", "postgres")

    def start_standby(self) -> None:
        settings = " ".join(f"-c {setting}" for setting in e3.SERVER_SETTINGS if not setting.startswith("archive_mode"))
        script = (
            'set -e; if [ ! -s "$PGDATA/PG_VERSION" ]; then '
            f'pg_basebackup -h journal-primary -U postgres -D "$PGDATA" -X stream -S {SLOT} -R -c fast; '
            'chmod 700 "$PGDATA"; '
            f"echo \"primary_conninfo = 'host=journal-primary port=5432 user=postgres application_name={SLOT}'\" "
            '>> "$PGDATA/postgresql.auto.conf"; fi; '
            f'exec postgres -D "$PGDATA" -c hot_standby=on {settings}'
        )
        # Receipts of the standby on a 1 MiB tmpfs of the PGDATA owner: the no-space control.
        docker("run", "-d", "--name", self.standby, "--network", self.network, "--cpus", "1", "--memory", "512m",
               "-p", "127.0.0.1::5432", "--tmpfs", f"{STANDBY_RECEIPTS}:size=1m,uid=999,gid=999,mode=0700",
               "--user", "postgres", "--entrypoint", "bash", IMAGE, "-c", script)

    def enable_sync(self) -> None:
        e3.wait(lambda: self.psql("SELECT count(*) FROM pg_stat_replication WHERE application_name = 'journal_standby' AND state = 'streaming'", "postgres") == "1",
                "standby streaming")
        self.psql("ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'; SELECT pg_reload_conf()", "postgres")
        e3.wait(lambda: self.psql("SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'sync' AND state = 'streaming'", "postgres") == "1",
                "standby synchronous")
        self.standby_port = int(docker("port", self.standby, "5432").stdout.strip().splitlines()[0].rsplit(":", 1)[1])


def migrate(nodes: E5Nodes) -> str:
    env = {**os.environ, **{f"METRILARK__JOURNAL_MIGRATION_DB__{key}": value for key, value in {
        "HOST": "127.0.0.1", "PORT": str(nodes.port), "USER": "postgres", "DATABASE": DATABASE,
        "PASSWORD": "throwaway-ci", "MAX_CONNECTIONS": "2"}.items()}}
    result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate-journal"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=120)
    if (result.returncode, result.stdout) != (0, "journal migrations applied\n"):
        sys.stderr.write(docker("logs", "--tail", "20", nodes.primary, check=False).stderr[-3000:])
        raise RuntimeError(f"journal-e5: migrate-journal failed: {result.stderr.strip()}")
    applied = nodes.psql("SELECT count(*) FROM _sqlx_migrations WHERE success")
    expected = len(list((ROOT / "migrations/journal").glob("*.up.sql")))
    assert applied == str(expected), (applied, expected)
    nodes.psql("SELECT dataset_id FROM journal.bootstrap_dataset()")
    return nodes.psql("SELECT incarnation FROM journal.journal_meta")


def config_text(slot: str, incarnation: str, receipts: str) -> str:
    return (f"# 2-01 S5 E5 registered node\npgdata={PGDATA}\nnode_slot={slot}\nnode_incarnation={incarnation}\n"
            f"receipts_dir={receipts}\nsocket_dir=/var/run/postgresql\ndatabase={DATABASE}\n")


def install_actor(nodes: E5Nodes, binary: Path, primary_incarnation: str) -> str:
    """Binary root 0755, configuration postgres 0600, receipts postgres 0700."""
    standby_incarnation = str(uuid.uuid4())
    for container, slot, incarnation, receipts in (
            (nodes.primary, "slot_a", primary_incarnation, PRIMARY_RECEIPTS),
            (nodes.standby, "slot_b", standby_incarnation, STANDBY_RECEIPTS)):
        docker("exec", "-u", "root", container, "install", "-d", "-m", "0755", "/usr/local/libexec/metrilark", "/etc/metrilark")
        docker("cp", str(binary), f"{container}:{ACTOR_PATH}")
        docker("exec", "-u", "root", container, "sh", "-c", f"chown root:root {ACTOR_PATH} && chmod 0755 {ACTOR_PATH}")
        docker("exec", "-i", "-u", "root", container, "sh", "-c",
               f"cat > {CONFIG_PATH} && chown postgres:postgres {CONFIG_PATH} && chmod 0600 {CONFIG_PATH}",
               input_text=config_text(slot, incarnation, receipts))
        docker("exec", "-u", "root", container, "install", "-d", "-m", "0700", "-o", "postgres", "-g", "postgres", receipts)
    return standby_incarnation


def environment(nodes: E5Nodes, standby_incarnation: str) -> dict[str, str]:
    base = f"postgres://{{}}@127.0.0.1:{{}}/{DATABASE}"
    return {**os.environ, "SQLX_OFFLINE": "true", "METRILARK__ENV": "ci",
            "METRILARK_E5_ADMIN_URL": base.format("postgres", nodes.port),
            "METRILARK_E5_MAINT_URL": base.format("journal_maint", nodes.port),
            "METRILARK_E5_INGEST_URL": base.format("ingest_writer", nodes.port),
            "METRILARK_E5_STANDBY_ADMIN_URL": base.format("postgres", nodes.standby_port),
            "METRILARK_E5_STANDBY_MAINT_URL": base.format("journal_maint", nodes.standby_port),
            "METRILARK_E5_PRIMARY_CONTAINER": nodes.primary, "METRILARK_E5_STANDBY_CONTAINER": nodes.standby,
            "METRILARK_E5_STANDBY_INCARNATION": standby_incarnation}


def prepare(nodes: E5Nodes, binary: Path) -> dict[str, str]:
    incarnation = migrate(nodes)
    standby = install_actor(nodes, binary, incarnation)
    # The native actor reaches the standby only after the bootstrap is replayed.
    e3.wait(lambda: nodes.psql("SELECT count(*) FROM journal.journal_meta", container=nodes.standby) == "1", "standby replayed bootstrap")
    print(f"journal-e5-fixture: primary+sync standby, migrations via metrilark migrate-journal, bootstrap e1, actor in both containers", flush=True)
    return environment(nodes, standby)


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"journal-e5: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def run_tests(nodes: E5Nodes, env: dict[str, str]) -> int:
    names = selected_tests(env)
    result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1", "--nocapture"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=5400)
    timing = [line for line in result.stdout.splitlines() if line.startswith("journal-e5-timing:") or line.startswith("journal-e5-wal-tail:")]
    sys.stdout.write("\n".join(timing) + ("\n" if timing else ""))
    sys.stdout.write(result.stdout[-12000:])
    sys.stderr.write(result.stderr[-4000:])
    summary = e3.parse_summary(result.stdout)
    if result.returncode or summary != (len(names), 0, 0, 0):
        sys.stderr.write(docker("logs", "--tail", "40", nodes.primary, check=False).stderr[-4000:])
        raise RuntimeError(f"journal-e5: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    return summary[0]


def owned_leftovers() -> list[str]:
    """Containers of this run's prefix still present (must be none)."""
    listing = docker("ps", "-a", "--format", "{{.Names}}", check=False).stdout.split()
    return [name for name in listing if re.fullmatch(r"metrilark-journal-e5-[0-9a-f]{12}(-primary|-standby)?", name)]


def keep_for_debugging() -> int:
    """Local debugging only: leave the prepared fixture up and print its environment.

    The caller removes both containers and the network afterwards; CI never passes --keep.
    """
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT,
                   env={**os.environ, "SQLX_OFFLINE": "true"}, check=True)
    binary = build_actor()
    nodes = E5Nodes().__enter__()
    try:
        env = prepare(nodes, binary)
    except BaseException:
        nodes.close()
        raise
    exports = " ".join(f"{key}={value}" for key, value in env.items() if key.startswith("METRILARK_E5_") or key == "METRILARK__ENV")
    print(f"export {exports}  # cleanup: docker rm -f -v {nodes.standby} {nodes.primary}; docker network rm {nodes.network}", flush=True)
    return 0


def main(argv: list[str]) -> int:
    if argv == ["--drop-cache"]:
        # Only this worktree's E5 volume: the S8 volume and every other root keep theirs.
        docker("volume", "rm", CACHE_VOLUME, check=False)
        print(f"journal-e5: cache volume {CACHE_VOLUME} of {ROOT} removed", flush=True)
        return 0
    if argv == ["--keep"]:
        return keep_for_debugging()
    if argv:
        raise SystemExit("usage: journal_e5.py [--drop-cache | --keep]")
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT,
                   env={**os.environ, "SQLX_OFFLINE": "true"}, check=True)
    binary = build_actor()
    started = time.monotonic()
    with E5Nodes() as nodes:
        env = prepare(nodes, binary)
        passed = run_tests(nodes, env)
    print(f"journal-e5: two-node PG18.6 + native actor in both containers, {passed}/{len(EXPECTED_TESTS)} E5 tests PASS "
          f"in {time.monotonic() - started:.0f}s; cache volume {CACHE_VOLUME} kept", flush=True)
    return passed


if __name__ == "__main__":
    result = main(sys.argv[1:])
    raise SystemExit(0 if result == len(EXPECTED_TESTS) or (result == 0 and sys.argv[1:] in (["--drop-cache"], ["--keep"])) else 1)
