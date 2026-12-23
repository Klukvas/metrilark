"""Offline pagination and original CI mail selection regression scenarios."""
from __future__ import annotations

import io
import json
import runpy
import subprocess
import sys
import unittest
import urllib.parse
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

CI = Path(__file__).resolve().parents[1]
MAIL = runpy.run_path(str(CI / "mailpit_pages.py"))
TENANCY = runpy.run_path(str(CI / "tenancy_http.py"))
INVITATIONS = runpy.run_path(str(CI / "tenancy_invitations_http.py"))
DELETION = runpy.run_path(str(CI / "tenancy_deletion_http.py"))
PROJECT = runpy.run_path(str(CI / "project_deletion_http.py"))


def message(ident: str, subject: str = "unrelated", recipient: str = "owned@example.test",
            text: str = "") -> dict[str, Any]:
    return {"ID": ident, "Subject": subject, "To": [{"Address": recipient}], "Text": text}


class MailFixture(unittest.TestCase):
    def harness(self) -> Any:
        return SimpleNamespace(mailpit="http://offline.invalid", origin="http://owned.invalid", tokens=set())

    def reader(self, pages: list[dict[str, Any]], reads: list[str], starts: list[int],
               timeouts: list[float] | None = None, *, sequential: bool = False) -> Any:
        letters = {row["ID"]: row for page in pages for row in page["messages"]}
        responses = iter(pages)

        def fetch(url: str, **kwargs: Any) -> Any:
            parsed = urllib.parse.urlsplit(url)
            self.assertGreater(kwargs["timeout"], 0)
            self.assertLessEqual(kwargs["timeout"], 3)
            if timeouts is not None:
                timeouts.append(kwargs["timeout"])
            if parsed.path == "/api/v1/messages":
                query = urllib.parse.parse_qs(parsed.query)
                start, limit = int(query["start"][0]), int(query["limit"][0])
                starts.append(start)
                body = next(responses) if sequential else pages[start // limit]
            else:
                self.assertTrue(parsed.path.startswith("/api/v1/message/"))
                ident = parsed.path.rsplit("/", 1)[1]
                reads.append(ident)
                body = letters[ident]
            return io.BytesIO(json.dumps(body).encode())

        return fetch

    def second_page(self, target: list[dict[str, Any]]) -> list[dict[str, Any]]:
        first = [message(f"foreign-{index}", recipient="foreign@example.test") for index in range(100)]
        total = len(first) + len(target)
        return [{"total": total, "messages": first}, {"total": total, "messages": target}]


class PaginationTests(MailFixture):
    def test_second_page_preserves_index_order(self) -> None:
        starts: list[int] = []
        pages = self.second_page([message("target"), message("older")])
        with patch("urllib.request.urlopen", self.reader(pages, [], starts)):
            rows = MAIL["messages"]("http://offline.invalid")
        self.assertEqual([row["ID"] for row in rows][-2:], ["target", "older"])
        self.assertEqual(starts, [0, 100])

    def test_shifted_pages_preserve_first_seen_id_and_payload(self) -> None:
        first = [message(str(index)) for index in range(100)]
        shifted = message("99", text="different payload")
        pages = [{"total": 102, "messages": first},
                 {"total": 102, "messages": [shifted, message("a"), message("b")]}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])):
            rows = MAIL["messages"]("http://offline.invalid")
        self.assertEqual(len(rows), 102)
        self.assertEqual([row["ID"] for row in rows][-3:], ["99", "a", "b"])
        self.assertEqual(rows[99]["Text"], "")

    def test_duplicate_ids_cannot_hide_incomplete_total(self) -> None:
        first = [message(str(index)) for index in range(100)]
        pages = [{"total": 101, "messages": first}, {"total": 101, "messages": [first[-1]]}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])):
            with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                MAIL["messages"]("http://offline.invalid")

    def test_duplicate_within_page_keeps_first_payload_and_position(self) -> None:
        rows = [message("first", text="original"), message("second"), message("first", text="changed")]
        with patch("urllib.request.urlopen", self.reader([{"total": 2, "messages": rows}], [], [])):
            selected = MAIL["messages"]("http://offline.invalid")
        self.assertEqual([row["ID"] for row in selected], ["first", "second"])
        self.assertEqual(selected[0]["Text"], "original")

    def test_shrinking_total_cannot_hide_previously_advertised_ids(self) -> None:
        pages = [{"total": 3, "messages": [message("a"), message("b")]},
                 {"total": 2, "messages": []}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])):
            with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                MAIL["messages"]("http://offline.invalid", page_size=2)

    def test_empty_page_before_total_fails_explicitly(self) -> None:
        with patch("urllib.request.urlopen", self.reader([{"total": 5, "messages": []}], [], [])):
            with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                MAIL["messages"]("http://offline.invalid")

    def test_growing_total_restarts_then_returns_only_stable_pass(self) -> None:
        pages = [{"total": 3, "messages": [message("old"), message("a", text="stale")]},
                 {"total": 4, "messages": [message("c"), message("d")]},
                 {"total": 4, "messages": [message("a", text="fresh"), message("b")]},
                 {"total": 4, "messages": [message("c"), message("d")]}]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
            rows = MAIL["messages"]("http://offline.invalid", page_size=2, max_pages=4)
        self.assertEqual(starts, [0, 2, 0, 2])
        self.assertEqual([row["ID"] for row in rows], ["a", "b", "c", "d"])
        self.assertEqual(rows[0]["Text"], "fresh")

    def test_continuously_growing_total_exhausts_cumulative_page_budget(self) -> None:
        pages = [{"total": total, "messages": [message(str(total))]} for total in range(2, 8)]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
            with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                MAIL["messages"]("http://offline.invalid", deadline=float("inf"), page_size=1, max_pages=6)
        self.assertEqual(starts, [0, 1, 0, 1, 0, 1])

    def test_continuously_growing_total_keeps_original_deadline(self) -> None:
        pages = [{"total": total, "messages": [message(str(total))]} for total in range(2, 6)]
        starts: list[int] = []
        timeouts: list[float] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, timeouts, sequential=True)), \
                patch("time.monotonic", side_effect=[0, .1, .2, .3, .4, .5, .6, .7, 1]):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                MAIL["messages"]("http://offline.invalid", deadline=1, page_size=1)
        self.assertEqual(starts, [0, 1, 0, 1])
        self.assertEqual(timeouts, [1, .8, .6, .4])

    def test_shrinking_total_restarts_without_retaining_old_ids(self) -> None:
        pages = [{"total": 3, "messages": [message("old"), message("stale")]},
                 {"total": 2, "messages": []},
                 {"total": 2, "messages": [message("a"), message("b")]}]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
            rows = MAIL["messages"]("http://offline.invalid", page_size=2, max_pages=3)
        self.assertEqual(starts, [0, 2, 0])
        self.assertEqual([row["ID"] for row in rows], ["a", "b"])

    def test_duplicate_missing_ids_retry_can_recover(self) -> None:
        pages = [{"total": 3, "messages": [message("old"), message("stale")]},
                 {"total": 3, "messages": [message("stale")]},
                 {"total": 3, "messages": [message("a"), message("b")]},
                 {"total": 3, "messages": [message("c")]}]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
            rows = MAIL["messages"]("http://offline.invalid", page_size=2, max_pages=4)
        self.assertEqual(starts, [0, 2, 0, 2])
        self.assertEqual([row["ID"] for row in rows], ["a", "b", "c"])

    def test_empty_page_before_total_retry_can_recover(self) -> None:
        pages = [{"total": 2, "messages": [message("stale")]},
                 {"total": 2, "messages": []},
                 {"total": 1, "messages": [message("fresh")]}]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts, sequential=True)):
            rows = MAIL["messages"]("http://offline.invalid", page_size=1, max_pages=3)
        self.assertEqual(starts, [0, 1, 0])
        self.assertEqual([row["ID"] for row in rows], ["fresh"])

    def test_page_budget_fails_instead_of_returning_partial_index(self) -> None:
        pages = [{"total": 3, "messages": [message("a")]},
                 {"total": 3, "messages": [message("b")]}]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], starts)):
            with self.assertRaisesRegex(AssertionError, "page budget exhausted"):
                MAIL["messages"]("http://offline.invalid", page_size=1, max_pages=2)
        self.assertEqual(starts, [0, 1])

    def test_pages_use_remaining_common_deadline(self) -> None:
        pages = [{"total": 2, "messages": [message("a")]},
                 {"total": 2, "messages": [message("b")]}]
        timeouts: list[float] = []
        with patch("urllib.request.urlopen", self.reader(pages, [], [], timeouts)), \
                patch("time.monotonic", side_effect=[0, .25, .5, .75]):
            MAIL["messages"]("http://offline.invalid", deadline=1, page_size=1)
        self.assertEqual(timeouts, [1, .5])

    def test_expired_deadline_prevents_request_and_late_result(self) -> None:
        with patch("urllib.request.urlopen") as fetch, patch("time.monotonic", return_value=2):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                MAIL["messages"]("http://offline.invalid", deadline=1)
        fetch.assert_not_called()
        pages = [{"total": 0, "messages": []}]
        with patch("urllib.request.urlopen", self.reader(pages, [], [])), \
                patch("time.monotonic", side_effect=[0, 2]):
            with self.assertRaisesRegex(AssertionError, "deadline exceeded"):
                MAIL["messages"]("http://offline.invalid", deadline=1)


