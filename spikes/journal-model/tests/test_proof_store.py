"""Independent parser, resource arithmetic and immutable proof lifecycle oracles."""

import hashlib
import json
import unittest
from dataclasses import replace

from model_types import Closed, Origin
from proof_store import (
    Actor,
    Body,
    BUSINESS_KEY_COUNT,
    Cut,
    DURABILITY_STEPS,
    EMERGENCY_FREE,
    EVENT_PROJECTION_COUNT,
    FILE_LIMIT,
    Manifest,
    ProofHeader,
    ProofRow,
    ProofStore,
    STORE_LIMIT,
    STREAM_LIMIT,
    check_limits,
    digit_sum,
    full_seed_envelope,
    operation_path,
)

OP = "00000000-0000-0000-0000-000000000001"
OP2 = "00000000-0000-0000-0000-000000000002"
TIME = "2026-11-13T00:10:00.000000Z"
CATALOG = (("events_00", "2026-11-13T00:00:00.000000Z", "2026-11-13T01:00:00.000000Z"),)


def header(operation=OP):
    origin = Origin("dataset", "active-1", 1)
    return ProofHeader(operation, origin, (90, 90), 91, Cut("123", 2, 1001, 1000), CATALOG)


def actor(operation=OP):
    return Actor("journal-local-actor", 1001, 2001, operation, "restore-proof")


def capture(operation=OP, store=None):
    return (store or ProofStore()).capture(
        header(operation),
        (ProofRow((110, 110), TIME),),
        actor(operation),
        peer_uid=1001,
        peer_pid=2001,
    )


def rehash(body, chunks, *, rows=None, row_bytes=None):
    """Adversarial self-consistent hash: parser must still reject invalid body shape."""
    manifest = replace(
        body.manifest,
        byte_length=sum(map(len, chunks)),
        sha256=hashlib.sha256(b"".join(chunks)).hexdigest(),
        row_count=body.manifest.row_count if rows is None else rows,
        row_bytes=body.manifest.row_bytes if row_bytes is None else row_bytes,
    )
    return replace(body, chunks=chunks, manifest=manifest)


