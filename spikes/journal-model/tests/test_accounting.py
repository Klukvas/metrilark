from dataclasses import replace
import inspect
import unittest

from accounting import (
    ALL,
    CPEntry,
    Count,
    FinalSeedInput,
    GapProof,
    HourKey,
    Ledger,
    Request,
    Retained,
    Scope,
    SeedState,
    SourceBody,
    Unavailable,
    WindowConsistency,
    archive_load,
    correction,
    cp_actuals,
    final_seed,
    hold_old_source,
    hourly,
    normal_accounting,
    restore_gap,
    verify_hourly,
)
from exposure import (
    ContinuityReceipt,
    CycleInput,
    Event,
    RecoveryReceipt,
    SnapshotObservation,
    normal_cycle,
    trusted_new_dataset,
    TimeObservation,
)
from model_types import Closed, INT64_MAX, Origin

ORIGIN = Origin("dataset", "activation", 1)
HOUR = 3600


def healthy(bound=0):
    initial = trusted_new_dataset(ORIGIN, proven_new_empty=True, receipt="bootstrap")
    row = Event((101, 1), bound)
    observation = SnapshotObservation(
        "normal",
        ORIGIN,
        None,
        row.position,
        (row,),
        ContinuityReceipt(ORIGIN, "bootstrap", "RR"),
    )
    state, receipt = normal_cycle(
        initial,
        CycleInput(
            "normal",
            ORIGIN,
            None,
            row.position,
            (row,),
            observation,
            1000,
            (),
            bound + 31,
            900,
            TimeObservation(2, 8, 1),
        ),
    )
    ledger, result = normal_accounting(
        Ledger(ORIGIN, None), state, receipt, usage_delta=0
    )
    assert result == "certificate"
    return state, receipt, ledger


def fixture(source_units=3, cp_units=-1):
    state, receipt, ledger = healthy()
    request = Request("restore", ORIGIN, 0, HOUR, ALL, (101, 1))
    key = HourKey("A", "project", "prod", "trusted", 0)
    evidence = hourly(
        request,
        SourceBody(
            "restore",
            ORIGIN,
            request.cut,
            0,
            HOUR,
            ALL,
            "journal-RR",
            (Count(key, source_units),),
        ),
    )
    held = hold_old_source(
        evidence,
        sampler_cursor=request.cut,
        retained=(),
        frozen_cut=request.cut,
        cp_cursor=request.cut,
    )
    actuals = cp_actuals(
        request,
        "cp-before9",
        (CPEntry("A", "env", "prod", "trusted", 0, cp_units, "correction"),),
        (("env", "project"),),
    )
    snapshot = SnapshotObservation(
        "restore",
        ORIGIN,
        state.covered_cut,
        request.cut,
        (),
        ContinuityReceipt(ORIGIN, "bootstrap", "RR-recovery"),
    )
    exposure = RecoveryReceipt("restore", ORIGIN, request.cut, state, snapshot)
    ledger = replace(ledger, actual_rows=actuals.rows, units=cp_units)
    proof = GapProof(
        "restore",
        ledger.certificate,
        held,
        actuals,
        exposure,
        cp_units,
        source_units,
        0,
        HOUR,
    )
    return key, request, evidence, actuals, ledger, proof


class ArithmeticAndGapTests(unittest.TestCase):
    def test_signed_negative_manual_correction_and_retry_before_live_count(self):
        key, _, _, _, ledger, proof = fixture()
        self.assertEqual(correction(3, -1, 0), 4)
        updated = restore_gap(ledger, "A", "project", "prod", "trusted", 0, 4, proof)
        self.assertEqual(updated.units, 3)
        self.assertEqual(
            restore_gap(updated, "A", "project", "prod", "trusted", 0, 4, proof),
            updated,
        )
        with self.assertRaises(Closed):
            restore_gap(updated, "A", "project", "prod", "trusted", 0, 3, proof)
        self.assertEqual(updated.actual_rows, (Count(key, 3),))

    def test_wide_math_overflow_nonnegative_sources_and_seven_args(self):
        for source, cp, overlap in ((INT64_MAX, -1, 0), (-1, 0, 0), (0, 0, -1)):
            with self.assertRaises(Closed):
                correction(source, cp, overlap)
        self.assertEqual(len(inspect.signature(restore_gap).parameters), 8)
        *_, ledger, proof = fixture()
        with self.assertRaises(TypeError):
            restore_gap(ledger, "A", "project", "prod", "trusted", 0, 4)
        with self.assertRaises(Closed):
            restore_gap(
                replace(ledger, actual_rows=()),
                "A",
                "project",
                "prod",
                "trusted",
                0,
                4,
                proof,
            )

    def test_all_actual_components_credits_excluded_tombstone_mapping(self):
        request = Request("op", ORIGIN, 0, HOUR, ALL, (101, 1))
        entries = tuple(
            CPEntry("A", "deleted-env", "prod", "trusted", 0, value, kind)
            for kind, value in (
                ("open", 1),
                ("sealed", 2),
                ("late", 3),
                ("correction", -7),
                ("credit", -100),
            )
        )
        actuals = cp_actuals(request, "cp-RR", entries, (("deleted-env", "project"),))
        self.assertEqual(actuals.rows[0].units, -1)
        with self.assertRaises(Closed):
            cp_actuals(request, "cp-RR", entries, ())

    def test_wrong_operation_equal_position_and_scope_retry_reject(self):
        _, _, _, _, ledger, proof = fixture()
        for bad in (
            replace(proof, exposure=replace(proof.exposure, operation="other")),
            replace(proof, source=replace(proof.source, operation="other")),
            replace(
                proof,
                actuals=replace(
                    proof.actuals,
                    request=replace(proof.actuals.request, scope=Scope("One", "A")),
                ),
            ),
        ):
            with self.assertRaises(Closed):
                restore_gap(ledger, "A", "project", "prod", "trusted", 0, 4, bad)


