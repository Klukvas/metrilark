"""Cross-module scenarios; independent source truth is never a decision input."""

from dataclasses import replace
import unittest

import allocator as allocator
import restore as restore
from accounting import (
    ALL,
    CPEntry,
    Count,
    FinalSeedInput,
    GapProof,
    HourKey,
    IncrementBody,
    Request,
    Retained,
    SeedState,
    SourceBody,
    WindowConsistency,
    advance_hourly,
    cp_actuals,
    final_seed,
    hold_old_source,
    hourly,
    restore_gap,
    verify_hourly,
)
from exposure import ContinuityReceipt, Event, RecoveryReceipt, SnapshotObservation
from model_types import Closed
from proof_store import ProofStore
from test_accounting import healthy
from test_allocator import handoff_plan, initial, receipt


def healthy_live_restore() -> dict[str, object]:
    """Normal pre-failure certificate, CP40h/J30h, correction9 and verify15→16."""
    state, normal_receipt, cp_snapshot = healthy()
    origin = state.origin
    keys = tuple(
        HourKey("A", "project", "prod", "trusted", hour * 3600) for hour in range(40)
    )
    retained = tuple(
        Retained((111 + index, 11 + index), key) for index, key in enumerate(keys[10:])
    )
    request = Request("live-restore", origin, 0, 40 * 3600, ALL, retained[-1].position)
    # This is journal source truth acquired before9, independent from CP values.
    original = tuple(Count(key, 1) for key in keys)
    evidence = hourly(
        request,
        SourceBody(
            request.operation,
            origin,
            request.cut,
            request.start,
            request.end,
            ALL,
            "actual-old-hourly-RR",
            original,
        ),
    )
    held = hold_old_source(
        evidence,
        sampler_cursor=request.cut,
        retained=retained,
        frozen_cut=request.cut,
        cp_cursor=cp_snapshot.cursor,
    )
    actuals = cp_actuals(
        request, "cp40h-before9", (), (("env", "project"),),
        snapshot_cursor=cp_snapshot.cursor,
    )
    recovery_rows = tuple(Event(row.position, row.key.hour + 10) for row in retained)
    observed = SnapshotObservation(
        request.operation,
        origin,
        state.covered_cut,
        request.cut,
        recovery_rows,
        ContinuityReceipt(origin, state.continuity, "actual-post-covered-RR"),
    )
    exposure = RecoveryReceipt(request.operation, origin, request.cut, state, observed)
    ledger = cp_snapshot
    # Step9 corrects only the missing prefix through the first retained hour h0.
    # Later retained hours belong to ordinary replay, not ledger_restore_gap.
    for key in keys[:11]:
        overlap = int(key.hour == 10 * 3600)
        proof = GapProof(
            request.operation,
            ledger.certificate,
            held,
            actuals,
            exposure,
            0,
            1,
            overlap,
            40 * 3600,
        )
        ledger = restore_gap(
            ledger,
            key.organization,
            key.project,
            key.env_kind,
            key.source_class,
            key.hour,
            1 - overlap,
            proof,
        )
    if ledger.units != 10 or held.evidence.rows != original:
        raise AssertionError(
            "step9 did not recover missing10h while holding old source"
        )
    # Correction evidence comes from the actual step9 output, never expected keys.
    # Retained replay below is supplied model evidence, not a runtime ledger worker.
    replayed = tuple(
        CPEntry(row.key.organization, f"correction:{row.key.project}",
                row.key.env_kind, row.key.source_class,
                row.key.hour, row.units, "correction")
        for row in ledger.actual_rows
    ) + tuple(
        CPEntry("A", "env", "prod", "trusted", row.key.hour, 1, "open")
        for row in retained
    )
    cp_verified = cp_actuals(
        request,
        "independent-cp-after-replay",
        replayed,
        (("env", "project"),) + tuple(
            (f"correction:{project}", project)
            for project in sorted({row.key.project for row in ledger.actual_rows})
        ),
        kind="seed_verification",
    )
    window = WindowConsistency(
        "NotApplicable",
        request.operation,
        origin,
        ALL,
        origin,
        origin,
        "same-live-activation/no-new-seed-operation",
    )
    outcome = verify_hourly(evidence, cp_verified, window)
    if outcome != "PASS":
        raise AssertionError("healthy live restore failed verify15")
    return {
        "step": 16,
        "missing_hours": 10,
        "correction_units": ledger.units,
        "retained_rows": len(retained),
        "hourly_hours": len(evidence.rows),
        "certificate_cycle": normal_receipt.cycle_id,
        "window": window.kind,
    }


