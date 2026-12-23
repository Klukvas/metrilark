"""Pure counterexamples for review findings; every input derives from recorded facts."""

from __future__ import annotations
import copy
import json
import unittest
from runtime import ROOT
from validate import validate_one


def recorded(name: str) -> dict:
    return json.loads((ROOT / "evidence" / f"{name}.json").read_text())


class EvidenceGuardTests(unittest.TestCase):
    def test_wrong_driver_version_substring_is_rejected(self) -> None:
        data = recorded("driver")
        data["version"] = "sqlx0.8 / PostgreSQL11800060"
        with self.assertRaises(ValueError):
            validate_one("SQLX_DROP_QUERY", data)

    def test_unknown_outcome_and_nonpositive_identity_are_rejected(self) -> None:
        for changes in (
            {"outcome": "CORRUPT"},
            {"run_id": 0},
            {"run_id": -1},
            {"run_id": True},
            {"run_id": ""},
        ):
            with self.subTest(changes=changes):
                data = recorded("driver")
                data.update(changes)
                with self.assertRaises(ValueError):
                    validate_one("SQLX_DROP_QUERY", data)

    def test_empty_or_partial_ddl_inventory_never_passes(self) -> None:
        for identifier in ("DDL_ATTACH", "DDL_DETACH"):
            for cases in ([], recorded("partition-ddl")["cases"][:-1]):
                data = recorded("partition-ddl")
                data["cases"] = cases
                with (
                    self.subTest(identifier=identifier, cases=len(cases)),
                    self.assertRaises(AssertionError),
                ):
                    validate_one(identifier, data)

    def test_idle_backend_successful_commit_is_not_timeout_pass(self) -> None:
        data = recorded("sync-transaction_timeout")
        data["after_timeout_backend"] = [[None]]
        data["wire_readable_after_deadline"] = True
        self.assertEqual(validate_one("SYNC_TRANSACTION_TIMEOUT", data), "CONTRADICTED")

    def test_real_closed_wire_without_ack_is_allowed_timeout_outcome(self) -> None:
        data = recorded("sync-transaction_timeout")
        data["after_timeout_backend"] = []
        data["wire_readable_after_deadline"] = True
        data["wire"] = {
            "commands": [],
            "errors": [{"S": "FATAL", "C": "25P03"}],
            "notices": [],
            "eof": True,
        }
        self.assertEqual(validate_one("SYNC_TRANSACTION_TIMEOUT", data), "PASS")

    def test_cancel_requires_confirmed_syncrep(self) -> None:
        data = recorded("sync-cancel")
        data["precondition"][0][1] = "ClientRead"
        with self.assertRaises(AssertionError):
            validate_one("SYNC_CANCEL", data)

    def test_post_release_warning_is_not_statement_timeout_success(self) -> None:
        data = recorded("sync-statement_timeout")
        data["wire"]["notices"] = copy.deepcopy(
            recorded("sync-cancel")["wire"]["notices"]
        )
        self.assertEqual(validate_one("SYNC_STATEMENT_TIMEOUT", data), "CONTRADICTED")
