#!/usr/bin/env python3
"""2-01 S4 E4: the real `metrilark journal-guard` on the two-node journal fixture.

Builds the CLI twice (plain and `--features test-hooks`) into target/journal-e4,
checks that only the hooks build carries the scaled-timing hook, then runs the
registered `journal_e4` integration tests against the E3 fixture (primary +
synchronous physical standby, postgres:18.6-bookworm). The exact test list and
`N passed; 0 failed; 0 ignored; 0 filtered` are required; nothing is skipped.
Standalone it owns its own fixture; `journal_schema.py` runs it after E3 on
the same fixture. Containers and the network are always removed.
"""
from __future__ import annotations

import importlib.util
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
BIN_DIR = ROOT / "target/journal-e4"
HOOKS_BIN = BIN_DIR / "metrilark-test-hooks"
PLAIN_BIN = BIN_DIR / "metrilark-plain"
# Read only by a test-hooks build (crates/ingestion/src/journal_guard/timings.rs).
HOOK_MARKER = b"METRILARK_TEST_GUARD_RETURN_STREAK_MS"
EXPECTED_TESTS = frozenset({
    "modes::cleared_parameter_without_publication_gives_no_single_node_ack",
    "modes::healthy_standby_keeps_synchronous_mode_and_acks_after_the_barrier",
    "modes::lost_standby_degrades_within_ten_seconds_and_publication_skips_the_barrier",
    "modes::stale_or_synchronous_snapshot_keeps_the_barrier",
    "modes::stopped_guard_never_degrades_and_timeouts_do_not_bound_syncrep",
    "node::build_without_test_hooks_ignores_scaled_timings",
    "node::guard_on_the_standby_changes_and_writes_nothing",
    "node::retention_deletes_rows_older_than_thirteen_months_but_never_the_last",
    "reaper::allow_degraded_off_never_degrades_and_the_reaper_ends_the_syncrep_wait",
    "reaper::reaper_terminates_only_old_target_transactions",
    "restart::crash_between_log_row_and_alter_finishes_the_return",
    "restart::killed_during_degradation_continues_without_new_rows",
    "restart::unlogged_empty_parameter_is_recorded_and_an_unknown_value_exits",
    "returns::lag_of_sixteen_mebibytes_blocks_the_return",
    "returns::return_after_streak_and_spacing_logs_to_and_caught_up_lsn",
    "rights::journal_guard_login_has_exactly_its_rights",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e4"]
# The published mode and the barrier again through the product PgJournalWriter
# (handoff of 2-01 S4 to 2-02): lost standby and publication, a stale snapshot,
# a cleared parameter without publication, with the degraded-ACK counter.
ADAPTER_FILTER = "modes::"


def e3_module() -> Any:
    spec = importlib.util.spec_from_file_location("journal_e3", Path(__file__).with_name("journal_e3.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault("journal_e3", module)
    spec.loader.exec_module(module)
    return module


e3 = e3_module()


def build_guards() -> None:
    """Plain build last, so target/debug/metrilark stays the plain CLI."""
    BIN_DIR.mkdir(parents=True, exist_ok=True)
    # The copies below come from ROOT/target/debug: an inherited CARGO_TARGET_DIR
    # would build elsewhere and copy a stale binary (as in cp_compat.py).
    env = {**{key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}, "SQLX_OFFLINE": "true"}
    for target, features in ((HOOKS_BIN, ["--features", "test-hooks"]), (PLAIN_BIN, [])):
        subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark", *features],
                       cwd=ROOT, env=env, check=True)
        shutil.copy2(ROOT / "target/debug/metrilark", target)
    check_marker(HOOKS_BIN.read_bytes(), PLAIN_BIN.read_bytes())
    print("journal-e4-build: plain CLI without the timing hook, test-hooks CLI with it", flush=True)


def check_marker(hooks: bytes, plain: bytes) -> None:
    """Positive and negative control of the scaled-timing hook in the binaries."""
    if HOOK_MARKER not in hooks:
        raise RuntimeError("journal-e4: the test-hooks CLI lacks the scaled-timing hook")
    if HOOK_MARKER in plain:
        raise RuntimeError("journal-e4: the plain CLI carries the scaled-timing hook")


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"journal-e4: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def run_tests(nodes: Any) -> int:
    base = f"postgres://{{}}@127.0.0.1:{nodes.port}/{e3.DATABASE}"
    env = {**os.environ, "SQLX_OFFLINE": "true", "METRILARK_E3_ADMIN_URL": base.format("postgres"),
           "METRILARK_E3_INGEST_URL": base.format("ingest_writer"), "METRILARK_E3_STANDBY_CONTAINER": nodes.standby,
           "METRILARK_E4_GUARD_BIN": str(HOOKS_BIN), "METRILARK_E4_GUARD_PLAIN_BIN": str(PLAIN_BIN),
           "METRILARK_E4_PRIMARY_PORT": str(nodes.port), "METRILARK_E4_DATABASE": e3.DATABASE}
    names = selected_tests(env)
    result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=3600)
    sys.stdout.write(result.stdout[-12000:])
    sys.stderr.write(result.stderr[-4000:])
    summary = e3.parse_summary(result.stdout)
    if result.returncode or summary != (len(names), 0, 0, 0):
        raise RuntimeError(f"journal-e4: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    adapter_rerun(env, names)
    return summary[0]


def adapter_rerun(env: dict[str, str], names: set[str]) -> None:
    selected = sorted(name for name in names if name.startswith(ADAPTER_FILTER))
    result = subprocess.run([*CARGO, "--", ADAPTER_FILTER, "--ignored", "--test-threads=1"], cwd=ROOT,
                            env={**env, e3.ADAPTER_RERUN: "1"}, text=True, capture_output=True, timeout=3600)
    sys.stdout.write(result.stdout[-6000:])
    sys.stderr.write(result.stderr[-2000:])
    summary = e3.parse_summary(result.stdout)
    expected = (len(selected), 0, 0, len(names) - len(selected))
    if result.returncode or not selected or summary != expected:
        raise RuntimeError(f"journal-e4: rerun through PgJournalWriter failed: exit={result.returncode} summary={summary} expected={expected}")
    print(f"journal-e4: rerun through PgJournalWriter, {summary[0]}/{len(selected)} mode scenarios PASS", flush=True)


def main() -> int:
    build_guards()
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        passed = run_tests(nodes)
    print(f"journal-e4: two-node PG18.6 + real journal-guard process, {passed}/{len(EXPECTED_TESTS)} E4 tests PASS", flush=True)
    return passed


if __name__ == "__main__":
    if sys.argv[1:]:
        raise SystemExit("usage: journal_e4.py")
    raise SystemExit(0 if main() == len(EXPECTED_TESTS) else 1)