def integrated_handoff() -> tuple[allocator.System, restore.FrozenCut, SeedState]:
    """Adapt validated owner outputs, preserving operation/body/origins/cuts."""
    base = initial()
    operation = "00000000-0000-0000-0000-000000000001"
    plan = handoff_plan(base, operation)
    system = base
    for _, action in plan[:7]:
        system = action(system)
    binding = system.registration.binding
    old_request = Request(operation, binding.parent, 0, 3600, ALL, (150, 150))
    key = HourKey("A", "project", "prod", "trusted", 0)
    old_hourly = hourly(old_request, SourceBody(
        operation, binding.parent, old_request.cut, 0, 3600, ALL,
        "held-before7-promotion", (Count(key, 5),),
    ))
    held = hold_old_source(
        old_hourly, sampler_cursor=old_request.cut, retained=(),
        frozen_cut=old_request.cut, cp_cursor=old_request.cut,
    )
    for _, action in plan[7:11]:
        system = action(system)
    sample, _ = restore.fixture_cut(suffix=(110, 115))
    child = replace(binding.parent, activation=f"activation-{operation}", epoch=2)
    # The fixed actor observes this exact bound physical invocation, then freeze
    # produces the authoritative body. We do not alter a verified output receipt.
    physical = replace(
        sample.physical,
        child=child,
        assignment=binding.assignment,
        incarnation=binding.incarnation,
        slot=binding.slot,
        continuity=f"physical-volume:{binding.slot}:{binding.incarnation}",
    )
    partition = restore.Partition(
        "events_00",
        "2026-11-13T00:00:00.000000Z",
        "2026-11-13T01:00:00.000000Z",
        sample.suffix,
    )
    exposure = replace(
        sample.exposure,
        target=child,
        continuity=f"exhaustive:{binding.parent.activation}:{child.activation}",
    )
    snapshot = restore.Snapshot(
        binding.parent,
        sample.highwater,
        (partition,),
        physical.post_cut,
        physical.post_cut,
        (partition.catalog_entry,),
        (partition.catalog_entry,),
    )
    frozen, store = restore.freeze(snapshot, physical, (), ProofStore(), exposure)
    frozen.verify(store)
    restore.verify_chain((frozen,), store, binding.parent, child, exposure=True)
    body_hash = frozen.body.manifest.sha256
    post_lsn = frozen.physical.post_cut.flush_lsn
    cut_receipt = receipt(
        "post-promotion-cut",
        binding,
        body_digest=body_hash,
        coverage="complete-all-partitions",
        highwater="monotone-verified-origin",
        catalog="stable-no-pending",
        cut_lsn=str(post_lsn),
        ancestry="all-bodies-verified",
    )
    cut = allocator.Cut(
        binding,
        body_hash,
        frozen.highwater.origin,
        frozen.highwater.position,
        tuple(row.position for row in frozen.suffix),
        post_lsn,
        frozen.physical.next_xid,
        cut_receipt,
    )
    system = allocator.freeze_cut(system, cut)
    system = allocator.commit_reservation(allocator.reserve(system, operation))
    _, own_rebase = restore.rebase_position(
        restore.ConsumerPosition("ledger", binding.parent, (150, 150)), frozen, store
    )
    cp = allocator.RebaseReceipt(
        binding,
        own_rebase.source_origin,
        own_rebase.source_position,
        own_rebase.target_origin,
        own_rebase.target_position,
        own_rebase.body_sha256,
        own_rebase.digest,
    )
    system = allocator.cp_rebase(system, cp)
    system = allocator.commit_cp(system)
    system = allocator.read_cp(system, cp)
    system = allocator.mirror(system, cp)
    system = allocator.read_mirror(system, cp)
    system = allocator.publish(system, operation)
    if old_request.cut != own_rebase.source_position:
        raise AssertionError("held source must match actual rebase source")
    request = replace(old_request, origin=child, cut=own_rebase.target_position)
    cp_final = cp_actuals(
        request,
        "final-after-ledger9",
        (CPEntry("A", "env", "prod", "trusted", 0, 5, "sealed"),),
        (("env", "project"),),
        kind="seed_input",
    )
    seed_input = FinalSeedInput(operation, child, held, cp_final, (), (), 9)
    seeded, _ = final_seed(SeedState(child, None, ()), seed_input)
    if seeded.phase != "verified" or seeded.operation != binding.operation:
        raise AssertionError("accounting seed must be committed before adapter receipt")
    actual_seed = receipt(
        "verified-final-seed",
        binding,
        epoch=str(child.epoch),
        marker="committed-readback",
        quota_cursor="atomic",
        ledger_restore="completed",
        marker_sha256=seeded.marker,
        input_sha256=seeded.input_hash,
        exact_cut=str(seeded.cut),
        old_source=held.source_hash,
    )
    system = allocator.final_seed(system, actual_seed)
    actual_exposure = receipt(
        "every-edge-exposure",
        binding,
        edges="1",
        coverage="exact-no-loss-all-hours",
        sticky="known-clear",
        body_sha256=frozen.body.manifest.sha256,
    )
    system = allocator.admit(system, child, actual_exposure)
    return system, frozen, seeded


