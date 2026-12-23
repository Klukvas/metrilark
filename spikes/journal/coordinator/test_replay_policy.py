"""Both independent consumers must recover actual captured suffix identities."""

from __future__ import annotations
import copy
import json
import unittest
from replay_policy import accepted_identity, derive, model_case
from runtime import ROOT


class ReplayPolicyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.source = json.loads((ROOT / "evidence/promote.json").read_text())

    def test_both_checkpoint_orders_independently_add_missing_suffix(self) -> None:
        cases = derive(self.source)
        self.assertEqual(
            [
                [consumer["first_replay_added"] for consumer in case["consumers"]]
                for case in cases
            ],
            [[4, 2], [2, 4]],
        )
        self.assertTrue(
            all(
                consumer["second_replay_added"] == 0
                for case in cases
                for consumer in case["consumers"]
            )
        )
        self.assertEqual([int(row[1]) for row in cases[0]["replayed"]], [3, 4, 5, 6])

    def test_duplicate_checkpoint_order_cannot_replace_the_swapped_case(self) -> None:
        source = copy.deepcopy(self.source)
        source["checkpoint_orderings"][1] = copy.deepcopy(
            source["checkpoint_orderings"][0]
        )
        with self.assertRaises(AssertionError):
            derive(source)

    def test_wrong_later_cursor_fails_each_independent_consumer(self) -> None:
        for case in self.source["checkpoint_orderings"]:
            ch = tuple(map(int, case["ch_checkpoint"]))
            ledger = tuple(map(int, case["ledger_checkpoint"]))
            with self.subTest(ch=ch), self.assertRaises(AssertionError):
                model_case(ch, ledger, case["replayed"], max(ch, ledger))

    def test_changed_cursor_does_not_change_accepted_identity(self) -> None:
        old = self.source["checkpoint_orderings"][0]["replayed"][0]
        new = copy.deepcopy(old)
        new[0] = str(int(old[0]) + 10)
        new[1] = str(int(old[1]) + 1_000_000_000)
        self.assertEqual(accepted_identity(old), accepted_identity(new))
        self.assertNotEqual(old[:2], new[:2])
