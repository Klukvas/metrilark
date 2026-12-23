"""Additional frozen-card vectors with independent expected outcomes."""

from dataclasses import replace
from fractions import Fraction
import unittest
from unittest.mock import patch

from accounting import (
    ALL, CertificateRebase, Count, FinalSeedInput, HourKey, Ledger, Request, Retained, Scope,
    SeedState, SourceBody, WindowConsistency, certificate_bound, cp_actuals,
    final_seed, hold_old_source, hourly, rebase_certificate, restore_gap,
    verify_hourly,
)
from accounting_evidence import CPEntry
from checkpoint import Checkpoint, CheckpointStore, checkpoint_then_cas, decode, encode
from exposure import Event
from model_types import Closed, Origin
from test_accounting import HOUR, fixture


def within_retention_bound(completion: int, first: int, window: int) -> bool:
    return completion - first <= window + 90 * 60 * 1_000_000


class FrozenCardVectors(unittest.TestCase):
    def test_live_verify_rejects_missing_actual_corrections(self) -> None:
        import test_integration

        restore = test_integration.restore_gap

        def missing(*args: object, **kwargs: object) -> Ledger:
            return replace(restore(*args, **kwargs), actual_rows=())

        with patch.object(test_integration, "restore_gap", missing):
            with self.assertRaisesRegex(AssertionError, "verify15"):
                test_integration.healthy_live_restore()

    def test_live_verify_rejects_misdimensioned_actual_corrections(self) -> None:
        import test_integration

        restore = test_integration.restore_gap

        def wrong_project(*args: object, **kwargs: object) -> Ledger:
            actual = restore(*args, **kwargs)
            rows = tuple(replace(row, key=replace(row.key, project="other-project"))
                         for row in actual.actual_rows)
            return replace(actual, actual_rows=rows)

        with patch.object(test_integration, "restore_gap", wrong_project):
            with self.assertRaisesRegex(AssertionError, "verify15"):
                test_integration.healthy_live_restore()

    def test_changed_scope_retry_with_rebuilt_valid_hashed_proof_rejects(self) -> None:
        key, request, evidence, _, ledger, proof = fixture()
        corrected = restore_gap(ledger, "A", "project", "prod", "trusted", 0, 4, proof)
        self.assertEqual(restore_gap(corrected, "A", "project", "prod", "trusted",
                                    0, 4, proof), corrected)
        one = replace(request, scope=Scope("One", "A"))
        one_evidence = hourly(one, replace(evidence.body, scope=one.scope))
        held = hold_old_source(
            one_evidence, sampler_cursor=proof.source.sampler_cursor,
            retained=proof.source.retained, frozen_cut=proof.source.frozen_cut,
            cp_cursor=proof.source.cp_cursor,
        )
        actuals = cp_actuals(one, proof.actuals.snapshot, (
            CPEntry("A", "env", "prod", "trusted", 0, -1, "correction"),
        ), (("env", "project"),), snapshot_cursor=proof.actuals.cursor)
        changed = replace(proof, source=held, actuals=actuals)
        self.assertNotEqual(changed.source.source_hash, proof.source.source_hash)
        self.assertNotEqual(changed.actuals.body_hash, proof.actuals.body_hash)
        # The coherently rebound proof is valid as a first invocation; only its
        # attempt to change an already committed operation/key scope must fail.
        self.assertEqual(restore_gap(ledger, "A", "project", "prod", "trusted",
                                     0, 4, changed).actual_rows, (Count(key, 3),))
        with self.assertRaisesRegex(Closed, "conflicting gap retry"):
            restore_gap(corrected, "A", "project", "prod", "trusted", 0, 4, changed)

    def test_unsealed_actual_one_and_dimensioned_h0_swap(self) -> None:
        key, request, evidence, _, ledger, proof = fixture(cp_units=1)
        key_b = replace(key, organization="B")
        request = replace(request, cut=(102, 2))
        evidence = hourly(request, replace(
            evidence.body, cut=request.cut,
            observed=(Count(key, 3), Count(key_b, 3)),
        ))
        actuals = cp_actuals(request, "unsealed-before9", (
            CPEntry("A", "env", "prod", "trusted", 0, 1, "open"),
        ), (("env", "project"),), snapshot_cursor=ledger.cursor)
        exposure = replace(proof.exposure, cut=request.cut, snapshot=replace(
            proof.exposure.snapshot, to_cut=request.cut,
            inventory=(Event((102, 2), 10),),
        ))
        for retained_key, overlap, correction_units in ((key, 1, 1), (key_b, 0, 2)):
            held = hold_old_source(
                evidence, sampler_cursor=request.cut,
                retained=(Retained((102, 2), retained_key),),
                frozen_cut=request.cut, cp_cursor=ledger.cursor,
            )
            bound = replace(proof, source=held, actuals=actuals,
                            exposure=exposure, overlap_units=overlap)
            corrected = restore_gap(ledger, "A", "project", "prod", "trusted",
                                    0, correction_units, bound)
            self.assertEqual(corrected.units, 1 + correction_units)
            with self.assertRaises(Closed):
                restore_gap(ledger, "A", "project", "prod", "trusted", 0,
                            correction_units, replace(bound, overlap_units=1 - overlap))

    def test_source_hold_precedes_promotion_and_publish(self) -> None:
        import allocator
        import test_integration

        observed = []
        hold = test_integration.hold_old_source
        promote, publish = allocator.promote, allocator.publish

        def record_hold(*args: object, **kwargs: object) -> object:
            observed.append("hold")
            return hold(*args, **kwargs)

        def record_promote(*args: object, **kwargs: object) -> object:
            observed.append("promote")
            return promote(*args, **kwargs)

        def record_publish(*args: object, **kwargs: object) -> object:
            observed.append("publish")
            return publish(*args, **kwargs)

        with patch.object(test_integration, "hold_old_source", record_hold), \
                patch.object(allocator, "promote", record_promote), \
                patch.object(allocator, "publish", record_publish):
            system, _, _ = test_integration.integrated_handoff()
        self.assertTrue(system.admission)
        self.assertEqual(observed, ["hold", "promote", "publish"])

    def test_gap_snapshot_cursor_and_h0_are_distinct_bounds(self) -> None:
        key, request, evidence, _, ledger, proof = fixture()
        request = replace(request, end=2 * HOUR, cut=(102, 2))
        next_key = replace(key, hour=HOUR)
        evidence = hourly(request, replace(
            evidence.body, cut=request.cut, end=request.end,
            observed=(Count(key, 3), Count(next_key, 3)),
        ))
        retained = (Retained((102, 2), key),)
        held = hold_old_source(evidence, sampler_cursor=request.cut,
                               retained=retained, frozen_cut=request.cut,
                               cp_cursor=ledger.cursor)
        entries = (CPEntry("A", "env", "prod", "trusted", 0, -1, "correction"),)
        actuals = cp_actuals(request, "before9", entries, (("env", "project"),),
                             snapshot_cursor=ledger.cursor)
        exposure = replace(proof.exposure, cut=request.cut, snapshot=replace(
            proof.exposure.snapshot, to_cut=request.cut,
            inventory=(Event((102, 2), 10),),
        ))
        proof = replace(proof, source=held, actuals=actuals, exposure=exposure,
                        overlap_units=1, now=request.end)
        updated = restore_gap(ledger, "A", "project", "prod", "trusted", 0, 3, proof)
        self.assertEqual(updated.actual_rows, (Count(key, 2),))
        self.assertEqual(restore_gap(updated, "A", "project", "prod", "trusted",
                                     0, 3, proof), updated)
        wrong_cursor = cp_actuals(request, "before9", entries, (("env", "project"),))
        with self.assertRaisesRegex(Closed, "certificate/op/origin/scope/cut"):
            restore_gap(ledger, "A", "project", "prod", "trusted", 0, 3,
                        replace(proof, actuals=wrong_cursor))
        with self.assertRaisesRegex(Closed, "through actual h0"):
            restore_gap(ledger, "A", "project", "prod", "trusted", HOUR, 3,
                        replace(proof, expected_cp_units=0, overlap_units=0))

    def test_certificate_rebase_preserves_original_bound_and_exact_retry(self) -> None:
        _, _, _, _, ledger, _ = fixture()
        child = Origin(ledger.origin.dataset, "child", 2)
        edge = CertificateRebase("fork", ledger.origin, ledger.cursor, child,
                                 (90, 1), "verified-body", "verified-receipt")
        rebased = rebase_certificate(ledger, edge)
        self.assertEqual(certificate_bound(rebased, ledger.certificate), 0)
        self.assertEqual(rebase_certificate(rebased, edge), rebased)
        for bad in (replace(edge, source=child), replace(edge, body_hash=""),
                    replace(edge, target=Origin("foreign", "child", 2))):
            with self.assertRaises(Closed):
                rebase_certificate(ledger, bad)
        with self.assertRaises(Closed):
            rebase_certificate(rebased, replace(edge, target_cut=(91, 1)))

    def test_verified_seed_requires_independent_hourly_and_exact_marker(self) -> None:
        key, request, _, _, _, proof = fixture(cp_units=1)
        cp_input = cp_actuals(request, "after9", (
            CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),
        ), (("env", "project"),), kind="seed_input")
        suffix = (Retained((102, 2), key),)
        seed_input = FinalSeedInput(request.operation, request.origin, proof.source,
                                    cp_input, suffix, suffix, 9)
        seed, _ = final_seed(SeedState(request.origin, None, ()), seed_input)
        verification = replace(request, cut=(102, 2))
        source = hourly(verification, SourceBody(
            request.operation, request.origin, verification.cut, 0, HOUR, ALL,
            "independent-original-hourly-plus-retained", (Count(key, 4),),
        ))
        actuals = cp_actuals(verification, "verify15", (
            CPEntry("A", "env", "prod", "trusted", 0, 4, "open"),
        ), (("env", "project"),), kind="seed_verification")
        window = WindowConsistency("VerifiedSeed", request.operation, request.origin,
                                   ALL, request.origin, request.origin,
                                   seed=seed, input=seed_input)
        self.assertEqual(verify_hourly(source, actuals, window), "PASS")
        wrong_source = hourly(verification, replace(source.body,
                              observed=(Count(key, 3),)))
        self.assertEqual(verify_hourly(wrong_source, actuals, window), "MISMATCH")
        for bad in (replace(window, seed=replace(seed, marker="wrong")),
                    replace(window, input=None), replace(window, kind="unknown")):
            with self.assertRaises(Closed):
                verify_hourly(source, actuals, bad)

    def test_restored_missing_empty_then_real_known_checkpoint(self) -> None:
        origin = Origin("dataset", "activation", 1)
        missing = Checkpoint("worker", 1, origin, "restored_missing", (101, 1),
                             None, 0, 0)
        empty = checkpoint_then_cas(CheckpointStore(missing), missing.position, missing)
        known = replace(missing, written_at=2, position=(102, 2), tag="known",
                        accepted_at=123)
        advanced = checkpoint_then_cas(empty, missing.position, known)
        self.assertEqual(decode(encode(advanced.current), origin), known)
        self.assertEqual(advanced.current.accepted_at, 123)
        for position in ((None, 1), (101, None)):
            with self.assertRaises(Closed):
                replace(missing, position=position)

    def test_both4h_retention_counterexample_exact_rational(self) -> None:
        # A contradiction diagnostic, never an accepted replacement topology.
        epsilon = Fraction(1, 3600)
        earliest_late_expiry = 7 * 24 + 4 - epsilon
        first_key_deadline = 7 * 24 + Fraction(3, 2)
        self.assertGreater(earliest_late_expiry, first_key_deadline)
        self.assertGreater(earliest_late_expiry + 1, first_key_deadline)

    def test_hourly_retention_bound_exact(self) -> None:
        minute = 60 * 1_000_000
        hour = 60 * minute
        first = 0  # UTC-aligned leaf [t, t+1h), relative t=0.
        last = hour - 1
        for window in (96 * hour, 168 * hour):
            with self.subTest(window=window):
                due = hour + window + minute
                self.assertGreater(due, last + window)
                # width + guard + dispatch + global round + standby + clock reserve
                completion = window + hour + sum((1, 1, 25, 1, 1)) * minute
                self.assertEqual(completion - first, window + 89 * minute)
                deadline = first + window + 90 * minute
                self.assertLess(completion, deadline)
                self.assertTrue(within_retention_bound(completion, first, window))
                # Even zero-delay whole 4h DROP must retain the late row for W.
                four_hour_expiry = 4 * hour - 1 + window
                self.assertGreater(four_hour_expiry, deadline)
                self.assertEqual(four_hour_expiry - deadline, 150 * minute - 1)
        self.assertGreater(97 * hour + 33 * minute, 97 * hour + 30 * minute)

    def test_hourly_retention_component_schedule_boundary(self) -> None:
        minute = 60 * 1_000_000
        hour = 60 * minute
        # Counterfactual schedules exercise the checker; healthy round stays 25min.
        width, guard, dispatch, standby, clock_reserve = hour, minute, minute, minute, minute
        boundary_round = 26 * minute
        at_boundary = (width, guard, dispatch, boundary_round, standby, clock_reserve)
        over_boundary = (width, guard, dispatch, boundary_round + 1, standby, clock_reserve)
        first = 17 * hour
        for window in (96 * hour, 168 * hour):
            for components, expected in ((at_boundary, True), (over_boundary, False)):
                with self.subTest(window=window, components=components):
                    completion = first + window + sum(components)
                    self.assertEqual(completion - first - window,
                                     90 * minute + (0 if expected else 1))
                    self.assertEqual(within_retention_bound(completion, first, window), expected)


if __name__ == "__main__":
    unittest.main()
