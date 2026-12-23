"""Offline tests of the 4-04 S15 stand check (no Docker, no stand)."""
from __future__ import annotations

import json
import runpy
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/ci/stand_billing.py"))
PAGE = "https://fake-provider.metrilark.localhost:44300"


class StandBillingTests(unittest.TestCase):
    def test_checkout_url_must_be_on_the_fake_page_origin(self) -> None:
        path = MODULE["checkout_page_path"](f"{PAGE}/checkout/fcs_01ab-c", PAGE)
        self.assertEqual(path, "/checkout/fcs_01ab-c")
        for url in ("http://127.0.0.1:9300/checkout/fcs_1", f"{PAGE}/checkout/", f"{PAGE}/checkout/a/b",
                    f"{PAGE}:1/checkout/fcs_1", f"{PAGE}/checkout/fcs_1?x=1", "None"):
            with self.subTest(url=url), self.assertRaises(RuntimeError):
                MODULE["checkout_page_path"](url, PAGE)

    def test_only_an_organization_429_is_the_stop_point(self) -> None:
        stop = MODULE["is_organization_stop"]
        self.assertTrue(stop(429, json.dumps({"code": "quota_exceeded", "scope": "organization"}).encode()))
        self.assertFalse(stop(429, json.dumps({"scope": "project"}).encode()))
        self.assertFalse(stop(429, b"not json"))
        self.assertFalse(stop(503, json.dumps({"scope": "organization"}).encode()))

    def test_waiting_fails_on_an_unexpected_status_and_on_the_budget(self) -> None:
        wait = MODULE["wait_for_event"]
        stand = Mock()
        stand.post_event.return_value = (400, b"{}")
        with self.assertRaisesRegex(RuntimeError, "answered 400"):
            wait(stand, "pk", lambda status, _: status == 202, 60, "x")
        stand.post_event.return_value = (429, b"{}")
        clock = iter([0.0, 0.0, 61.0])
        with patch.dict(wait.__globals__, {"time": Mock(monotonic=lambda: next(clock), sleep=lambda _: None)}), \
                self.assertRaisesRegex(RuntimeError, "still 429 after 60s"):
            wait(stand, "pk", lambda status, _: status == 202, 60, "x")
        stand.post_event.return_value = (202, b"{}")
        self.assertGreaterEqual(wait(stand, "pk", lambda status, _: status == 202, 60, "x"), 0)

    def test_the_budget_is_the_card_s_sixty_seconds(self) -> None:
        self.assertEqual(MODULE["ACCEPT_BUDGET_SECONDS"], 60.0)
        self.assertEqual(MODULE["TEST"], "billing_upgrade_at_stop_point_accepts_within_60s")


if __name__ == "__main__":
    unittest.main()
