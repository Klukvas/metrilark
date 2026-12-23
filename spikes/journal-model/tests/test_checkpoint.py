from dataclasses import replace
import unittest

from checkpoint import (
    Checkpoint,
    CheckpointStore,
    checkpoint_then_cas,
    decode,
    encode,
    lower_predicates,
)
from model_types import Closed, Origin


class CheckpointTests(unittest.TestCase):
    def setUp(self):
        self.origin = Origin("dataset", "activation", 1)
        self.bottom = Checkpoint(
            "worker", 100, self.origin, "bootstrap_bottom", None, None, 90, 0
        )

    def test_empty_and_first101_binary_roundtrip_and_before_cas(self):
        self.assertEqual(decode(encode(self.bottom), self.origin), self.bottom)
        empty = checkpoint_then_cas(CheckpointStore(self.bottom), None, self.bottom)
        self.assertEqual(empty.trace, ("checkpoint_insert", "pg_cas"))
        first = replace(self.bottom, tag="known", position=(101, 1), accepted_at=99)
        committed = checkpoint_then_cas(empty, None, first)
        self.assertEqual(decode(committed.inserted[-1], self.origin), first)
        self.assertEqual(committed.current.position, (101, 1))

    def test_missing_timestamp_does_not_invent_time(self):
        missing = replace(self.bottom, tag="restored_missing", position=(101, 1))
        self.assertEqual(decode(encode(missing), self.origin), missing)
        self.assertEqual(lower_predicates(missing), (True, False))
        self.assertEqual(lower_predicates(self.bottom), (False, False))
        self.assertEqual(
            checkpoint_then_cas(
                CheckpointStore(missing), missing.position, missing
            ).current,
            missing,
        )

    def test_bad_tags_partial_nulls_foreign_and_corrupt(self):
        for changes in (
            {"tag": "unknown"},
            {"tag": "known", "position": (101, 1)},
            {"tag": "bootstrap_bottom", "accepted_at": 10},
        ):
            with self.assertRaises(Closed):
                replace(self.bottom, **changes)
        encoded = encode(self.bottom)
        for bad in (encoded[:-1], encoded + b"extra", encoded[:4] + b"\xff\xff"):
            with self.assertRaises(Closed):
                decode(bad, self.origin)
        with self.assertRaises(Closed):
            decode(encoded, Origin("other", "activation", 1))

    def test_crash_or_failed_cas_still_has_checkpoint(self):
        crashed = checkpoint_then_cas(
            CheckpointStore(self.bottom), None, self.bottom, crash="after_insert"
        )
        self.assertEqual(crashed.trace, ("checkpoint_insert",))
        rejected = checkpoint_then_cas(
            CheckpointStore(self.bottom), (101, 1), self.bottom
        )
        self.assertEqual(rejected.trace, ("checkpoint_insert", "cas_rejected"))


if __name__ == "__main__":
    unittest.main()
