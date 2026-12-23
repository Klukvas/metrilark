from dataclasses import replace
import unittest

from exposure import (
    ContinuityReceipt,
    CycleInput,
    Event,
    ExposureEdge,
    RecoveryReceipt,
    SnapshotObservation,
    normal_cycle,
    recovery_clear,
    trusted_new_dataset,
    validate_receipt,
    TimeObservation,
)
from model_types import Closed, Origin

ORIGIN = Origin("dataset", "activation", 1)


def cycle(state, name, rows=(), *, anchor=12 * 3600 + 31, target=None, **changes):
    target = (
        target
        if target is not None
        else (rows[-1].position if rows else state.covered_cut)
    )
    snapshot = SnapshotObservation(
        name,
        ORIGIN,
        state.covered_cut,
        target,
        rows,
        ContinuityReceipt(ORIGIN, state.continuity, "RR-acquisition"),
    )
    result = CycleInput(
        name,
        ORIGIN,
        state.cursor,
        target,
        rows,
        snapshot,
        1000,
        (),
        anchor,
        900,
        TimeObservation(2, 8, 1),
        mode="advancing" if rows else "empty",
    )
    return replace(result, **changes)


class ExposureTests(unittest.TestCase):
    def setUp(self):
        self.initial = trusted_new_dataset(
            ORIGIN, proven_new_empty=True, receipt="init"
        )

    def test_previous_floor_before_new_floor_and_exact_retry(self):
        first = cycle(self.initial, "first", (Event((101, 1), 12 * 3600),))
        state, _ = normal_cycle(self.initial, first)
        second = cycle(
            state, "second", (Event((102, 2), 12 * 3600 + 1),), anchor=13 * 3600 + 31
        )
        state2, receipt = normal_cycle(state, second)
        self.assertEqual(state2.state, "known_clear")
        self.assertLess(receipt.minimum, state2.floor)
        self.assertEqual(normal_cycle(state2, second)[0], state2)
        self.assertEqual(state2.accounted_rows, 2)
        with self.assertRaises(Closed):
            normal_cycle(state2, replace(second, anchor_t=second.anchor_t + 1))

    def test_clock_regression_survives_old_cp_snapshot_row_expiry(self):
        healthy, old = normal_cycle(
            self.initial, cycle(self.initial, "first", (Event((101, 1), 43200),))
        )
        poisoned, _ = normal_cycle(
            healthy, cycle(healthy, "regressed", (Event((102, 2), 43140),))
        )
        self.assertEqual(poisoned.state, "poisoned")
        with self.assertRaises(Closed):
            validate_receipt(poisoned, old)
        snapshot = SnapshotObservation(
            "restore",
            ORIGIN,
            poisoned.covered_cut,
            poisoned.covered_cut,
            (),
            ContinuityReceipt(ORIGIN, "init", "RR"),
        )
        self.assertFalse(
            recovery_clear(
                RecoveryReceipt(
                    "restore", ORIGIN, poisoned.covered_cut, poisoned, snapshot
                )
            )
        )

    def test_actual_inventory_gap_and_resource_failure_stop_h_and_counters(self):
        rows = (Event((101, 1), 43140), Event((102, 2), 43200))
        source = cycle(self.initial, "gap", rows)
        for bad in (
            replace(source, rows=rows[1:]),
            replace(
                source, snapshot=replace(source.snapshot, outcome="resource_limit")
            ),
            replace(source, snapshot=replace(source.snapshot, from_cut=(99, 1))),
        ):
            state, _ = normal_cycle(self.initial, bad)
            self.assertEqual(
                (state.state, state.highwater, state.accounted_rows),
                ("unknown", None, 0),
            )
            fixed, _ = normal_cycle(state, cycle(state, "fixed", rows))
            self.assertEqual(fixed.state, "unknown")

    def test_horizon_and_already_covered_replay(self):
        with self.assertRaises(Closed):
            normal_cycle(
                self.initial,
                cycle(
                    self.initial,
                    "unresolved",
                    (Event((101, 1), 43200),),
                    open_xids=(100,),
                ),
            )
        state, _ = normal_cycle(
            self.initial, cycle(self.initial, "first", (Event((101, 1), 43200),))
        )
        replay = cycle(state, "replay", anchor=20 * 3600, mode="already_covered")
        replayed, _ = normal_cycle(state, replay)
        self.assertEqual((replayed.floor, replayed.accounted_rows), (state.floor, 1))

    def test_three_forks_require_every_edge_no_loss_exposure(self):
        state, _ = normal_cycle(
            self.initial, cycle(self.initial, "first", (Event((101, 1), 43200),))
        )
        origins = (
            ORIGIN,
            Origin("dataset", "b", 2),
            Origin("dataset", "c", 3),
            Origin("dataset", "d", 4),
        )
        inventory = (Event((101, 1), 43200),)
        edges = tuple(
            ExposureEdge(
                str(index),
                origins[index],
                origins[index + 1],
                inventory,
                inventory,
                "source-acquisition",
                "surviving-acquisition",
            )
            for index in range(3)
        )
        snapshot = SnapshotObservation(
            "restore",
            origins[-1],
            state.covered_cut,
            state.covered_cut,
            (),
            ContinuityReceipt(origins[-1], "init", "RR"),
        )
        proof = RecoveryReceipt(
            "restore", origins[-1], state.covered_cut, state, snapshot, edges
        )
        self.assertTrue(recovery_clear(proof))
        for index in range(3):
            broken = (
                edges[:index]
                + (replace(edges[index], surviving_inventory=()),)
                + edges[index + 1 :]
            )
            self.assertFalse(recovery_clear(replace(proof, edges=broken)))

    def test_foreign_same_numeric_receipt_and_untrusted_init_reject(self):
        with self.assertRaises(Closed):
            trusted_new_dataset(ORIGIN, proven_new_empty=False, receipt="init")
        source = cycle(self.initial, "foreign", (Event((101, 1), 43200),))
        with self.assertRaises(Closed):
            normal_cycle(
                self.initial, replace(source, origin=Origin("other", "activation", 1))
            )

    def test_missing_clock_deadline_observation_does_not_qualify_floor(self):
        source = cycle(
            self.initial,
            "no-time-proof",
            (Event((101, 1), 43200),),
            time_observation=None,
        )
        state, receipt = normal_cycle(self.initial, source)
        self.assertIsNone(state.floor)
        self.assertIsNone(receipt.processed_until)
        self.assertEqual(state.accounted_rows, 1)


if __name__ == "__main__":
    unittest.main()