class OrdinaryCertificateTests(unittest.TestCase):
    def test_real_normal_producer_inclusive_seal_exclusive_bound(self):
        for minute in (0, 34):
            state, _, _ = healthy(12 * HOUR + minute * 60)
            observation = SnapshotObservation(
                "ordinary",
                ORIGIN,
                state.covered_cut,
                state.covered_cut,
                (),
                ContinuityReceipt(ORIGIN, "bootstrap", "RR"),
            )
            state, receipt = normal_cycle(
                state,
                CycleInput(
                    "ordinary",
                    ORIGIN,
                    state.cursor,
                    state.cursor,
                    (),
                    observation,
                    1000,
                    (),
                    12 * HOUR + minute * 60 + 31,
                    900,
                    TimeObservation(2, 8, 1),
                    mode="empty",
                ),
            )
            ledger, status = normal_accounting(
                Ledger(ORIGIN, None), state, receipt, usage_delta=7
            )
            self.assertEqual(
                (status, ledger.sealed_until, ledger.certificate.ordinary_until),
                ("certificate", 11 * HOUR, 12 * HOUR),
            )
            unsupported, status = normal_accounting(
                Ledger(ORIGIN, None),
                state,
                receipt,
                usage_delta=7,
                candidate_bound=13 * HOUR,
            )
            self.assertEqual(
                (status, unsupported.units, unsupported.cursor),
                ("no_certificate", 7, state.cursor),
            )

    def test_archive_bootstrap_missing_receipt_unknown_and_violation_no_authority(self):
        state, receipt, ledger = healthy()
        for source, proof, original in (
            (state, None, Ledger(ORIGIN, None)),
            (state, receipt, replace(ledger, violated=True)),
        ):
            updated, status = normal_accounting(original, source, proof, usage_delta=1)
            self.assertEqual(status, "no_certificate")
            self.assertEqual(updated.units, original.units + 1)
        archived = archive_load(Ledger(ORIGIN, None), 100 * HOUR)
        self.assertIsNone(archived.certificate)
        with self.assertRaises(Closed):
            normal_accounting(ledger, state, {}, usage_delta=0)