class ProofStoreTests(unittest.TestCase):
    def test_canonical_row_machine_checked_bytes(self):
        expected = b'["110","110","2026-11-13T00:10:00.000000Z"]\n'
        self.assertEqual(ProofRow((110, 110), TIME).encode(), expected)
        self.assertEqual(len(expected), 44)

    def test_capture_reopen_and_exact_retry(self):
        store, body = capture()
        self.assertEqual(store.reopen(OP), body)
        self.assertEqual(body.readback(), (ProofRow((110, 110), TIME),))
        retry_store, retry_body = capture(store=store)
        self.assertIs(retry_store, store)
        self.assertIs(retry_body, body)
        self.assertEqual(body.steps, DURABILITY_STEPS)

    def test_exact_retry_needs_no_new_disk_reservation(self):
        store, body = capture()
        retry, readback = store.capture(
            header(), body.readback(), actor(), peer_uid=1001, peer_pid=2001, free_bytes=0
        )
        self.assertIs(retry, store)
        self.assertEqual(readback, body)

    def test_immutable_conflicting_operation(self):
        store, _ = capture()
        with self.assertRaises(Closed):
            store.capture(
                header(), (ProofRow((115, 115), TIME),), actor(), peer_uid=1001, peer_pid=2001
            )

    def test_all_crash_prefixes_close_until_readback(self):
        for phase in DURABILITY_STEPS[:-1]:
            with self.subTest(phase=phase), self.assertRaises(Closed):
                ProofStore().capture(
                    header(), (), actor(), peer_uid=1001, peer_pid=2001, crash_after=phase
                )
        store, _ = ProofStore().capture(
            header(), (), actor(), peer_uid=1001, peer_pid=2001, crash_after="readback"
        )
        self.assertEqual(store.reopen(OP).readback(), ())

    def test_exact_cap_boundaries_without_allocating_caps(self):
        check_limits(FILE_LIMIT, STORE_LIMIT - FILE_LIMIT, EMERGENCY_FREE + FILE_LIMIT)
        check_limits(0, STORE_LIMIT, EMERGENCY_FREE, STREAM_LIMIT)
        for sizes in (
            (FILE_LIMIT + 1, 0, 10 * EMERGENCY_FREE, 1),
            (1, STORE_LIMIT, 10 * EMERGENCY_FREE, 1),
            (1, 0, EMERGENCY_FREE, 1),
            (0, 0, EMERGENCY_FREE, STREAM_LIMIT + 1),
        ):
            with self.subTest(sizes=sizes), self.assertRaises(Closed):
                check_limits(*sizes)

    def test_resource_shape_rejects_negative_bool_fraction(self):
        for value in (-1, True, 0.5):
            with self.subTest(value=value), self.assertRaises(Closed):
                check_limits(value, 0, EMERGENCY_FREE)

    def test_no_space_does_not_publish_partial_proof(self):
        store = ProofStore()
        with self.assertRaises(Closed):
            store.capture(
                header(), (), actor(), peer_uid=1001, peer_pid=2001, free_bytes=EMERGENCY_FREE
            )
        self.assertEqual(store.bodies, ())

    def test_hash_only_missing_body_is_closed(self):
        _, body = capture()
        with self.assertRaises(Closed):
            replace(body, chunks=()).readback()
        with self.assertRaises(Closed):
            ProofStore().reopen(OP)

    def test_corrupt_byte_and_truncation(self):
        _, body = capture()
        for chunks in (
            (body.chunks[0], body.chunks[1][:-1]),
            (body.chunks[0], body.chunks[1].replace(b"110", b"111", 1)),
        ):
            with self.subTest(chunks=chunks), self.assertRaises(Closed):
                replace(body, chunks=chunks).readback()

    def test_rehashed_truncated_json_and_noncanonical_decimal_closed(self):
        _, body = capture()
        for line in (
            b'["110","110","2026-11-13T00:10:00.000000Z"]',
            b'[110,"110","2026-11-13T00:10:00.000000Z"]\n',
            b'["0110","110","2026-11-13T00:10:00.000000Z"]\n',
            b'["110","110","2026-11-13T00:10:00.0Z"]\n',
        ):
            with self.subTest(line=line), self.assertRaises(Closed):
                rehash(body, (body.chunks[0], line)).readback()

    def test_rehashed_header_count_and_cut_swap_closed(self):
        _, body = capture()
        value = json.loads(body.chunks[0])
        for field, replacement in (
            ("row_count", 2),
            ("operation", OP2),
            ("cut", ["123", 3, "1001", "1000"]),
        ):
            changed = {**value, field: replacement}
            line = (json.dumps(changed, separators=(",", ":")) + "\n").encode()
            with self.subTest(field=field), self.assertRaises(Closed):
                rehash(body, (line, body.chunks[1])).readback()

    def test_count_length_digest_path_mismatch(self):
        _, body = capture()
        mutations = (
            replace(body.manifest, row_count=2),
            replace(body.manifest, row_bytes=1),
            replace(body.manifest, byte_length=1),
            replace(body.manifest, sha256="0" * 64),
            replace(body.manifest, path="/arbitrary/body"),
        )
        for manifest in mutations:
            with self.subTest(manifest=manifest), self.assertRaises(Closed):
                replace(body, manifest=manifest).readback()

    def test_capture_strict_order_uniqueness_and_above_h(self):
        for positions in (((110, 110), (100, 100)), ((110, 110), (110, 110)), ((90, 90),)):
            with self.subTest(positions=positions), self.assertRaises(Closed):
                ProofStore().capture(
                    header(),
                    (ProofRow(pos, TIME) for pos in positions),
                    actor(),
                    peer_uid=1001,
                    peer_pid=2001,
                )

    def test_wrong_dataset_origin_and_cut_expected_header(self):
        _, body = capture()
        for expected in (
            replace(header(), origin=Origin("foreign", "active-1", 1)),
            replace(header(), cut=Cut("123", 3, 1002, 1000)),
        ):
            with self.subTest(expected=expected), self.assertRaises(Closed):
                body.readback(expected)

    def test_fixed_actor_uid_pid_scope_operation(self):
        bad_actors = (
            replace(actor(), service="producer"),
            replace(actor(), uid=999),
            replace(actor(), pid=999),
            replace(actor(), operation=OP2),
            replace(actor(), scope="seed"),
        )
        for bad in bad_actors:
            with self.subTest(actor=bad), self.assertRaises(Closed):
                ProofStore().capture(header(), (), bad, peer_uid=1001, peer_pid=2001)

    def test_arbitrary_paths_and_namespaces_closed(self):
        for value in ("../../body", "/tmp/operation", "NOT-A-UUID"):
            with self.subTest(value=value), self.assertRaises(Closed):
                operation_path(value)
        for namespace in ("PGDATA", "basebackup", "CP-PITR"):
            with self.subTest(namespace=namespace), self.assertRaises(Closed):
                ProofStore(namespace=namespace).capture(
                    header(), (), actor(), peer_uid=1001, peer_pid=2001
                )

    def test_copy_all_ancestors_and_recheck_before_promote(self):
        source, body1 = capture()
        source, body2 = capture(OP2, source)
        target = source.copy_all((OP, OP2), ProofStore(), actor(), peer_uid=1001, peer_pid=2001)
        self.assertEqual(target.bodies, (body1, body2))
        broken = replace(target, bodies=(replace(body1, chunks=()), body2))
        with self.assertRaises(Closed):
            broken.reopen(OP)
        with self.assertRaises(Closed):
            source.copy_all((OP, OP2), broken, actor(), peer_uid=1001, peer_pid=2001)

    def test_copy_reserves_space_for_the_entire_inventory(self):
        source, one = capture()
        source, two = capture(OP2, source)
        enough_for_one = EMERGENCY_FREE + max(one.manifest.byte_length, two.manifest.byte_length)
        with self.assertRaises(Closed):
            source.copy_all(
                (OP, OP2),
                ProofStore(),
                actor(),
                peer_uid=1001,
                peer_pid=2001,
                free_bytes=enough_for_one,
            )
        target = source.copy_all(
            (OP, OP2),
            ProofStore(),
            actor(),
            peer_uid=1001,
            peer_pid=2001,
            free_bytes=EMERGENCY_FREE + source.byte_length,
        )
        self.assertEqual(target.bodies, source.bodies)

    def test_copy_missing_parent_partial_copy_and_hash_only_negative(self):
        source, body = capture()
        with self.assertRaises(Closed):
            source.copy_all((OP, OP2), ProofStore(), actor(), peer_uid=1001, peer_pid=2001)
        for phase in DURABILITY_STEPS[:-1]:
            with self.subTest(phase=phase), self.assertRaises(Closed):
                source.copy_all(
                    (OP,), ProofStore(), actor(), peer_uid=1001, peer_pid=2001, crash_after=phase
                )
        self.assertEqual(source.bodies, (body,))

    def test_symbolic_digit_count_matches_independent_serialization(self):
        for first, count in ((1, 0), (1, 100), (98, 8), (999, 4), (1_000_000, 50)):
            expected = sum(len(str(value)) for value in range(first, first + count))
            self.assertEqual(digit_sum(first, count), expected)
        for count in (0, 1, 9, 10, 99, 100, 1000):
            actual = sum(
                len(json.dumps([str(i), str(i), TIME], separators=(",", ":"))) + 1
                for i in range(1, count + 1)
            )
            # 38 punctuation+timestamp bytes + exactly two decimal fields.
            self.assertEqual(actual, 38 * count + 2 * digit_sum(1, count))

    def test_full_event_projection_exact_symbolic_envelope(self):
        envelope = full_seed_envelope(header())
        self.assertEqual(envelope.events, EVENT_PROJECTION_COUNT)
        self.assertEqual(envelope.business_keys_excluded, BUSINESS_KEY_COUNT)
        self.assertEqual((envelope.txid_start, envelope.seq_start), (91, 91))
        # Hand-derived histogram for91..13,824,090: full1..N, subtract1..90, add90 eight-digit values.
        expected_digits = sum(9 * 10 ** (digits - 1) * digits for digits in range(1, 8))
        expected_digits += 3_824_001 * 8
        expected_digits = expected_digits - (9 + 81 * 2) + 90 * 8
        self.assertEqual(envelope.row_bytes, 38 * 13_824_000 + 2 * expected_digits)
        self.assertGreater(envelope.body_bytes, FILE_LIMIT)
        self.assertLess(envelope.body_bytes, STORE_LIMIT)
        self.assertEqual(envelope.disposition, "CLOSED_FILE_CAP")
        self.assertEqual(envelope.emergency_free, 2 * 1024**3)

    def test_small_projection_above_asymmetric_h_matches_exact_bytes(self):
        asymmetric = replace(header(), h=(99, 999), closed_h=100)
        envelope = full_seed_envelope(asymmetric)
        self.assertEqual((envelope.txid_start, envelope.seq_start), (100, 1000))
        count = 25
        actual = sum(len(ProofRow((100 + i, 1000 + i), TIME).encode()) for i in range(count))
        expected = 38 * count + sum(len(str(100 + i)) + len(str(1000 + i)) for i in range(count))
        self.assertEqual(actual, expected)
        bottom = full_seed_envelope(replace(header(), h=None, closed_h=None))
        self.assertEqual((bottom.txid_start, bottom.seq_start), (1, 1))

    def test_timestamp_shape_and_physical_cut_validation(self):
        for value in (
            "2026-11-13T00:10:00Z",
            "2026-11-13T00:10:00.00000Z",
            "2026-11-13T00:10:00.000000+00:00",
            "2026-02-30T00:00:00.000000Z",
        ):
            with self.subTest(value=value), self.assertRaises(Closed):
                ProofRow((1, 1), value)
        for args in (("0", 1, 1, 0), ("123", 0, 1, 0), ("123", 1, 1, 2)):
            with self.subTest(args=args), self.assertRaises(Closed):
                Cut(*args)


if __name__ == "__main__":
    unittest.main()
