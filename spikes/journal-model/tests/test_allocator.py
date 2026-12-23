"""Independent numeric and adversarial tests for the bounded allocator MODEL."""

from dataclasses import FrozenInstanceError, replace
import unittest

import allocator as a
from model_types import Closed, Origin, min_position, validate_position


def receipt(kind: str, binding: a.Binding, **facts: str) -> a.ActorReceipt:
    return a.ActorReceipt(kind, binding, tuple(facts.items()))


def initial() -> a.System:
    parent = Origin("dataset", "activation-1", 1)
    binding = a.Binding(parent, "slot-a", "volume-a", "bootstrap", "bootstrap")
    proof = receipt("proven-new-empty-dataset", binding, namespace="never-used", rows="0")
    return a.bootstrap("dataset", "volume-a", "volume-b", proof)


def handoff_plan(system: a.System, operation: str) -> tuple:
    """Full explicitly assumed supported handoff, from current activated parent."""
    parent = a.active_meta(system)
    target = "slot-b" if parent.slot == "slot-a" else "slot-a"
    binding = a.Binding(parent.origin, target, f"volume-{operation}", f"assignment-{operation}", operation)
    marker = (parent.origin.epoch * 100) + 10
    return (
        _preparation(system, binding, marker)
        + _promotion(system, binding, marker)
        + _coordination(system, binding, marker)
    )


def _preparation(system: a.System, binding: a.Binding, marker: int) -> tuple:
    parent = a.active_meta(system)
    target = a.volume(system, binding.slot)
    backup = receipt(
        "fresh-basebackup",
        binding,
        source_activation=parent.origin.activation,
        source_phase="active",
        after_activation="yes",
        system_id=target.system_id,
        ancestry="exact-parent",
        wipe="completed",
    )
    registered = replace(
        parent,
        assignment=binding.assignment,
        target=binding.slot,
        target_incarnation=binding.incarnation,
    )
    inventory = ",".join(c.body_digest for c in system.lineage)
    copied = receipt("ancestor-copy-readback", binding, inventory=inventory, body_validation="full")
    eligible = receipt("eligible", binding, marker_lsn=str(marker))
    return (
        ("fresh_backup", lambda s: a.fresh_backup(s, backup)),
        ("register", lambda s: a.register_candidate(s, binding, parent.assignment)),
        ("registration_commit", lambda s: a.commit_registration(s, marker - 1)),
        ("postcommit_flush", lambda s: a.flush_marker(s, marker)),
        ("target_replay", lambda s: a.replay_registration(s, marker, registered)),
        ("ancestor_copy", lambda s: a.copy_ancestors(s, copied)),
        ("eligible", lambda s: a.eligible(s, eligible)),
    )


def _fixture_cut(system: a.System, binding: a.Binding, marker: int) -> a.Cut:
    parent = a.active_meta(system)
    operation = binding.operation
    body_digest = a.digest(operation)
    cut_receipt = receipt(
        "post-promotion-cut",
        binding,
        body_digest=body_digest,
        coverage="complete-all-partitions",
        highwater="monotone-verified-origin",
        catalog="stable-no-pending",
        cut_lsn=str(marker + 5),
        ancestry="all-bodies-verified",
    )
    source_origin = system.lineage[0].source_origin if system.lineage else parent.origin
    cut = a.Cut(
        binding,
        body_digest,
        source_origin,
        (90, 1),
        ((110, 2), (115, 3)),
        marker + 5,
        120,
        cut_receipt,
    )
    return cut


def _promotion(system: a.System, binding: a.Binding, marker: int) -> tuple:
    parent = a.active_meta(system)
    target = a.volume(system, binding.slot)
    inventory = ",".join(c.body_digest for c in system.lineage)
    fence = receipt(
        "writer-fence-drain",
        binding,
        fence="positive",
        pools="closed",
        sessions="drained",
        writers="closed",
        maint="held",
    )
    prepromotion = receipt("ancestor-prepromotion-readback", binding, inventory=inventory, body_validation="full")
    timeline = a.volume(system, parent.slot).timeline
    promotion = receipt(
        "verified-promotion",
        binding,
        system_id=target.system_id,
        old_timeline=str(timeline),
        new_timeline=str(timeline + 1),
        recovery="complete",
        history="verified",
        fork_lsn=str(marker),
    )
    cut = _fixture_cut(system, binding, marker)
    return (
        ("consuming", lambda s: a.consume(s, binding)),
        ("fence_drain", lambda s: a.fence_and_drain(s, fence)),
        ("ancestor_recheck", lambda s: a.verify_consuming_ancestors(s, prepromotion)),
        ("verified_promote", lambda s: a.promote(s, promotion)),
        ("post_capture", lambda s: a.freeze_cut(s, cut)),
    )


