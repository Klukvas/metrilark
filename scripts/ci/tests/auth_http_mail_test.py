"""Offline coverage of the auth harness's Mailpit pagination only."""
from __future__ import annotations

import io
import json
import runpy
import unittest
import urllib.parse
from pathlib import Path
from typing import Any
from unittest.mock import patch

MODULE = runpy.run_path(str(Path(__file__).resolve().parents[1] / "auth_http.py"))


def message(ident: str, path: str = "/confirm-email", recipient: str = "owned@example.test") -> dict[str, Any]:
    return {"ID": ident, "To": [{"Address": recipient}], "Text": path + "#t=" + ident[0] * 43}


class AuthMailTests(unittest.TestCase):
    def harness(self) -> Any:
        harness = object.__new__(MODULE["Harness"])
        harness.mailpit = "http://offline.invalid"
        harness.tokens = set()
        return harness

    def read(self, pages: list[dict[str, Any]], reads: list[str], starts: list[int]) -> Any:
        letters = {item["ID"]: item for page in pages for item in page["messages"]}
        def fetch(url: str, **kwargs: Any) -> Any:
            parsed = urllib.parse.urlsplit(url)
            self.assertGreater(kwargs["timeout"], 0)
            if parsed.path.endswith("/messages"):
                query = urllib.parse.parse_qs(parsed.query)
                self.assertEqual(query["limit"], ["100"])
                start = int(query["start"][0])
                starts.append(start)
                body = pages[start // 100]
            else:
                ident = parsed.path.rsplit("/", 1)[1]
                reads.append(ident)
                body = letters[ident]
            return io.BytesIO(json.dumps(body).encode())
        return fetch

    def test_second_page_target_after_newer_other_kind(self) -> None:
        first = [message("newer", "/recover")] + [message(f"foreign-{index}", recipient="foreign@example.test") for index in range(99)]
        pages = [{"total": 101, "messages": first}, {"total": 101, "messages": [message("target")]}]
        reads, starts = [], []
        harness = self.harness()
        with patch("urllib.request.urlopen", self.read(pages, reads, starts)):
            token = harness.token("OWNED@example.test")
        self.assertEqual(token, "t" * 43)
        self.assertEqual(harness.tokens, {token})
        self.assertEqual(reads, ["newer", "target"])
        self.assertEqual(starts, [0, 100])

    def test_single_page_preserves_first_matching_letter(self) -> None:
        reads, starts = [], []
        with patch("urllib.request.urlopen", self.read([{"total": 2, "messages": [message("first"), message("second")]}], reads, starts)):
            self.assertEqual(self.harness().token("owned@example.test"), "f" * 43)
        self.assertEqual(reads, ["first"])

    def test_text_path_regex_and_poll_interval_remain_unchanged(self) -> None:
        html_only = {**message("html-only", "/other"), "HTML": "/recover#t=" + "h" * 43}
        matching = {**message("target", "/recover"), "Text": "/recover#t=" + "t" * 44}
        rows = [html_only, matching]
        reader = self.read([{"total": 2, "messages": rows}], [], [])
        helper = unittest.mock.Mock(side_effect=[[], rows])
        harness = self.harness()
        with patch.dict(MODULE["Harness"].mail_messages.__globals__, MAIL_MESSAGES=helper), \
                patch("urllib.request.urlopen", reader), patch("time.sleep") as sleep:
            token = harness.token("OWNED@example.test", "/recover")
        self.assertEqual(token, "t" * 43)
        self.assertEqual(harness.tokens, {token})
        self.assertEqual(helper.call_args_list[0].args[1], helper.call_args_list[1].args[1])
        sleep.assert_called_once_with(.15)

    def test_shifted_duplicate_is_deduplicated_and_missing_inventory_fails(self) -> None:
        first = [message(str(index)) for index in range(100)]
        pages = [{"total": 102, "messages": first}, {"total": 102, "messages": [first[-1], message("a"), message("b")]}]
        with patch("urllib.request.urlopen", self.read(pages, [], [])):
            rows = self.harness().mail_messages(float("inf"))
        self.assertEqual(len(rows), 102)
        self.assertEqual([row["ID"] for row in rows][-3:], ["99", "a", "b"])
        with patch("urllib.request.urlopen", self.read([pages[0], {"total": 101, "messages": [first[-1]]}], [], [])):
            with self.assertRaisesRegex(AssertionError, "pagination incomplete"):
                self.harness().mail_messages(float("inf"))

    def test_pagination_uses_one_deadline(self) -> None:
        pages = [{"total": 101, "messages": [message(str(index)) for index in range(100)]}]
        with patch("urllib.request.urlopen", self.read(pages, [], [])), patch("time.monotonic", side_effect=[0, 2]):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                self.harness().mail_messages(1)


if __name__ == "__main__":
    unittest.main()
