"""Independent retention predicates, small exhaustive search and exact boundaries."""

import unittest
from dataclasses import FrozenInstanceError

from retention import CASES, HOUR, MINUTE, drop_bounds, hourly_snapshot_witness
from run_preflight import result


class RetentionTests(unittest.TestCase):
    def test_small_domain_against_inclusive_lookup(self) -> None:
        # 756 cases; enumerate physical deletion instants using the lookup
        # predicate itself, independently of the model's endpoint calculation.
        for first in range(-2, 2):
            for span in range(7):
                rows = (first, first + span)
                for window in range(1, 4):
                    for overhang in range(9):
                        with self.subTest(rows=rows, window=window, overhang=overhang):
                            brute = tuple(
                                dropped
                                for dropped in range(first, first + span + window + 10)
                                if not any(row >= dropped - window for row in rows)
                                and all(dropped - row <= window + overhang for row in rows)
                            )
                            bounds = drop_bounds(*rows, window, overhang)
                            modeled = tuple(range(bounds.earliest_us, bounds.latest_us + 1))
                            self.assertEqual(brute, modeled)

    def test_inclusive_window_and_width_boundary(self) -> None:
        for window in (96 * HOUR, 168 * HOUR):
            for width, feasible in (
                (90 * MINUTE - 1, True),
                (90 * MINUTE, True),
                (90 * MINUTE + 1, False),
            ):
                with self.subTest(window=window, width=width):
                    bounds = drop_bounds(0, width - 1, window)
                    self.assertEqual(bounds.is_feasible, feasible)
                    self.assertGreater(bounds.earliest_us, width - 1 + window)
            boundary = drop_bounds(0, 90 * MINUTE - 1, window)
            self.assertEqual(boundary.earliest_us, boundary.latest_us)

    def test_epsilon_across_four_hour_leaf(self) -> None:
        for window in (96 * HOUR, 168 * HOUR):
            for epsilon in (1, MINUTE, 150 * MINUTE, 150 * MINUTE + 1, 4 * HOUR):
                last = 4 * HOUR - epsilon
                bounds = drop_bounds(0, last, window)
                # Independent comparison of last row's exact-W lookup time
                # with the first row's physical deletion deadline.
                self.assertEqual(bounds.is_feasible, last < 90 * MINUTE)

    def test_both_and_hybrid_topologies(self) -> None:
        self.assertEqual(
            tuple(case.bounds.is_feasible for case in CASES),
            (False, False, False, True),
        )
        for case in CASES[:3]:
            self.assertEqual(case.bounds.earliest_us, case.window_us + 4 * HOUR)
            self.assertEqual(case.bounds.latest_us, case.window_us + 90 * MINUTE)

    def test_hourly_allowed_schedule_counterexample(self) -> None:
        witness = hourly_snapshot_witness()
        self.assertEqual(witness.threshold_us, 97 * HOUR + 15 * MINUTE)
        self.assertEqual(witness.previous_job_us, 97 * HOUR + 14 * MINUTE)
        self.assertEqual(witness.job_us, 97 * HOUR + 24 * MINUTE)
        self.assertLess(witness.previous_job_us, witness.threshold_us)
        self.assertGreater(witness.job_us, witness.threshold_us)
        self.assertEqual(witness.physical_drop_us, 97 * HOUR + 33 * MINUTE)
        self.assertEqual(witness.deadline_us, 97 * HOUR + 30 * MINUTE)
        self.assertGreater(witness.physical_drop_us, witness.deadline_us)

    def test_model_values_are_frozen_and_inputs_checked(self) -> None:
        with self.assertRaises(FrozenInstanceError):
            drop_bounds(0, 1, 2).earliest_us = 10  # type: ignore[misc]
        for arguments in ((2, 1, 3), (0, 1, 0), (0, 1, 3, -1), (0, 1.0, 3)):
            with self.subTest(arguments=arguments), self.assertRaises(ValueError):
                drop_bounds(*arguments)

    def test_negative_result_does_not_claim_full_acceptance(self) -> None:
        output = result()
        self.assertEqual(output["verdict"], "ADR_REVIEW_REQUIRED")
        self.assertEqual(output["admitted_candidates"], 0)
        self.assertEqual(output["allocator_eligibility_restore_model"], "NOT_RUN")
        self.assertEqual(output["R2-R7_vectors"], "NOT_COMPLETED")
        self.assertEqual(output["2-01"], "CLOSED")
        self.assertFalse(output["full_2-08_pass"])
        self.assertFalse(output["runtime_physical_proof"])


if __name__ == "__main__":
    unittest.main()
