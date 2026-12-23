#!/usr/bin/env python3
"""2-01 S6 E6: the real budget_sampler loop on the two-node journal fixture.

Runs the registered `journal_e6` integration tests (the product sampler loop as
the actual budget_sampler LOGIN, its snapshot read back through
BudgetSnapshotReader -> evaluate, the real `metrilark journal-guard` for the
reaper and the durability mode) against the E3 fixture (primary + synchronous
physical standby, postgres:18.6-bookworm). The guard binaries are the E4 builds
(target/journal-e4). The exact test list and `N passed; 0 failed; 0 ignored;
0 filtered` are required; nothing is skipped. Standalone it builds the guards
and owns its own fixture; `journal_schema.py` runs it after E3 and E4 on the
same fixture. Containers and the network are always removed.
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
    "counted::counted_cut_and_cursor_publish_atomically_and_refusal_preserves_both",
    "counted::counted_txid_keeps_whole_local_transaction_when_limit_splits_its_rows",
    "counted::committed_delta_precedes_after_commit_cancellation_and_without_ack",
    "seed_resume::absent_overlap_retries_same_operation_to_held_and_verified_without_rewriting_source",
    "seed_resume::absent_overlap_refuses_changed_source_cursor_partial_slot_and_existing_hold",
    "accounting::bottom_cursor_counts_the_first_event_101_exactly_once",
    "accounting::lanes_and_quota_usage_are_exact_and_hourly_is_covered",
    "atomicity::cas_conflict_writes_nothing_and_the_next_leadership_recounts",
    "atomicity::hook_refusal_rolls_back_the_whole_cycle",
    "atomicity::only_the_leader_writes_and_a_lost_lock_hands_over",
    "audit::size_mismatch_above_twenty_percent_is_signalled",
    "fill::filling_refuses_on_every_limit_with_side_pool_isolation",
    "freshness::missing_stale_and_future_snapshots_refuse",
    "horizon::held_xid_defers_rows_without_skip_or_double_count",
    "horizon::stalled_horizon_beyond_180_s_refuses_everybody",
    "keys::key_usage_follows_key_stats_leaves_and_ttl",
    "keys::row_policy_on_a_key_table_fails_the_key_step_and_takes_no_key",
    "limits::cycle_limits_bound_rows_and_bytes_and_the_backlog_converges",
    "modes::degraded_mode_is_carried_and_a_stopped_sampler_restores_the_barrier",
    "quota_runtime::an_expired_window_publishes_its_own_grid_clipped_by_its_end",
    "quota_runtime::hook_failure_rolls_back_quota_usage_rows_and_cursor_together",
    "quota_runtime::known_windows_publish_all_twelve_dimensions_and_unknown_is_missing",
    "quota_runtime::retention_keeps_sixty_two_days_with_and_without_a_window",
    "reaper::reaper_ends_a_held_recount_and_an_old_cycle_transaction",
    "r3::a_missing_lower_timestamp_keeps_the_tuple_boundary",
    "r3::an_ordinary_lower_row_does_not_prune_an_older_suffix_timestamp",
    "r3::bottom_reads_first_101_even_before_the_current_hour",
    "r3::empty_bottom_remains_bottom_with_no_accounting",
    "rights::foreign_keys_are_refused_and_the_sampler_leads_through_its_function",
    "rights::leader_transaction_has_exactly_the_sampler_rights",
    "rights::sampler_refuses_a_foreign_login_or_commit_mode",
    "restore_seed::restore_seed_bottom_stale_vectors",
    "restore_seed::restore_seed_receiving_vectors",
    "restore_seed_actor::restore_full_seed_cap_vectors",
    "restore_seed_actor::restore_seed_overlap_vectors",
    "restore_seed_release::release_restores_the_prior_verified_marker_of_a_second_seed",
    "seed::state_mismatches_fail_closed_and_write_nothing",
    "seed_cases::cp_bottom_empty_suffix_atomically_verifies_paired_bottom",
    "seed_cases::cp_failures_before_the_input_slot_retry_and_one_snapshot_verifies",
    "seed_cases::cp_bottom_first_101_has_no_lower_or_time_pruning_and_counts_once",
    "seed_cases::cp_100_retained_max_80_empty_suffix_keeps_100_and_refuses_regression",
    "seed_cases::cp_100_suffix_110_refuses_stale_receipt_partial_null_foreign_origin_and_operation",
    "seed_cases::crash_before_and_after_commit_replays_without_cp_or_dml_after_sampler_advances",
    "seed_evidence::identical_position_and_hour_with_swapped_dimensions_changes_opposite_h0_corrections",
    "seed_evidence::pending_suffix_and_uncovered_dimensions_close_before_any_seed_dml",
    "seed_evidence::signed_negative_final_net_is_seeded_and_other_cells_and_organizations_stay_exact",
    "seed_evidence::mixed_decimal_width_xids_are_ordered_numerically_in_the_exact_suffix",
    "seed_evidence::partial_held_hourly_body_cannot_be_replayed_as_complete_source",
    "start::crash_during_recount_writes_nothing_and_no_snapshot_before_it",
    "start::recount_adds_when_the_sampler_is_ahead_of_the_worker",
    "start::recount_subtracts_when_the_worker_is_ahead",
    "volume::free_bytes_from_guard_or_estimate_and_missing_volume_fails_closed",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e6"]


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
e4 = sibling("journal_e4")


def environment(nodes: Any) -> dict[str, str]:
    base = f"postgres://{{}}@127.0.0.1:{nodes.port}/{e3.DATABASE}"
    return {**os.environ, "SQLX_OFFLINE": "true", "METRILARK_E3_ADMIN_URL": base.format("postgres"),
            "METRILARK_E3_INGEST_URL": base.format("ingest_writer"), "METRILARK_E3_STANDBY_CONTAINER": nodes.standby,
            "METRILARK_E4_GUARD_BIN": str(e4.HOOKS_BIN), "METRILARK_E4_GUARD_PLAIN_BIN": str(e4.PLAIN_BIN),
            "METRILARK_E4_PRIMARY_PORT": str(nodes.port), "METRILARK_E4_DATABASE": e3.DATABASE}


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"journal-e6: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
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
        raise RuntimeError(f"journal-e6: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    return summary[0]


def main() -> int:
    e4.build_guards()
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        passed = run_tests(nodes)
    print(f"journal-e6: two-node PG18.6 + real budget_sampler loop, {passed}/{len(EXPECTED_TESTS)} E6 tests PASS", flush=True)
    return passed


if __name__ == "__main__":
    if sys.argv[1:]:
        raise SystemExit("usage: journal_e6.py")
    raise SystemExit(0 if main() == len(EXPECTED_TESTS) else 1)