def _coordination(system: a.System, binding: a.Binding, marker: int) -> tuple:
    parent = a.active_meta(system)
    operation = binding.operation
    body_digest = a.digest(operation)
    child = Origin(parent.origin.dataset, f"activation-{operation}", parent.origin.epoch + 1)
    rebase = a.RebaseReceipt(binding, parent.origin, (150, 4), child, (115, 3), body_digest, f"cp-{operation}")
    seed = receipt(
        "verified-final-seed",
        binding,
        epoch=str(child.epoch),
        marker="committed-readback",
        quota_cursor="atomic",
        ledger_restore="completed",
    )
    exposure = receipt(
        "every-edge-exposure",
        binding,
        edges=str(len(system.lineage) + 1),
        coverage="exact-no-loss-all-hours",
        sticky="known-clear",
    )
    return (
        ("reserve", lambda s: a.reserve(s, operation)),
        ("reservation_commit", a.commit_reservation),
        ("cp_rebase", lambda s: a.cp_rebase(s, rebase)),
        ("cp_commit", a.commit_cp),
        ("cp_readback", lambda s: a.read_cp(s, rebase)),
        ("mirror_history", lambda s: a.mirror(s, rebase)),
        ("mirror_readback", lambda s: a.read_mirror(s, rebase)),
        ("publish", lambda s: a.publish(s, operation)),
        ("final_seed", lambda s: a.final_seed(s, seed)),
        ("admission11", lambda s: a.admit(s, child, exposure)),
    )


def scenario_states(system: a.System | None = None, operation: str = "fork-1") -> tuple:
    """Runner entrypoint: named immutable observations of each supported phase."""
    current = initial() if system is None else system
    states = (("initial", current),)
    for name, event in handoff_plan(current, operation):
        current = event(current)
        states += ((name, current),)
    return states


def allocator_cases() -> dict[str, object]:
    states = scenario_states()
    return {
        "phases": tuple(name for name, _ in states),
        "promotions": states[-1][1].promotion_count,
        "ddl": states[-1][1].ddl_count,
        "admission": states[-1][1].admission,
        "assumption": "external physical continuity; coherent all-observable rollback excluded",
    }


