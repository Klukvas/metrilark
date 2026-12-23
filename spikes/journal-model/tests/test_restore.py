"""Handwritten restore oracles: these expected floors do not call the implementation."""

import unittest
from dataclasses import replace

from model_types import Closed, Origin
from proof_store import ProofRow, ProofStore
from restore import (
    CleanupRequest,
    ConsumerPosition,
    Highwater,
    Partition,
    ProcessingCycle,
    Snapshot,
    classify_raw,
    cleanup_allowed,
    directed_cases,
    fixture_cut,
    freeze,
    processing_cas,
    rebase_chain,
    rebase_consumers,
    rebase_position,
    verify_chain,
)

TIME = "2026-11-13T00:10:00.000000Z"


def snapshot_for(edge, rows=None):
    values = edge.suffix if rows is None else rows
    partition = Partition(
        "events_00", "2026-11-13T00:00:00.000000Z", "2026-11-13T01:00:00.000000Z", values
    )
    catalog = (partition.catalog_entry,)
    return Snapshot(
        edge.parent,
        edge.highwater,
        (partition,),
        edge.physical.post_cut,
        edge.physical.post_cut,
        catalog,
        catalog,
    )


def consumer(edge, name, position, origin=None):
    return ConsumerPosition(
        name, origin or edge.parent, None if position is None else (position, position)
    )


def three_forks(exposure=True):
    one, store = fixture_cut()
    two, store = fixture_cut(
        origin=one.child,
        suffix=(110,),
        prior_chain=(one,),
        store=store,
        operation_number=2,
        next_xid=130,
        with_exposure=exposure,
    )
    three, store = fixture_cut(
        origin=two.child,
        suffix=(110,),
        prior_chain=(one, two),
        store=store,
        operation_number=3,
        next_xid=140,
    )
    return (one, two, three), store


def cleanup(
    edge,
    *,
    h=None,
    value=110,
    journal=150,
    ledger=150,
    sampler=150,
    paused=False,
    break_glass=False,
    chain=None
):
    return CleanupRequest(
        edge.child,
        ProofRow((value, value), TIME),
        "2026-11-13T01:00:00.000000Z",
        "2026-11-13T02:00:00.000000Z",
        consumer(edge, "worker", journal, edge.child),
        consumer(edge, "ledger_history", ledger, edge.child),
        consumer(edge, "sampler", sampler, edge.child),
        h or edge.highwater,
        (edge,) if chain is None else chain,
        paused,
        break_glass,
        "2026-11-13T01:40:00.000000Z",
    )