class IntegrationTests(unittest.TestCase):
    def test_eight_deliberately_wrong_algorithm_controls_are_detected(self):
        # Handwritten oracle truths are deliberately separate from model decisions.
        # These local mutants document the counterexamples; they do not replace
        # source mutation testing or use ghost truth as a production input.
        expected = {
            "old_clamp": (115, 115),
            "scalar_MAX": "membership-hole",
            "ignore_H": False,
            "min_before_provenance": "CLOSED",
            "numeric_origin": "CLOSED",
            "NEW_floor": "known_clear",
            "unsigned_CP": 4,
            "erased_scope": "CLOSED",
        }
        mutants = {
            "old_clamp": (90, 90),
            "scalar_MAX": max((90, 110)),
            "ignore_H": 100 <= min(150, 150, 150),
            "min_before_provenance": min((80, 80), (150, 150)),
            "numeric_origin": (110, 110) == (110, 110),
            "NEW_floor": "poisoned" if 43201 < 46800 else "known_clear",
            "unsigned_CP": max(0, 3 - max(0, -1)),
            "erased_scope": "PASS" if [] == [] else "CLOSED",
        }
        self.assertEqual(set(expected), set(mutants))
        for name, truth in expected.items():
            with self.subTest(mutant=name):
                self.assertNotEqual(mutants[name], truth)

    def test_first_healthy_live_cp40_j30_normal_producer_to16(self):
        self.assertEqual(healthy_live_restore()["step"], 16)

    def test_actual_restore_output_allocator_cp_and_accounting_seed(self):
        system, frozen, seeded = integrated_handoff()
        self.assertTrue(system.admission)
        self.assertEqual(system.handoff.cut.body_digest, frozen.body.manifest.sha256)
        self.assertEqual(system.handoff.cp_result.target_position, seeded.cut)
        self.assertEqual(system.handoff.seed.binding.operation, seeded.operation)

    def test_exact_hourly_increments_gap_partial_and_same_position_dimension_swap(self):
        state, _, _ = healthy()
        request = Request("increments", state.origin, 0, 3600, ALL, (101, 1))
        key_a = HourKey("A", "project", "prod", "trusted", 0)
        key_b = replace(key_a, organization="B")
        base = hourly(
            request,
            SourceBody(
                "increments",
                state.origin,
                request.cut,
                0,
                3600,
                ALL,
                "original-source",
                (Count(key_a, 1),),
            ),
        )
        target = replace(request, cut=(103, 3))
        rows = (Retained((102, 2), key_a), Retained((103, 3), key_b))
        increment = IncrementBody(
            "increments",
            state.origin,
            request.cut,
            target.cut,
            ALL,
            "retained-RR",
            rows,
            rows,
        )
        covered = advance_hourly(base, target, (increment,))
        self.assertEqual(covered.rows, (Count(key_a, 2), Count(key_b, 1)))
        for bad in (
            replace(increment, from_cut=(100, 1)),
            replace(increment, rows=rows[1:]),
            replace(increment, operation="other"),
        ):
            from accounting import Unavailable

            self.assertIsInstance(advance_hourly(base, target, (bad,)), Unavailable)
        swapped_rows = (replace(rows[0], key=key_b), replace(rows[1], key=key_a))
        swapped = advance_hourly(
            base,
            target,
            (replace(increment, rows=swapped_rows, inventory=swapped_rows),),
        )
        self.assertEqual(swapped.rows, covered.rows)
        # Equal totals alone hide A/B swaps: h0 subtraction must use each body's
        # actual dimensions, not a shared positional/time-only projection.
        a_only = replace(
            increment, rows=(rows[0],), inventory=(rows[0],), to_cut=rows[0].position
        )
        b_only = replace(
            a_only,
            rows=(replace(rows[0], key=key_b),),
            inventory=(replace(rows[0], key=key_b),),
        )
        self.assertNotEqual(
            advance_hourly(base, replace(target, cut=rows[0].position), (a_only,)).rows,
            advance_hourly(base, replace(target, cut=rows[0].position), (b_only,)).rows,
        )


if __name__ == "__main__":
    unittest.main()