class HourlyAndSeedTests(unittest.TestCase):
    def test_hourly_equal_window_wrong_hours_and_dimension_swap(self):
        request = Request("restore", ORIGIN, 0, 2 * HOUR, ALL, (101, 1))
        keys = (
            HourKey("A", "project", "prod", "trusted", 0),
            HourKey("A", "project", "prod", "trusted", HOUR),
        )
        evidence = hourly(
            request,
            SourceBody(
                "restore",
                ORIGIN,
                request.cut,
                0,
                2 * HOUR,
                ALL,
                "journal",
                tuple(Count(key, 2000) for key in keys),
            ),
        )
        cp = cp_actuals(
            request,
            "independent-cp",
            (CPEntry("A", "env", "prod", "trusted", 0, 4000, "open"),),
            (("env", "project"),),
            kind="seed_verification",
        )
        window = WindowConsistency(
            "NotApplicable", "restore", ORIGIN, ALL, ORIGIN, ORIGIN, "no-new-seed"
        )
        self.assertEqual(verify_hourly(evidence, cp, window), "MISMATCH")
        swapped = replace(evidence.body, observed=(Count(keys[0], 4000),))
        self.assertEqual(verify_hourly(hourly(request, swapped), cp, window), "PASS")

    def test_folded_multiple_seeds_missing_body_and_one_empty_not_all(self):
        _, request, evidence, actuals, _, _ = fixture()
        for body in (
            None,
            replace(evidence.body, kind="folded_seed", prior_seeds=2),
            replace(evidence.body, snapshot=""),
            replace(evidence.body, cut=(102, 2)),
        ):
            self.assertIsInstance(hourly(request, body), Unavailable)
        one = replace(request, scope=Scope("One", "B"))
        empty = hourly(one, replace(evidence.body, scope=one.scope, observed=()))
        cp = cp_actuals(one, "cp", (), (), kind="seed_verification")
        window = WindowConsistency(
            "NotApplicable", "restore", ORIGIN, one.scope, ORIGIN, ORIGIN, "none"
        )
        with self.assertRaises(Closed):
            verify_hourly(empty, cp, window)

    def test_overlap_actual_dimensions_pending_sampler_and_held_unchanged(self):
        key, request, evidence, _, _, _ = fixture()
        retained = (Retained((101, 1), key),)
        held = hold_old_source(
            evidence,
            sampler_cursor=request.cut,
            retained=retained,
            frozen_cut=request.cut,
            cp_cursor=None,
        )
        self.assertEqual(held.overlap, (Count(key, 1),))
        self.assertEqual(held.evidence, evidence)
        for rows, sampler in (
            (retained, None),
            ((replace(retained[0], key=replace(key, organization="B")),), request.cut),
        ):
            with self.assertRaises(Closed):
                hold_old_source(
                    evidence,
                    sampler_cursor=sampler,
                    retained=rows,
                    frozen_cut=request.cut,
                    cp_cursor=None,
                )

    def test_final_seed_atomic_crashes_retry_after_sampler_advance(self):
        key, request, evidence, _, _, proof = fixture(cp_units=1)
        final_cp = cp_actuals(
            request,
            "final-after9",
            (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),),
            kind="seed_input",
        )
        suffix = (Retained((102, 2), key),)
        seed = FinalSeedInput(
            "restore", ORIGIN, proof.source, final_cp, suffix, suffix, 9
        )
        old = SeedState(ORIGIN, (100, 1), evidence.rows)
        before, outcome = final_seed(old, seed, crash="before_commit")
        self.assertEqual((before, outcome), (old, "crashed_before_commit"))
        committed, _ = final_seed(old, seed, crash="after_commit")
        self.assertEqual(
            (committed.quota, committed.sampler_cursor, committed.phase),
            ((Count(key, 4),), (102, 2), "verified"),
        )
        advanced = replace(committed, sampler_cursor=(103, 3))
        self.assertEqual(final_seed(advanced, seed), (advanced, "already_verified"))
        with self.assertRaises(Closed):
            final_seed(committed, replace(seed, suffix=()))
        self.assertEqual(
            final_seed(old, replace(seed, suffix=(), suffix_inventory=()))[
                0
            ].sampler_cursor,
            request.cut,
        )
        self.assertEqual(proof.source.evidence, evidence)

    def test_window_changed_activation_reject(self) -> None:
        _, request, evidence, _, _, _ = fixture(cp_units=3)
        cp = cp_actuals(
            request, "verify15", (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),), kind="seed_verification",
        )
        window = WindowConsistency(
            "NotApplicable",
            "restore",
            ORIGIN,
            ALL,
            ORIGIN,
            Origin("dataset", "new", 2),
            "no-seed",
        )
        with self.assertRaisesRegex(
            Closed, "^NotApplicable requires independently observed unchanged activation$"
        ):
            verify_hourly(evidence, cp, window)

    def test_window_pending_seed_reject(self) -> None:
        _, request, evidence, _, _, proof = fixture(cp_units=3)
        cp = cp_actuals(
            request, "verify15", (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),), kind="seed_verification",
        )
        window = WindowConsistency(
            "NotApplicable", "restore", ORIGIN, ALL, ORIGIN, ORIGIN, "no-new-seed"
        )
        self.assertEqual(verify_hourly(evidence, cp, window), "PASS")
        pending = SeedState(ORIGIN, request.cut, evidence.rows, phase="pending",
                            operation=request.operation)
        for bad in (replace(window, seed=pending),
                    replace(window, no_new_seed_operation="")):
            with self.subTest(window=bad):
                with self.assertRaisesRegex(
                    Closed, "^NotApplicable requires independently observed unchanged activation$"
                ):
                    verify_hourly(evidence, cp, bad)
        cp_input = cp_actuals(
            request, "after9", (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),), kind="seed_input",
        )
        seed_input = FinalSeedInput("restore", ORIGIN, proof.source, cp_input, (), (), 9)
        seed, _ = final_seed(SeedState(ORIGIN, None, ()), seed_input)
        verified = replace(window, kind="VerifiedSeed", seed=seed, input=seed_input,
                           no_new_seed_operation="")
        self.assertEqual(verify_hourly(evidence, cp, verified), "PASS")
        with self.assertRaisesRegex(Closed, "^seed window/image/marker mismatch$"):
            verify_hourly(evidence, cp, replace(verified, seed=replace(seed, phase="pending")))

    def test_verified_seed_scope_cannot_expand_one_a_to_all(self) -> None:
        key, request, evidence, _, _, _ = fixture(cp_units=3)
        one = replace(request, scope=Scope("One", "A"))
        old_source = hourly(one, replace(evidence.body, scope=one.scope))
        held = hold_old_source(
            old_source, sampler_cursor=one.cut, retained=(),
            frozen_cut=one.cut, cp_cursor=one.cut,
        )
        cp_input = cp_actuals(
            one, "after9", (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),), kind="seed_input",
        )
        seed_input = FinalSeedInput("restore", ORIGIN, held, cp_input, (), (), 9)
        seed, _ = final_seed(SeedState(ORIGIN, None, ()), seed_input)
        self.assertEqual(seed.quota, (Count(key, 3),))
        window = WindowConsistency(
            "VerifiedSeed", "restore", ORIGIN, one.scope, ORIGIN, ORIGIN,
            seed=seed, input=seed_input,
        )
        cp_one = cp_actuals(
            one, "verify15-A", (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),),
            (("env", "project"),), kind="seed_verification",
        )
        self.assertEqual(verify_hourly(old_source, cp_one, window,
                                       global_restore=False), "PASS")
        all_source = hourly(request, replace(
            evidence.body, observed=(Count(key, 3), Count(replace(key, organization="B"), 2)),
        ))
        cp_all = cp_actuals(
            request, "verify15-All", (
                CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),
                CPEntry("B", "env", "prod", "trusted", 0, 2, "open"),
            ), (("env", "project"),), kind="seed_verification",
        )
        with self.assertRaisesRegex(Closed, "^seed window scope mismatch$"):
            verify_hourly(all_source, cp_all, replace(window, scope=ALL))

    def test_hourly_cp_cursor_requires_exact_coverage_despite_matching_counts(self) -> None:
        _, request, evidence, _, _, _ = fixture(cp_units=3)
        request = replace(request, cut=(102, 2))
        source = hourly(request, replace(evidence.body, cut=request.cut))
        entries = (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),)
        window = WindowConsistency(
            "NotApplicable", "restore", ORIGIN, ALL, ORIGIN, ORIGIN, "no-new-seed"
        )
        cp = cp_actuals(request, "verify15", entries, (("env", "project"),),
                        kind="seed_verification")
        self.assertEqual(verify_hourly(source, cp, window), "PASS")
        for cursor in ((101, 1), (103, 3), None):
            with self.subTest(cursor=cursor):
                bad = cp_actuals(
                    request, "verify15", entries, (("env", "project"),),
                    kind="seed_verification", snapshot_cursor=cursor,
                )
                self.assertEqual(bad.rows, cp.rows)
                with self.assertRaisesRegex(Closed, "^verification CP cursor/cut mismatch$"):
                    verify_hourly(source, bad, window)

    def test_final_seed_cp_cursor_requires_exact_snapshot_cut(self) -> None:
        _, request, _, _, _, proof = fixture(cp_units=3)
        entries = (CPEntry("A", "env", "prod", "trusted", 0, 3, "open"),)
        cp = cp_actuals(request, "after9", entries, (("env", "project"),),
                        kind="seed_input")
        seed_input = FinalSeedInput("restore", ORIGIN, proof.source, cp, (), (), 9)
        state = SeedState(ORIGIN, None, ())
        self.assertEqual(final_seed(state, seed_input)[0].sampler_cursor, request.cut)
        for cursor in ((100, 1), (102, 2), None):
            with self.subTest(cursor=cursor):
                bad = cp_actuals(
                    request, "after9", entries, (("env", "project"),),
                    kind="seed_input", snapshot_cursor=cursor,
                )
                with self.assertRaisesRegex(Closed, "^final seed CP cursor/cut mismatch$"):
                    final_seed(state, replace(seed_input, final_cp=bad))


if __name__ == "__main__":
    unittest.main()