class RestoreTests(unittest.TestCase):
    def test_handwritten_piecewise_p80_p105_p150(self):
        edge, store = fixture_cut()
        for source, expected in ((80, 80), (90, 90), (105, 90), (110, 110), (150, 110)):
            with self.subTest(source=source):
                result, receipt = rebase_position(consumer(edge, "ledger", source), edge, store)
                self.assertEqual(result.position, (expected, expected))
                self.assertEqual(receipt.source_position, (source, source))
                self.assertEqual(receipt.target_position, (expected, expected))
                self.assertEqual(receipt.body_sha256, edge.body.manifest.sha256)
                self.assertEqual(receipt.consumer, "ledger")
                self.assertEqual(receipt.operation, edge.operation)

    def test_independent_ch_ledger_then_min_usage_preserved(self):
        edge, store = fixture_cut()
        usage = (("organization-A", 1100), ("organization-B", -10))
        result = rebase_consumers(
            consumer(edge, "clickhouse", 105), consumer(edge, "ledger", 150), usage, (edge,), store
        )
        self.assertEqual(result.clickhouse.position, (90, 90))
        self.assertEqual(result.ledger.position, (110, 110))
        self.assertEqual(result.worker.position, (90, 90))
        self.assertIs(result.ledger_usage, usage)
        # Old clamp-to-C would reapply already-accounted survivor110 to ledger150.
        self.assertNotEqual(result.ledger.position, edge.highwater.position)
        self.assertEqual(
            tuple(receipt.consumer for receipt in result.receipts), ("clickhouse", "ledger")
        )

    def test_min_before_proof_cannot_hide_foreign_sibling_numerics(self):
        edge, store = fixture_cut()
        for bad_origin in (
            Origin("foreign-dataset", edge.parent.activation, 1),
            Origin(edge.parent.dataset, "sibling", 1),
            edge.child,
        ):
            for position in (None, 80, 150):
                with self.subTest(origin=bad_origin, position=position), self.assertRaises(Closed):
                    rebase_consumers(
                        consumer(edge, "clickhouse", 80),
                        consumer(edge, "ledger", position, bad_origin),
                        (),
                        (edge,),
                        store,
                    )

    def test_below_h_does_not_force_advance_or_invent_timestamp(self):
        edge, store = fixture_cut()
        result, _ = rebase_position(consumer(edge, "clickhouse", 80), edge, store)
        self.assertEqual(result.position, (80, 80))
        self.assertIsNone(result.accepted_at)
        self.assertNotEqual(result.position, (90, 90))

    def test_empty_suffix_rebases_above_h_to_h(self):
        edge, store = fixture_cut(suffix=())
        result, _ = rebase_position(consumer(edge, "ledger", 150), edge, store)
        self.assertEqual(result.position, (90, 90))
        self.assertEqual(edge.restore_floor, (90, 90))

    def test_verified_bottom_not_unknown_and_first101(self):
        edge, store = fixture_cut(h=None, suffix=(101,), next_xid=102)
        bottom, receipt = rebase_position(consumer(edge, "ledger", None), edge, store)
        self.assertIsNone(bottom.position)
        self.assertIsNone(receipt.source_position)
        first, _ = rebase_position(consumer(edge, "ledger", 101), edge, store)
        self.assertEqual(first.position, (101, 101))
        self.assertEqual(tuple(row.position for row in edge.suffix), ((101, 101),))
        empty, empty_store = fixture_cut(h=None, suffix=(), next_xid=101)
        result, _ = rebase_position(consumer(empty, "ledger", None), empty, empty_store)
        self.assertIsNone(result.position)

    def test_actual_empty_attached_catalog_has_explicit_verified_bottom(self):
        edge, _ = fixture_cut(h=None, suffix=(), next_xid=101)
        snapshot = replace(snapshot_for(edge), partitions=(), start_catalog=(), end_catalog=())
        frozen, store = freeze(snapshot, edge.physical, (), ProofStore(), edge.exposure)
        self.assertIsNone(frozen.highwater.position)
        self.assertEqual(frozen.body.manifest.header.catalog, ())
        self.assertEqual(store.reopen(edge.operation).readback(), ())

    def test_unproved_bottom_empty_retained_table_does_not_bootstrap(self):
        edge, _ = fixture_cut()
        for highwater in (
            Highwater(edge.parent, None, None, None),
            Highwater(edge.parent, None, None, None, "count=0"),
            Highwater(edge.parent, (90, 90), 91, None),
        ):
            with self.subTest(highwater=highwater), self.assertRaises(Closed):
                highwater.validate()

    def test_h150_rewind50_processed80_keeps_h150_and_origin(self):
        edge, _ = fixture_cut(h=150, suffix=(), next_xid=151)
        original_h = edge.highwater
        cycle = ProcessingCycle(
            "replayed-cas80-after-J50",
            edge.parent,
            (50, 50),
            (80, 80),
            81,
            (ProofRow((80, 80), TIME),),
            ((80, 80),),
        )
        result = processing_cas(original_h, cycle)
        self.assertIs(result, original_h)
        self.assertEqual(result.position, (150, 150))
        self.assertEqual(result.closed_h, 151)
        self.assertEqual(result.origin, original_h.origin)
        # Retained100 lies inside original H even though current journal cursor is80.
        self.assertGreater(result.position, (100, 100))

    def test_child_frontier_must_exceed_h_even_if_suffix_empty(self):
        with self.assertRaises(Closed):
            fixture_cut(h=150, suffix=(), next_xid=120)
        edge, _ = fixture_cut(h=150, suffix=(), next_xid=151)
        self.assertEqual(edge.physical.next_xid, 151)

    def test_child_frontier_must_exceed_every_survivor(self):
        for frontier in (100, 110, 115):
            with self.subTest(frontier=frontier), self.assertRaises(Closed):
                fixture_cut(suffix=(110, 115), next_xid=frontier)

    def test_post115_absent_pre_snapshot_is_in_authoritative_cut(self):
        precut, _ = fixture_cut(suffix=(110,))
        post_snapshot = snapshot_for(
            precut, (ProofRow((110, 110), TIME), ProofRow((115, 115), TIME))
        )
        source_rows = tuple(
            sorted(
                (*precut.exposure.rows, ProofRow((115, 115), TIME)), key=lambda row: row.position
            )
        )
        exposure = replace(
            precut.exposure,
            rows=source_rows,
            retained_rows=post_snapshot.rows(),
            row_count=len(source_rows),
        )
        post, store = freeze(post_snapshot, precut.physical, (), ProofStore(), exposure)
        self.assertEqual(tuple(row.position for row in post.suffix), ((110, 110), (115, 115)))
        # A stale pre-cut would mark115 lost. Authoritative POST proof preserves it.
        raw115 = ProofRow((115, 115), TIME)
        self.assertEqual(classify_raw(raw115, post.parent, (post,), store), "PRESERVE_SURVIVOR")

    def test_exact_operation_cannot_swap_physical_assignment_receipt(self):
        edge, store = fixture_cut()
        changed = replace(edge.physical, assignment="other-assignment")
        with self.assertRaises(Closed):
            freeze(snapshot_for(edge), changed, (), store, edge.exposure)
        with self.assertRaises(Closed):
            replace(edge, physical=changed).verify(store)

    def test_original_processing_cycle_origin_horizon_position_binding(self):
        edge, _ = fixture_cut()
        highwater = edge.highwater
        for changed in (
            replace(highwater, origin=edge.child),
            replace(highwater, closed_h=999),
            replace(highwater, position=(80, 80)),
            replace(highwater, cycle=None),
        ):
            with self.subTest(certificate=changed), self.assertRaises(Closed):
                changed.validate()

    def test_pre_promotion_receipt_and_active_pools_denied(self):
        edge, _ = fixture_cut()
        physical = replace(edge.physical, phases=edge.physical.phases[:3])
        with self.assertRaises(Closed):
            freeze(snapshot_for(edge), physical, (), ProofStore())
        with self.assertRaises(Closed):
            freeze(
                replace(snapshot_for(edge), active_sessions=("cached-writer",)),
                edge.physical,
                (),
                ProofStore(),
            )

    def test_catalog_cut_pending_detach_identity_drift_close(self):
        edge, _ = fixture_cut()
        snapshot = snapshot_for(edge)
        variants = (
            replace(snapshot, end_catalog=()),
            replace(snapshot, start_catalog=()),
            replace(snapshot, pending_detach=("events_00",)),
            replace(snapshot, end_cut=replace(snapshot.end_cut, flush_lsn=2000)),
            replace(snapshot, origin=Origin("foreign", "activation-1", 1)),
            replace(snapshot, open_xids=(100,)),
        )
        for changed in variants:
            with self.subTest(changed=changed), self.assertRaises(Closed):
                freeze(changed, edge.physical, (), ProofStore())

    def test_scan_all_partitions_no_accepted_at_pruning(self):
        edge, _ = fixture_cut(suffix=(110,))
        old_row = ProofRow((115, 115), "2026-11-12T00:10:00.000000Z")
        old = Partition(
            "events_old", "2026-11-12T00:00:00.000000Z", "2026-11-12T01:00:00.000000Z", (old_row,)
        )
        snapshot = snapshot_for(edge)
        parts = (*snapshot.partitions, old)
        catalog = tuple(part.catalog_entry for part in parts)
        frozen, _ = freeze(
            replace(snapshot, partitions=parts, start_catalog=catalog, end_catalog=catalog),
            edge.physical,
            (),
            ProofStore(),
        )
        self.assertEqual(tuple(row.position for row in frozen.suffix), ((110, 110), (115, 115)))
        self.assertEqual(frozen.body.manifest.header.catalog, catalog)

    def test_wrong_partition_timestamp_and_duplicate_row_close(self):
        edge, _ = fixture_cut()
        snapshot = snapshot_for(edge)
        bad_row = ProofRow((110, 110), "2026-11-12T00:10:00.000000Z")
        bad_partition = replace(snapshot.partitions[0], rows=(bad_row,))
        with self.assertRaises(Closed):
            freeze(replace(snapshot, partitions=(bad_partition,)), edge.physical, (), ProofStore())
        with self.assertRaises(Closed):
            freeze(snapshot_for(edge, edge.suffix * 2), edge.physical, (), ProofStore())

    def test_original_open100_forbids_processed_max110(self):
        edge, _ = fixture_cut()
        cycle = ProcessingCycle(
            "bad-max",
            edge.parent,
            (90, 90),
            (110, 110),
            111,
            (ProofRow((110, 110), TIME),),
            ((110, 110),),
            (100,),
        )
        with self.assertRaises(Closed):
            Highwater(edge.parent, (110, 110), 111, cycle).validate()

    def test_original_cycle_skipped100_cannot_certify_prefix110(self):
        edge, _ = fixture_cut()
        cycle = ProcessingCycle(
            "skipped-row",
            edge.parent,
            (90, 90),
            (110, 110),
            111,
            (ProofRow((100, 100), TIME), ProofRow((110, 110), TIME)),
            ((110, 110),),
        )
        with self.assertRaises(Closed):
            cycle.validate()

    def test_mixed100_hole_is_membership_loss_not_new_prefix110(self):
        edge, store = fixture_cut(suffix=(110,))
        raw100 = ProofRow((100, 100), TIME)
        self.assertEqual(classify_raw(raw100, edge.parent, (edge,), store), "LOST_EXACT_MEMBERSHIP")
        self.assertEqual(edge.highwater.position, (90, 90))
        result, _ = rebase_position(consumer(edge, "ledger", 105), edge, store)
        self.assertEqual(result.position, (90, 90))
        unproved = replace(edge, exposure=None)
        with self.assertRaises(Closed):
            classify_raw(raw100, edge.parent, (unproved,), store)

    def test_unobserved_raw_or_cursor_outside_exposure_is_unknown_not_loss(self):
        edge, store = fixture_cut()
        with self.assertRaises(Closed):
            classify_raw(ProofRow((200, 200), TIME), edge.parent, (edge,), store)
        with self.assertRaises(Closed):
            rebase_position(consumer(edge, "ledger", 200), edge, store)

    def test_actual_retention_loss_above_h_closes_instead_of_claiming_lost_tail(self):
        edge, _ = fixture_cut()
        snapshot = replace(snapshot_for(edge), cleanup_history=(ProofRow((100, 100), TIME),))
        with self.assertRaises(Closed):
            freeze(snapshot, edge.physical, (), ProofStore(), edge.exposure)
        # Replayed cleanup below certified H is legal and does not erase proof bodies.
        snapshot = replace(snapshot_for(edge), cleanup_history=(ProofRow((80, 80), TIME),))
        frozen, store = freeze(snapshot, edge.physical, (), ProofStore(), edge.exposure)
        self.assertEqual(frozen.body, store.reopen(edge.operation))

    def test_raw_le_h_never_deleted_even_missing_journal_row(self):
        edge, store = fixture_cut()
        for value in (1, 80, 90):
            with self.subTest(value=value):
                self.assertEqual(
                    classify_raw(ProofRow((value, value), TIME), edge.parent, (edge,), store),
                    "PRESERVE_CERTIFIED_PREFIX",
                )

    def test_wrong_raw_origin_or_timestamp_no_positive_classification(self):
        edge, store = fixture_cut()
        with self.assertRaises(Closed):
            classify_raw(
                ProofRow((110, 110), TIME), Origin("other", "activation-1", 1), (edge,), store
            )
        with self.assertRaises(Closed):
            classify_raw(
                ProofRow((110, 110), "2026-11-13T00:11:00.000000Z"), edge.parent, (edge,), store
            )

    def test_unknown_exposure_no_retention_or_parent_inventory_fallback(self):
        edge, store = fixture_cut(with_exposure=False)
        with self.assertRaises(Closed):
            rebase_position(consumer(edge, "ledger", 150), edge, store)
        with self.assertRaises(TypeError):
            freeze(snapshot_for(edge), edge.physical, (), store, parent_inventory=())
        with self.assertRaises(Closed):
            classify_raw(ProofRow((150, 150), TIME), edge.parent, (edge,), store)

    def test_three_forks_inherit_original_h_and_rewind_compose(self):
        chain, store = three_forks()
        self.assertTrue(all(edge.highwater is chain[0].highwater for edge in chain))
        for value, expected in ((80, 80), (105, 90), (150, 110)):
            with self.subTest(value=value):
                target, receipts = rebase_chain(consumer(chain[0], "ledger", value), chain, store)
                self.assertEqual(target.position, (expected, expected))
                self.assertEqual(target.origin, chain[-1].child)
                self.assertEqual(len(receipts), 3)
                self.assertEqual(len(receipts[-1].path), 3)
                self.assertEqual(receipts[1].source_position, receipts[0].target_position)
        # Cursor80 remains below inherited H90 over all three forks.
        self.assertEqual(chain[-1].highwater.origin, chain[0].parent)

    def test_three_forks_missing_ancestor_body_closes(self):
        chain, store = three_forks()
        broken = replace(store, bodies=store.bodies[1:])
        with self.assertRaises(Closed):
            rebase_chain(consumer(chain[0], "ledger", 150), chain, broken)

    def test_three_forks_corrupt_ancestor_and_skipped_or_sibling_edge(self):
        chain, store = three_forks()
        corrupt = replace(store.bodies[0], chunks=())
        broken = replace(store, bodies=(corrupt, *store.bodies[1:]))
        with self.assertRaises(Closed):
            verify_chain(chain, broken, chain[0].parent, chain[-1].child)
        for path in (
            (chain[0], chain[2]),
            tuple(reversed(chain)),
            (replace(chain[0], child=Origin("dataset", "sibling", 2)), *chain[1:]),
        ):
            with self.subTest(path=path), self.assertRaises(Closed):
                verify_chain(path, store, chain[0].parent, chain[-1].child)

    def test_lost_row_and_marker_at_middle_fork_unknown_despite_new_health(self):
        chain, store = three_forks(exposure=False)
        self.assertIsNone(chain[1].exposure)
        self.assertIsNotNone(chain[2].exposure)
        with self.assertRaises(Closed):
            rebase_chain(consumer(chain[0], "ledger", 150), chain, store)
        with self.assertRaises(Closed):
            classify_raw(ProofRow((150, 150), TIME), chain[0].parent, chain, store)

    def test_exposure_every_edge_wrong_scope_count_min_and_previous_floor(self):
        edge, store = fixture_cut()
        proof = edge.exposure
        bad_proofs = (
            replace(proof, source=edge.child),
            replace(proof, row_count=0),
            replace(proof, minimum_accepted_at=None),
            replace(proof, continuity="unknown"),
            replace(proof, previous_floor="2026-11-13T00:11:00.000000Z"),
        )
        for bad in bad_proofs:
            with self.subTest(proof=bad), self.assertRaises(Closed):
                rebase_position(consumer(edge, "ledger", 150), replace(edge, exposure=bad), store)

    def test_asymmetric_consumer_origins_take_independent_remaining_paths(self):
        chain, store = three_forks()
        ch = consumer(chain[0], "clickhouse", 105)
        ledger = consumer(chain[1], "ledger", 110)
        result = rebase_consumers(ch, ledger, (("usage", 110),), chain, store)
        self.assertEqual(result.clickhouse.position, (90, 90))
        self.assertEqual(result.ledger.position, (110, 110))
        self.assertEqual(result.worker.position, (90, 90))
        self.assertEqual(len(result.receipts), 5)

    def test_exposure_wrong_actual_post_cut_or_retained_rows_closes(self):
        edge, store = fixture_cut()
        for bad in (
            replace(edge.exposure, post_cut=replace(edge.physical.post_cut, flush_lsn=2000)),
            replace(edge.exposure, retained_rows=()),
            replace(edge.exposure, from_position=(80, 80)),
        ):
            with self.subTest(proof=bad), self.assertRaises(Closed):
                rebase_position(consumer(edge, "ledger", 150), replace(edge, exposure=bad), store)
        with self.assertRaises(TypeError):
            rebase_position(consumer(edge, "ledger", 150), edge, store, require_exposure=False)

    def test_cleanup_restorefloor110_h90_denied_even_breakglass_unpause_aged(self):
        edge, store = fixture_cut()
        self.assertEqual(edge.restore_floor, (110, 110))
        for paused in (False, True):
            for break_glass in (False, True):
                with self.subTest(paused=paused, break_glass=break_glass):
                    request = cleanup(edge, paused=paused, break_glass=break_glass)
                    self.assertFalse(cleanup_allowed(request, store))
        # Next capture keeps stalled110 because only H90 is processed.
        next_edge, _ = fixture_cut(
            origin=edge.child,
            prior_chain=(edge,),
            store=store,
            operation_number=2,
            suffix=(110,),
            next_xid=130,
        )
        self.assertEqual(tuple(row.position for row in next_edge.suffix), ((110, 110),))

    def test_cleanup_actual_processed_h110_now_allows_only_bounded_rows(self):
        edge, store = fixture_cut()
        cycle = ProcessingCycle(
            "actual-child-processing",
            edge.child,
            (90, 90),
            (110, 110),
            111,
            (ProofRow((110, 110), TIME),),
            ((110, 110),),
        )
        advanced = Highwater(edge.child, (110, 110), 111, cycle)
        request = cleanup(edge, h=advanced, chain=())
        self.assertTrue(cleanup_allowed(request, store))
        self.assertFalse(cleanup_allowed(replace(request, row=ProofRow((111, 111), TIME)), store))

    def test_cleanup_every_cursor_and_h_bound(self):
        edge, store = fixture_cut()
        self.assertTrue(cleanup_allowed(cleanup(edge, value=80), store))
        for kwargs in ({"journal": 70}, {"ledger": 70}, {"sampler": 70}, {"sampler": None}):
            with self.subTest(kwargs=kwargs):
                self.assertFalse(cleanup_allowed(cleanup(edge, value=80, **kwargs), store))

    def test_cleanup_pause_five_minutes_and_fifteen_minute_ledger_history(self):
        edge, store = fixture_cut()
        request = cleanup(edge, value=80)
        variants = (
            replace(request, paused=True),
            replace(request, ledger_history_at=None),
            replace(request, ledger_history_at="2026-11-13T01:46:00.000000Z"),
            replace(request, partition_closed_at="2026-11-13T01:56:00.000000Z"),
        )
        for changed in variants:
            with self.subTest(changed=changed):
                self.assertFalse(cleanup_allowed(changed, store))
        self.assertTrue(
            cleanup_allowed(
                replace(
                    request,
                    ledger_history_at="2026-11-13T01:45:00.000000Z",
                    partition_closed_at="2026-11-13T01:55:00.000000Z",
                ),
                store,
            )
        )

    def test_cleanup_unknown_highwater_chain_or_foreign_cursor_close(self):
        chain, store = three_forks()
        request = cleanup(chain[-1], value=80, chain=chain)
        self.assertTrue(cleanup_allowed(request, store))
        for changed in (
            replace(request, chain=chain[1:]),
            replace(request, sampler=consumer(chain[-1], "sampler", 150, chain[0].parent)),
        ):
            with self.subTest(changed=changed), self.assertRaises(Closed):
                cleanup_allowed(changed, store)

    def test_cleanup_bootstrap_bottom_never_deletes(self):
        edge, store = fixture_cut(h=None, suffix=(101,), next_xid=102)
        self.assertFalse(cleanup_allowed(cleanup(edge, value=101), store))

    def test_rebase_receipts_are_operation_consumer_and_body_bound(self):
        edge, store = fixture_cut()
        _, ledger = rebase_position(consumer(edge, "ledger", 150), edge, store)
        _, clickhouse = rebase_position(consumer(edge, "clickhouse", 150), edge, store)
        self.assertNotEqual(ledger.digest, clickhouse.digest)
        self.assertEqual(ledger.source_origin, edge.parent)
        self.assertEqual(ledger.target_origin, edge.child)
        self.assertEqual(ledger.path, (edge.operation,))

    def test_directed_api_has_independent_expected_values(self):
        cases = dict(directed_cases())
        self.assertEqual(cases["p80/p105/p150"], ((80, 80), (90, 90), (110, 110)))
        self.assertIsNone(cases["bottom"])
        self.assertEqual(cases["proof_rows"], 1)


if __name__ == "__main__":
    unittest.main()
