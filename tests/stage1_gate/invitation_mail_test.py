"""Offline Mailpit pagination and matching-link regression scenarios."""
from __future__ import annotations

import io
import json
import runpy
import unittest
import urllib.parse
from pathlib import Path
from typing import Any
from unittest.mock import patch

MAIL = runpy.run_path(str(Path(__file__).with_name("invitation_mail.py")))


def letter(ident: str, path: str = "/invite", recipient: str = "owned@example.test") -> dict[str, Any]:
    return {"ID": ident, "To": [{"Address": recipient}], "Text": path + "#t=" + ident[0] * 43}


class InvitationPaginationTests(unittest.TestCase):
    def reader(self, pages: list[dict[str, Any]], reads: list[str], starts: list[int], *, sequential: bool = False) -> Any:
        letters = {row["ID"]: row for page in pages for row in page["messages"]}
        def fetch(url: str, **kwargs: Any) -> Any:
            parsed = urllib.parse.urlsplit(url)
            self.assertGreater(kwargs["timeout"], 0)
            if parsed.path.endswith("/messages"):
                query = urllib.parse.parse_qs(parsed.query)
                self.assertEqual(query["limit"], ["100"])
                start = int(query["start"][0])
                starts.append(start)
                body = pages[min(len(starts) - 1, len(pages) - 1)] if sequential else pages[start // 100]
            else:
                ident = parsed.path.rsplit("/", 1)[1]
                reads.append(ident)
                body = letters[ident]
            return io.BytesIO(json.dumps(body).encode())
        return fetch

    def test_second_page_target_skips_checkpoint_and_newer_other_kind(self) -> None:
        first = [letter("old"), letter("newer", "/recover")] + [letter(f"foreign-{index}", recipient="other@example.test") for index in range(98)]
        pages = [{"total": 101, "messages": first}, {"total": 101, "messages": [letter("target")]}]
        reads, starts = [], []
        with patch("urllib.request.urlopen", self.reader(pages, reads, starts)):
            selected = MAIL["token"]("http://offline.invalid", "OWNED@example.test", "/invite", frozenset({"old"}))
        self.assertEqual(selected, "t" * 43)
        self.assertEqual(reads, ["newer", "target"])
        self.assertEqual(starts, [0, 100])

    def test_shifted_pages_deduplicate_ids_preserving_first_selection(self) -> None:
        first = [letter(str(index)) for index in range(100)]
        pages = [{"total": 102, "messages": first}, {"total": 102, "messages": [first[-1], letter("a"), letter("b")]}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])):
            rows = MAIL["messages"]("http://offline.invalid")
        self.assertEqual(len(rows), 102)
        self.assertEqual([row["ID"] for row in rows][-3:], ["99", "a", "b"])

    def test_shifted_page_missing_ids_fails_explicitly(self) -> None:
        first = [letter(str(index)) for index in range(100)]
        pages = [{"total": 101, "messages": first}, {"total": 101, "messages": [first[-1]]}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])):
            with self.assertRaisesRegex(AssertionError, "pagination incomplete"):
                MAIL["messages"]("http://offline.invalid")

    def test_page_reads_share_the_token_deadline(self) -> None:
        pages = [{"total": 101, "messages": [letter(str(index)) for index in range(100)]}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])), patch("time.monotonic", side_effect=[0, 2]):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                MAIL["messages"]("http://offline.invalid", 1)

    def test_total_change_discards_partial_pass_and_checkpoint_ids_stay_ineligible(self) -> None:
        first = [letter("old")] + [letter(f"foreign-{index}", recipient="other@example.test") for index in range(99)]
        stable = [letter("old"), *first[1:], letter("target"), letter("last", recipient="other@example.test")]
        pages = [{"total": 101, "messages": first}, {"total": 102, "messages": [letter("discarded")]},
                 {"total": 102, "messages": stable[:100]}, {"total": 102, "messages": stable[100:]}]
        reads, starts = [], []
        with patch("urllib.request.urlopen", self.reader(pages, reads, starts, sequential=True)):
            selected = MAIL["token"]("http://offline.invalid", "OWNED@example.test", "/invite", frozenset({"old"}))
        self.assertEqual(selected, "t" * 43)
        self.assertEqual(starts, [0, 100, 0, 100])
        self.assertEqual(reads, ["target"])

    def test_incomplete_pass_restarts_and_recovers(self) -> None:
        first = [letter(str(index)) for index in range(100)]
        for missing in ([], [first[-1]]):
            with self.subTest(missing=bool(missing)):
                pages = [{"total": 101, "messages": first}, {"total": 101, "messages": missing},
                         {"total": 101, "messages": first}, {"total": 101, "messages": [letter("target")]}]
                starts = []
                with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
                    rows = MAIL["messages"]("http://offline.invalid")
                self.assertEqual(len(rows), 101)
                self.assertEqual(starts, [0, 100, 0, 100])

    def test_persistent_inconsistency_exhausts_original_page_budget(self) -> None:
        first = [letter(str(index)) for index in range(100)]
        for tail in ({"total": 102, "messages": [letter("shift")]}, {"total": 101, "messages": [first[-1]]}):
            with self.subTest(total=tail["total"]):
                starts = []
                pages = [{"total": 101, "messages": first}, tail] * 3
                with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
                    with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                        MAIL["messages"]("http://offline.invalid", max_pages=5)
                self.assertEqual(starts, [0, 100, 0, 100, 0])

    def test_restarts_keep_original_deadline(self) -> None:
        first = [letter(str(index)) for index in range(100)]
        pages = [{"total": 101, "messages": first}, {"total": 102, "messages": [letter("shift")]},
                 {"total": 102, "messages": first}]
        starts = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)), patch(
                "time.monotonic", side_effect=[0, 0.1, 0.2, 0.3, 0.4, 1.1]):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                MAIL["messages"]("http://offline.invalid", 1)
        self.assertEqual(starts, [0, 100, 0])


if __name__ == "__main__":
    unittest.main()