class ConsumerSelectionTests(MailFixture):
    def test_membership_counts_all_pages_with_exact_subject_and_folded_recipient(self) -> None:
        subject = TENANCY["LETTER_SUBJECT"]
        target = [message("wrong-subject", subject.lower()),
                  message("foreign", subject, "other@example.test"),
                  message("first", subject, "OWNED@example.test"), message("second", subject)]
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(self.second_page(target), [], starts)):
            TENANCY["letter"](self.harness(), "owned@example.test", 2)
        self.assertEqual(starts, [0, 100])

    def test_membership_waits_for_requested_count(self) -> None:
        subject = TENANCY["LETTER_SUBJECT"]
        batches = [[message("wrong", subject.lower()), message("only", subject)],
                   [message("only", subject), message("second", subject)]]
        fetch = TENANCY["letter"].__globals__["MAIL_MESSAGES"]
        with patch.dict(TENANCY["letter"].__globals__, MAIL_MESSAGES=unittest.mock.Mock(side_effect=batches)), \
                patch("time.sleep") as sleep:
            TENANCY["letter"](self.harness(), "OWNED@example.test", 2)
        sleep.assert_called_once_with(.2)
        self.assertIs(TENANCY["letter"].__globals__["MAIL_MESSAGES"], fetch)

    def test_invitations_filter_then_choose_first_after_count_across_pages(self) -> None:
        subject = INVITATIONS["SUBJECT"]
        token = "n" * 43
        target = [message("wrong-subject", subject.lower()),
                  message("foreign", subject, "other@example.test"),
                  message("newest", subject, "OWNED@example.test", "/invite#t=" + token),
                  message("older", subject, text="/invite#t=" + "o" * 43)]
        reads: list[str] = []
        starts: list[int] = []
        harness = self.harness()
        with patch("urllib.request.urlopen", self.reader(self.second_page(target), reads, starts)):
            selected, text = INVITATIONS["invitation_token"](harness, "owned@example.test", 2)
        self.assertEqual(selected, token)
        self.assertEqual(text, "/invite#t=" + token)
        self.assertEqual(harness.tokens, {token})
        self.assertEqual(reads, ["newest"])
        self.assertEqual(starts, [0, 100])

    def test_invitations_wait_for_count_and_share_deadline(self) -> None:
        rows = [message("newest", text="/invite#t=" + "n" * 43), message("older")]
        helper = unittest.mock.Mock(side_effect=[rows[:1], rows])
        pages = [{"total": 2, "messages": rows}]
        with patch.dict(INVITATIONS["invitation_token"].__globals__, letters=helper), \
                patch("urllib.request.urlopen", self.reader(pages, [], [])), patch("time.sleep") as sleep:
            INVITATIONS["invitation_token"](self.harness(), "owned@example.test", 2)
        self.assertEqual(helper.call_count, 2)
        self.assertEqual(helper.call_args_list[0].args[2], helper.call_args_list[1].args[2])
        sleep.assert_called_once_with(.2)

    def test_invitation_missing_link_still_fails_without_falling_back(self) -> None:
        subject = INVITATIONS["SUBJECT"]
        rows = [message("newest", subject), message("older", subject, text="/invite#t=" + "o" * 43)]
        reads: list[str] = []
        with patch("urllib.request.urlopen", self.reader([{"total": 2, "messages": rows}], reads, [])):
            with self.assertRaisesRegex(AssertionError, "invitation letter without its link"):
                INVITATIONS["invitation_token"](self.harness(), "owned@example.test")
        self.assertEqual(reads, ["newest"])

    def test_deletion_accepts_supplied_subject_on_second_page(self) -> None:
        for subject in (DELETION["DELETION_SUBJECT"], DELETION["ACCOUNT_SUBJECT"], "another subject"):
            with self.subTest(subject=subject):
                target = [message("wrong", subject.lower()), message("target", subject, "OWNED@example.test")]
                starts: list[int] = []
                with patch("urllib.request.urlopen", self.reader(self.second_page(target), [], starts)):
                    DELETION["mail"](self.harness(), subject, "owned@example.test")
                self.assertEqual(starts, [0, 100])

    def project_text(self, action: str = "requested", outcome: str = "scheduled") -> str:
        return (f'{action} {outcome} "Delete" (name set by a user) '
                '"Project deletion" (name set by a user) http://owned.invalid 48 hours 35 days')

    def project_rows(self, text: str) -> list[dict[str, Any]]:
        subject = "Metrilark project deletion"
        return [message("case-mismatch", subject, "OWNED@example.test", "requested invalid"),
                message("subject-mismatch", subject.lower(), text="requested invalid"),
                message("other-action", subject, text="cancelled"),
                message("target", subject, text=text), message("older", subject, text="requested invalid")]

    def test_project_filters_case_sensitively_and_keeps_text_selection_order(self) -> None:
        rows = self.project_rows(self.project_text())
        reads: list[str] = []
        starts: list[int] = []
        with patch("urllib.request.urlopen", self.reader(self.second_page(rows), reads, starts)):
            PROJECT["project_mail"](self.harness(), "owned@example.test", "requested", "scheduled")
        self.assertEqual(reads, ["other-action", "target"])
        self.assertEqual(starts, [0, 100])

    def test_project_keeps_every_content_assertion(self) -> None:
        parts = ["scheduled", '"Delete" (name set by a user)', '"Project deletion" (name set by a user)',
                 "http://owned.invalid", "48 hours", "35 days"]
        for part in parts:
            with self.subTest(missing=part):
                rows = self.project_rows(self.project_text().replace(part, ""))
                with patch("urllib.request.urlopen", self.reader(self.second_page(rows), [], [])):
                    with self.assertRaises(AssertionError):
                        PROJECT["project_mail"](self.harness(), "owned@example.test", "requested", "scheduled")

    def test_deletion_and_project_keep_poll_interval_and_deadline(self) -> None:
        cases = [(DELETION["mail"], ["wanted subject", "owned@example.test"],
                  message("target", "wanted subject")),
                 (PROJECT["project_mail"], ["owned@example.test", "cancelled", "cancelled"],
                  message("target", "Metrilark project deletion", text=self.project_text("cancelled", "cancelled")))]
        for consumer, args, row in cases:
            with self.subTest(consumer=consumer.__name__):
                helper = unittest.mock.Mock(side_effect=[[], [row]])
                pages = [{"total": 1, "messages": [row]}]
                with patch.dict(consumer.__globals__, MAIL_MESSAGES=helper), \
                        patch("urllib.request.urlopen", self.reader(pages, [], [])), patch("time.sleep") as sleep:
                    consumer(self.harness(), *args)
                sleep.assert_called_once_with(.2)
                self.assertEqual(helper.call_args_list[0].args[1], helper.call_args_list[1].args[1])

    def test_consumers_propagate_incomplete_index_even_if_first_page_matches(self) -> None:
        cases = [(TENANCY["letter"], ["owned@example.test", 1], TENANCY["LETTER_SUBJECT"]),
                 (INVITATIONS["invitation_token"], ["owned@example.test"], INVITATIONS["SUBJECT"]),
                 (DELETION["mail"], ["wanted", "owned@example.test"], "wanted"),
                 (PROJECT["project_mail"], ["owned@example.test", "requested", "scheduled"], "Metrilark project deletion")]
        for consumer, args, subject in cases:
            with self.subTest(consumer=consumer.__name__):
                first = [message("target", subject, text=self.project_text())]
                first += [message(str(index)) for index in range(99)]
                pages = [{"total": 101, "messages": first}, {"total": 101, "messages": [first[-1]]}]
                with patch("urllib.request.urlopen", self.reader(pages, [], [])):
                    with self.assertRaisesRegex(AssertionError, "pagination incomplete"):
                        consumer(self.harness(), *args)


class InvocationTests(unittest.TestCase):
    def test_direct_auth_help_and_runpy_imports_from_foreign_directory(self) -> None:
        direct = subprocess.run([sys.executable, "-B", str(CI / "auth_http.py"), "--help"],
                                cwd="/", capture_output=True, text=True, check=True)
        self.assertIn("--mailpit", direct.stdout)
        names = ["auth_http", "tenancy_http", "tenancy_invitations_http", "tenancy_deletion_http", "project_deletion_http"]
        code = "import runpy, sys; [runpy.run_path(path) for path in sys.argv[1:]]"
        imported = subprocess.run([sys.executable, "-B", "-c", code, *[str(CI / f"{name}.py") for name in names]],
                                  cwd="/", capture_output=True, text=True, check=True)
        self.assertEqual(imported.stdout, "")


if __name__ == "__main__":
    unittest.main()