class AllocatorTests(unittest.TestCase):
    def test_checked_wide_ranges_independent_bit_blocks(self) -> None:
        expected = {
            1: (1, 1099511627776),
            2: (1099511627777, 2199023255552),
            3: (2199023255553, 3298534883328),
            8388607: (9223369837831520257, 9223370937343148032),
        }
        for epoch, pair in expected.items():
            self.assertEqual(a.bounds(epoch), pair)
            self.assertEqual(pair[0] - 1, (epoch - 1) << 40)
            self.assertEqual(pair[1], epoch << 40)
            self.assertLess(pair[1], (1 << 63) - 1)
        for invalid in (0, -1, 8388608, 1 << 100, True, 1.0):
            with self.subTest(invalid=invalid), self.assertRaises(Closed):
                a.bounds(invalid)
        for old in (1, 2, 3, 100, 8388606):
            self.assertLess(a.bounds(old)[1], a.bounds(old + 1)[0])

    def test_shared_types_reject_unknown_and_bad_values(self) -> None:
        for args in ((1, "a", 1), ("d", True, 1), ("", "a", 1), ("d", "a", True)):
            with self.assertRaises(Closed):
                Origin(*args)
        for value in ((None, 1), (True, 2), (0, 1), (1, 0), [1, 2], (1, 1 << 63)):
            with self.assertRaises(Closed):
                validate_position(value)
        self.assertIsNone(min_position((10, 1), None))
        with self.assertRaises(Closed):
            min_position()
        with self.assertRaises(FrozenInstanceError):
            initial().active_slot = "slot-b"

    def test_cache_abort_disconnect_published_offsets(self) -> None:
        system = a.connect(initial(), "cached", 4)
        system, aborted = a.nextval(system, "cached", "abort", 10)
        system = a.finish_transaction(system, "abort", False)
        system, published = a.nextval(system, "cached", "commit", 11)
        system = a.finish_transaction(system, "commit", True)
        old_session = system.sessions[0]
        self.assertEqual((aborted.seq, published.seq, old_session.cached), (1, 2, (3, 4)))
        system = scenario_states(system)[-1][1]
        system = a.connect(system, "new", 3)
        system, child = a.nextval(system, "new", "new-txn", 120)
        system = a.finish_transaction(system, "new-txn", True)
        self.assertEqual(child.seq, 1099511627777)
        self.assertLess(max(old_session.cached), child.seq)
        self.assertEqual(system.published, (published, child))
        self.assertEqual(system.published[0].origin, Origin("dataset", "activation-1", 1))
        with self.assertRaises(Closed):
            a.nextval(system, "cached", "stale", 121)
        crashed = a.crash(system)
        self.assertEqual(crashed.published, system.published)
        self.assertEqual(crashed.transactions, ())

    def test_exhaustion_and_last_band_have_no_rollover(self) -> None:
        system = a.connect(replace(initial(), sequence_next=1099511627776), "end", 3)
        system, row = a.nextval(system, "end", "last", 100)
        self.assertEqual(row.seq, 1099511627776)
        with self.assertRaises(Closed):
            a.nextval(system, "end", "overflow", 101)
        self.assertEqual(a.bounds(8388607)[1], 9223370937343148032)
        with self.assertRaises(Closed):
            a.bounds(8388607 + 1)

    def test_three_promotes_fresh_latest_after_every_activation(self) -> None:
        system = initial()
        for index in (1, 2, 3):
            states = scenario_states(system, f"fork-{index}")
            system = states[-1][1]
            self.assertEqual(system.promotion_count, index)
            self.assertEqual(system.ddl_count, index)
            self.assertEqual(a.active_meta(system).origin.epoch, index + 1)
            self.assertIsNone(a.active_meta(system).assignment)
            self.assertEqual(len(system.lineage), index)
            for _, stage in states[8:-1]:
                self.assertFalse(stage.admission)
            consumed = states[1][1].volumes[1 if index % 2 else 0].binding
            self.assertEqual(a.consume(system, consumed), system)
            with self.assertRaises(Closed):
                a.consume(system, replace(consumed, operation="reused-assignment"))
        self.assertEqual(system.lineage[0].source_origin, system.lineage[2].source_origin)
        self.assertEqual(len(set(system.used_assignments)), 3)

    def test_crash_retry_each_phase_and_no_second_promotion_ddl_restart(self) -> None:
        base = initial()
        plan = handoff_plan(base, "fork-1")
        for crash_at in range(len(plan)):
            with self.subTest(phase=plan[crash_at][0]):
                current = base
                for _, event in plan[: crash_at + 1]:
                    current = event(current)
                self.assertEqual(event(current), current)
                current = a.crash(current)
                if crash_at >= 7:
                    current = a.resume(current, "slot-b", "volume-fork-1")
                else:
                    target = current.volumes[1]
                    current = a.resume(current, target.slot, target.incarnation)
                # Staged SQL COMMITs are retried by restarting their transaction.
                if plan[crash_at][0] == "registration_commit":
                    current = plan[1][1](current)
                if plan[crash_at][0] == "reservation_commit":
                    current = plan[12][1](current)
                if plan[crash_at][0] == "cp_commit":
                    current = plan[14][1](current)
                current = plan[crash_at][1](current)
                for _, event in plan[crash_at + 1 :]:
                    current = event(current)
                self.assertTrue(current.admission)
                self.assertEqual((current.ddl_count, current.promotion_count), (1, 1))
                old_next = current.sequence_next
                for index in (10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21):
                    current = plan[index][1](current)
                self.assertEqual(current.sequence_next, old_next)
                self.assertEqual((current.ddl_count, current.promotion_count), (1, 1))

    def test_registration_commit_marker_readback_and_partial_phases(self) -> None:
        states = dict(scenario_states())
        plan = handoff_plan(initial(), "fork-1")
        with self.assertRaises(Closed):
            a.flush_marker(states["register"], 10000)
        with self.assertRaises(Closed):
            a.flush_marker(states["registration_commit"], 1)
        with self.assertRaises(Closed):
            a.replay_registration(states["postcommit_flush"], 109, a.active_meta(states["postcommit_flush"]))
        with self.assertRaises(Closed):
            a.replay_registration(
                states["postcommit_flush"],
                999,
                replace(a.active_meta(states["postcommit_flush"]), assignment="wrong"),
            )
        for name in (
            "fresh_backup",
            "register",
            "registration_commit",
            "postcommit_flush",
            "target_replay",
            "ancestor_copy",
        ):
            with self.subTest(name=name), self.assertRaises(Closed):
                plan[7][1](states[name])
        binding = states["eligible"].registration.binding
        with self.assertRaises(Closed):
            a.register_candidate(states["fresh_backup"], binding, "blind-replacement")
        self.assertEqual(plan[1][1](states["registration_commit"]), states["registration_commit"])

    def test_candidate_replacement_fence_retire_exact_cas(self) -> None:
        system = dict(scenario_states())["eligible"]
        parent = a.active_meta(system)
        old_binding = system.registration.binding
        fresh = replace(old_binding, incarnation="new-volume", assignment="new-assignment", operation="new-op")
        backup = receipt(
            "fresh-basebackup",
            fresh,
            source_activation=parent.origin.activation,
            source_phase="active",
            after_activation="yes",
            system_id="system-1",
            ancestry="exact-parent",
            wipe="completed",
        )
        with self.assertRaises(Closed):
            a.fresh_backup(system, backup)
        retired = receipt("candidate-retirement", old_binding, fence="positive", retirement="durable")
        system = a.retire_candidate(system, retired)
        system = a.fresh_backup(system, backup)
        with self.assertRaises(Closed):
            a.register_candidate(system, fresh, None)
        system = a.register_candidate(system, fresh, parent.assignment)
        system = a.commit_registration(system, 500)
        self.assertEqual(a.active_meta(system).assignment, "new-assignment")
        with self.assertRaises(Closed):
            a.consume(system, old_binding)

    def test_post_promotion_capture_pending115_and_frontier(self) -> None:
        states = dict(scenario_states())
        cut = states["post_capture"].handoff.cut
        self.assertIn((115, 3), cut.suffix)
        with self.assertRaises(Closed):
            a.freeze_cut(states["fence_drain"], cut)
        for invalid in (
            replace(cut, next_xid=115),
            replace(cut, highwater=(150, 1), suffix=()),
            replace(cut, source_origin=Origin("dataset", "sibling", 1)),
            replace(cut, suffix=((115, 3), (110, 2))),
            replace(cut, post_lsn=1),
        ):
            with self.subTest(invalid=invalid), self.assertRaises(Closed):
                a.freeze_cut(states["verified_promote"], invalid)
        self.assertFalse(states["reservation_commit"].admission)
        with self.assertRaises(Closed):
            a.reserve(states["reservation_commit"], "another-operation")

    def test_exact_cp_commit_readback_mirrors_seed_separate_gates(self) -> None:
        states = dict(scenario_states())
        result = states["cp_commit"].handoff.cp_result
        for wrong in (
            replace(result, source_position=(105, 4)),
            replace(result, target_position=(110, 2)),
            replace(result, body_digest=a.digest("wrong")),
            replace(result, source_origin=Origin("other", "foreign", 1)),
            replace(result, binding=replace(result.binding, operation="wrong")),
        ):
            with self.subTest(wrong=wrong), self.assertRaises(Closed):
                a.read_cp(states["cp_commit"], wrong)
        with self.assertRaises(Closed):
            a.read_cp(states["cp_rebase"], result)
        with self.assertRaises(Closed):
            a.mirror(states["cp_commit"], result)
        with self.assertRaises(Closed):
            a.publish(states["mirror_history"], "fork-1")
        exposure = states["admission11"].handoff.exposure
        with self.assertRaises(Closed):
            a.admit(states["publish"], result.target_origin, exposure)
        with self.assertRaises(Closed):
            a.admit(states["final_seed"], result.source_origin, exposure)
        with self.assertRaises(Closed):
            a.admit(states["final_seed"], result.target_origin, replace(exposure, facts=()))
        for source, target in (((80, 1), (80, 1)), ((105, 1), (90, 1)), (None, None)):
            expected = replace(result, source_position=source, target_position=target)
            system = a.cp_rebase(states["reservation_commit"], expected)
            self.assertEqual(a.commit_cp(system).handoff.cp_result.target_position, target)

    def test_stale_clone_sibling_missing_all_witnesses_closed(self) -> None:
        states = dict(scenario_states())
        current = states["admission11"]
        with self.assertRaises(Closed):
            a.resume(current, "slot-a", "volume-a")
        for bad in (
            replace(current.volumes[1], record="missing"),
            replace(current.volumes[1], incarnation="cloned"),
            replace(current.volumes[1], meta=None),
        ):
            corrupted = replace(current, volumes=(current.volumes[0], bad))
            with self.subTest(bad=bad), self.assertRaises(Closed):
                a.resume(corrupted, "slot-b", bad.incarnation)
        absent = replace(current, volumes=tuple(replace(v, meta=None) for v in current.volumes))
        with self.assertRaises(Closed):
            a.resume(absent, "slot-b", "volume-fork-1")
        no_body = replace(
            states["ancestor_recheck"],
            volumes=tuple(
                replace(
                    v,
                    receipts=tuple(r for r in v.receipts if r.kind != "ancestor-prepromotion-readback"),
                )
                for v in states["ancestor_recheck"].volumes
            ),
        )
        with self.assertRaises(Closed):
            handoff_plan(initial(), "fork-1")[10][1](no_body)

    def test_live_cp_pitr_does_not_rewind_or_select_large_epoch(self) -> None:
        system = scenario_states()[-1][1]
        for epoch in (1, 2, 8388607, 99999999):
            pitr = a.cp_pitr(system, epoch)
            self.assertEqual(pitr.volumes, system.volumes)
            self.assertEqual(pitr.sequence_next, system.sequence_next)
            self.assertEqual(pitr.lineage, system.lineage)
            self.assertTrue(pitr.admission)
        binding = a.Binding(Origin("dataset", "activation-1", 1), "slot-a", "volume-a", "bootstrap", "bootstrap")
        old_namespace = receipt("proven-new-empty-dataset", binding, namespace="existing-lost", rows="0")
        with self.assertRaises(Closed):
            a.bootstrap("dataset", "volume-a", "volume-b", old_namespace)

    def test_unknown_lineage_and_stale_backup_not_new_authority(self) -> None:
        initial_system = initial()
        high_meta = replace(initial_system.volumes[0].meta, origin=Origin("dataset", "chosen-large", 8388607))
        forged = replace(
            initial_system,
            volumes=(replace(initial_system.volumes[0], meta=high_meta), initial_system.volumes[1]),
        )
        with self.assertRaises(Closed):
            a.active_meta(forged)
        current = scenario_states()[-1][1]
        sibling_cut = replace(
            current.lineage[0],
            binding=replace(current.lineage[0].binding, parent=Origin("dataset", "sibling", 1)),
        )
        with self.assertRaises(Closed):
            a.active_meta(replace(current, lineage=(sibling_cut,)))
        old_receipt = dict(scenario_states())["fresh_backup"].volumes[1].backup
        with self.assertRaises(Closed):
            a.fresh_backup(
                current,
                replace(
                    old_receipt,
                    binding=replace(old_receipt.binding, slot="slot-a", incarnation="old-clone"),
                ),
            )
        # Singleton loss before fresh registration leaves no eligible rescue.
        lost = replace(current, volumes=(current.volumes[0], replace(current.volumes[1], meta=None)))
        with self.assertRaises(Closed):
            a.consume(lost, old_receipt.binding)

    def test_incoherent_partial_rollback_closed(self) -> None:
        states = dict(scenario_states())
        eligible = states["eligible"]
        for phase in ("consuming", "publish"):
            current = states[phase]
            # Host CLI record rolled back; PG handoff/meta retain later phases.
            target = replace(current.volumes[1], record="eligible")
            partial = replace(current, volumes=(current.volumes[0], target))
            with self.subTest(phase=phase), self.assertRaisesRegex(
                Closed, "^wrong recovery volume/local consuming authority lost$",
            ):
                a.resume(partial, target.slot, target.incarnation)
        # PG handoff/meta rolled back before consume; host record did not roll back.
        target = replace(eligible.volumes[1], record="consuming")
        partial = replace(eligible, volumes=(eligible.volumes[0], target))
        with self.assertRaisesRegex(
            Closed, "^stale original primary is permanently ineligible$",
        ):
            a.resume(partial, target.slot, target.incarnation)

    def test_single_pgdata_rollback_within_activation_undetected(self) -> None:
        before = a.connect(initial(), "writer")
        committed, old_row = a.nextval(before, "writer", "old-content", 101)
        committed = a.finish_transaction(committed, "old-content", True)
        # Only PG sequence/rows roll back; host CLI identity/record stays unchanged.
        rolled = replace(committed, sequence_next=before.sequence_next,
                         published=before.published, sessions=())
        self.assertEqual(rolled.volumes, committed.volumes)
        self.assertEqual(a.active_meta(rolled), a.active_meta(committed))
        resumed = a.resume(rolled, "slot-a", "volume-a")
        resumed = a.connect(resumed, "new-writer")
        resumed, reused = a.nextval(resumed, "new-writer", "different-content", 101)
        self.assertEqual(reused, old_row)  # Same activation, xid and seq can recur.
        self.assertTrue(resumed.admission)
        self.assertEqual(committed.published, (old_row,))  # Test truth, not a witness.

    def test_meta_phase_rollback_closed_before_admission(self) -> None:
        states = dict(scenario_states())
        current = states["publish"]
        saved_meta = states["mirror_readback"].volumes[1].meta
        target = replace(current.volumes[1], meta=saved_meta)
        partial = replace(current, volumes=(current.volumes[0], target))
        # Only PG meta rolls back: host active and handoff published survive.
        self.assertEqual(replace(target, meta=current.volumes[1].meta), current.volumes[1])
        self.assertEqual(saved_meta, replace(current.volumes[1].meta, phase="pending"))
        self.assertEqual((target.meta.phase, target.record, partial.handoff.phase),
                         ("pending", "active", "published"))
        exposure = states["admission11"].handoff.exposure
        seed = states["final_seed"].handoff.seed
        events = (
            ("resume", lambda s: a.resume(s, target.slot, target.incarnation)),
            ("publish", lambda s: a.publish(s, "fork-1")),
            ("final_seed", lambda s: a.final_seed(s, seed)),
            ("admit", lambda s: a.admit(s, states["publish"].handoff.child, exposure)),
        )
        for name, event in events:
            healthy = states["final_seed"] if name == "admit" else current
            rolled = replace(healthy, volumes=partial.volumes)
            self.assertFalse(rolled.admission)
            with self.subTest(entrypoint=name), self.assertRaisesRegex(
                Closed, "^published handoff requires active target meta$",
            ):
                event(rolled)
            expected = states["admission11"] if name == "admit" else (
                states["final_seed"] if name == "final_seed" else healthy
            )
            result = event(healthy)
            self.assertEqual(result, expected)
            self.assertEqual(event(result), result)
        admitted = states["admission11"]
        rolled_admitted = replace(admitted, volumes=partial.volumes)
        for name, event in events[1:]:
            with self.subTest(entrypoint=name, phase="admitted"), self.assertRaisesRegex(
                Closed, "^published handoff requires active target meta$",
            ):
                event(rolled_admitted)
            self.assertEqual(event(admitted), admitted)

    def test_identical_observations_cannot_detect_coherent_rollback(self) -> None:
        before = a.connect(initial(), "writer")
        published_state, old_row = a.nextval(before, "writer", "old", 101)
        published_state = a.finish_transaction(published_state, "old", True)
        ever_published_oracle = published_state.published  # Test truth, never model input.
        rolled_back_observation = replace(before)
        self.assertEqual(before, rolled_back_observation)
        good, good_row = a.nextval(before, "writer", "new", 102)
        rolled, reused = a.nextval(rolled_back_observation, "writer", "new", 102)
        self.assertEqual((good, good_row), (rolled, reused))
        self.assertEqual(reused.seq, ever_published_oracle[0].seq)
        self.assertNotEqual(reused.txid, old_row.txid)
        # Outside the external physical-continuity axiom; no omniscient rejection.


if __name__ == "__main__":
    unittest.main()
