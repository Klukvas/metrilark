#!/usr/bin/env python3
"""2-01 S7 E7: journal cleanup and the H ancestry check on the E3 fixture.

Runs the registered `journal_e7` tests (ignored, `test-hooks`) as journal_maint
against the two-node journal fixture. The exact test list and
`N passed; 0 failed; 0 ignored; 0 filtered` are required. `journal_schema.py`
runs this after E6 on the same fixture. Standalone it owns its own cluster.
"""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_TESTS = frozenset({
    "aged_hour_drops_and_the_byte_path_is_a_replay_reduction",
    "ambiguous_edge_denies_cleanup",
    "bottom_from_bootstrap_denies_cleanup",
    "break_glass_does_not_bypass_pause_or_bottom",
    "corrupt_digest_denies_cleanup",
    "count_reads_one_hour_and_sql_rejects_a_raised_ceiling",
    "cycle_denies_cleanup",
    "lagging_ledger_keeps_the_later_row",
    "ledger_history_younger_than_15_min_denies_cleanup",
    "maint_does_not_write_highwater",
    "missing_bound_and_other_epoch_deny_cleanup",
    "missing_edge_denies_cleanup",
    "pause_blocks_destruction_and_still_creates_a_forward_hour",
    "product_limits_stay_at_the_ceiling",
    "purge_does_not_delete_quota_usage",
    "readback_audit_passes_beside_the_staged_leaf_of_the_cleanup",
    "receipt_mismatch_denies_cleanup",
    "restore_floor_above_h_blocks_until_h_catches_up",
    "sibling_edge_denies_cleanup",
    "two_forks_allow_a_bounded_delete",
    "unknown_from_commit_processing_denies_cleanup",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e7"]


def sibling(name: str) -> Any:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


e3 = sibling("journal_e3")


def environment(nodes: Any) -> dict[str, str]:
    base = f"postgres://{{}}@127.0.0.1:{nodes.port}/{e3.DATABASE}"
    return {**os.environ, "SQLX_OFFLINE": "true", "METRILARK_E3_ADMIN_URL": base.format("postgres")}


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"journal-e7: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def run_tests(nodes: Any) -> int:
    env = environment(nodes)
    names = selected_tests(env)
    result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=3600)
    sys.stdout.write(result.stdout[-12000:])
    sys.stderr.write(result.stderr[-4000:])
    summary = e3.parse_summary(result.stdout)
    if result.returncode or summary != (len(names), 0, 0, 0):
        raise RuntimeError(f"journal-e7: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    return summary[0]


def main() -> int:
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        passed = run_tests(nodes)
    print(f"journal-e7: two-node PG18.6 + journal_maint cleanup, {passed}/{len(EXPECTED_TESTS)} E7 tests PASS", flush=True)
    return passed


if __name__ == "__main__":
    if sys.argv[1:]:
        raise SystemExit("usage: journal_e7.py")
    raise SystemExit(0 if main() == len(EXPECTED_TESTS) else 1)
