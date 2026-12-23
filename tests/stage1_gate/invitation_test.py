"""Offline replay of actual invitation HTTP and Mailpit selection seams."""
from __future__ import annotations

import contextlib
import io
import json
import re
import runpy
import unittest
import urllib.parse
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SUPPORT = runpy.run_path(str(HERE / "support.py"))
INVITATIONS = runpy.run_path(str(HERE / "invitation_display.py"))
SUPERSESSION = runpy.run_path(str(HERE / "invitation_supersession.py"))
RID = "12345678-1234-4234-8234-123456789abc"
INVITATION_ID = "12345678-1234-4234-8234-123456789abd"
RECENT_SQL = "SELECT created_at FROM public.notification_outbox WHERE invitation_id=$1 AND created_at>now()-interval '1 hour' AND state NOT IN ('cancelled','failed') ORDER BY created_at"


class InvitationStack:
    origin = "https://app.metrilark.localhost:8443"
    mailpit = "http://localhost:8025"

    def __init__(self) -> None:
        self.items: list[dict[str, Any]] = []
        self.messages: list[dict[str, Any]] = []
        self.calls: list[tuple[str, str]] = []
        self.lookups: list[int] = []
        self.current_token = ""

    def response(self, status: int, body: Any) -> Any:
        return SUPPORT["Response"](status, {"cache-control": "no-store", "x-request-id": RID}, body, json.dumps(body).encode())

    def wire(self, method: str, path: str, raw: bytes | None, headers: dict[str, str]) -> Any:
        self.calls.append((method, path))
        if path == "/api/auth/invitations/lookup":
            valid = json.loads(raw)["token"] == self.current_token
            self.lookups.append(200 if valid else 422)
            vector = INVITATIONS["vectors"]()[1]
            return self.response(200, {"organization_name": "fixture", "role": "viewer", "email": vector["email"],
                "email_display": vector["email_display"], "expires_at": "later", "account_exists": False}) if valid else self.response(
                422, {"code": "token_invalid", "message": "Invalid token", "request_id": RID})
        if method == "POST":
            vector = INVITATIONS["vectors"]()[1]
            item = {"id": f"inv-{len(self.items)}", "email": vector["email"], "email_display": vector["email_display"],
                    "role": "viewer", "state": "pending", "delivery": "sent", "created_at": "now", "expires_at": "later"}
            self.items.append(item)
            self.current_token = chr(97 + len(self.items)) * 43
            self.messages.append({"ID": str(len(self.items)), "To": [{"Address": vector["email"]}],
                                  "Text": "/invite#t=" + self.current_token})
            return self.response(201, item)
        if method == "DELETE":
            self.items[-1] = {**self.items[-1], "state": "revoked"}
            self.current_token = ""
            return self.response(204, None)
        return self.response(200, {"items": self.items})

    def sql(self, statement: str) -> str:
        self.items[-1] = {**self.items[-1], "email": None, "email_display": None}
        return ""

    def mail(self, url: str, **kwargs: Any) -> Any:
        path = urllib.parse.urlsplit(url).path
        if path == "/api/v1/messages":
            # Deliberately oldest first: the API's ordering is not an oracle.
            body = {"messages": self.messages, "total": len(self.messages)}
        else:
            body = next(message for message in self.messages if message["ID"] == path.rsplit("/", 1)[1])
        return io.BytesIO(json.dumps(body).encode())


class InvitationMailTests(unittest.TestCase):
    def test_actual_display_probe_ignores_old_same_recipient_mail(self) -> None:
        stack = InvitationStack()
        owner = SUPPORT["Client"](stack)
        vectors = [row for row in INVITATIONS["vectors"]() if row["id"] in {"bucher", "alabel-input"}]
        class Evidence:
            def check(self, name: str, expected: str, action: Any, *args: Any) -> None:
                if name.startswith("invitation.display-vectors."):
                    action()
        fixture = {"users": {"owner": owner}, "a": {"org_id": "org", "markers": []}, "uid": lambda value: value}
        inventory = {"operations": [{"operationId": "listInvitations", "required_role": "owner", "contract_evidence": "fixture"}]}
        with patch.dict(INVITATIONS["run"].__globals__, {"vectors": lambda: vectors}), patch("urllib.request.urlopen", stack.mail):
            INVITATIONS["run"](stack, inventory, fixture, Evidence(), SUPPORT, {})
        self.assertEqual(stack.lookups, [200, 200])
        self.assertEqual(len(stack.messages), 2)

    def test_checkpoint_waits_for_new_matching_recipient_and_link(self) -> None:
        stack = InvitationStack()
        owner = SUPPORT["Client"](stack)
        old = {"ID": "old", "To": [{"Address": "recipient@example.test"}], "Text": "/invite#t=" + "a" * 43}
        wrong_path = {**old, "ID": "wrong-path", "Text": "/recover#t=" + "b" * 43}
        foreign = {**old, "ID": "foreign", "To": [{"Address": "foreign@example.test"}]}
        current = {**old, "ID": "current", "Text": "/invite#t=" + "c" * 43}
        pages, reads = [], []
        def mail(url: str, **kwargs: Any) -> Any:
            if urllib.parse.urlsplit(url).path == "/api/v1/messages":
                pages.append(url)
                rows = [old] if len(pages) == 1 else [old, foreign, wrong_path] + ([current] if len(pages) > 2 else [])
                body = {"messages": rows, "total": len(rows)}
            else:
                ident = url.rsplit("/", 1)[1]
                reads.append(ident)
                body = next(row for row in [old, wrong_path, foreign, current] if row["ID"] == ident)
            return io.BytesIO(json.dumps(body).encode())
        with patch("urllib.request.urlopen", mail), patch("time.sleep"):
            before = owner.mail_checkpoint()
            selected = owner.token("recipient@example.test", "/invite", after=before)
        self.assertTrue(selected == "c" * 43, "must select the newly delivered invitation token")
        self.assertEqual(reads, ["wrong-path", "wrong-path", "current"])

    def test_checkpoint_covers_every_mailpit_page(self) -> None:
        rows = [{"ID": str(number)} for number in range(105)]
        starts = []
        def mail(url: str, **kwargs: Any) -> Any:
            start = int(urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)["start"][0])
            starts.append(start)
            return io.BytesIO(json.dumps({"messages": rows[start:start + 100], "total": len(rows)}).encode())
        with patch("urllib.request.urlopen", mail):
            before = SUPPORT["Client"](InvitationStack()).mail_checkpoint()
        self.assertEqual(before, frozenset(row["ID"] for row in rows))
        self.assertEqual(starts, [0, 100])

    def test_supersession_oracle_checks_actual_letters_and_pending_state(self) -> None:
        for failure in (None, "old-survives", "early-invalidation", "revoked", "wrong-replacement",
                        "scope-missing", "scope-nested", "scope-sender", "scope-organization"):
            with self.subTest(failure=failure):
                stack = SupersessionStack(failure)
                owner = SUPPORT["Client"](stack)
                evidence = SUPPORT["Evidence"]()
                with patch("urllib.request.urlopen", stack.mail), contextlib.redirect_stdout(io.StringIO()):
                    SUPERSESSION["run"](stack, {"users": {"owner": owner}, "uid": lambda value: value}, evidence, SUPPORT)
                self.assertEqual(evidence.rows[0]["difference"], failure is not None)
                if failure is None:
                    self.assertEqual(stack.lookups, [200, 200, 422, 200])
                    self.assertEqual(len(stack.messages), 2)
                    self.assertEqual(len(stack.sql_calls), 4)
                    self.assertIn("created_at=now()-interval '61 minutes'", stack.sql_calls[1])
                    self.assertNotIn("sent_at=", stack.sql_calls[1])
                    self.assertEqual(stack.recent_count(), 1, "second accepted letter starts a fresh hourly window")
                    self.assertEqual(stack.outbox[1], stack.foreign_letter)
                    self.assertFalse(any(method == "DELETE" for method, _ in stack.calls))

    def test_supersession_model_matches_the_budget_actually_consumed_by_resend(self) -> None:
        root = HERE.parents[1]
        source = (root / "crates/storage/src/tenancy/invitations.rs").read_text()
        resend = source.split("pub async fn resend_invitation(", 1)[1].split("commit(tx).await?;", 1)[0]
        self.assertIn("budget::resend_interval(&mut tx, invitation).await?;", resend)
        budget = (root / "crates/storage/src/tenancy/invitation_budget.rs").read_text()
        interval = budget.split("pub(crate) async fn resend_interval(", 1)[1].split("\nfn exceeded(", 1)[0]
        # Bind the oracle to the query assigned to `recent`, fetched, mapped to
        # created_at, and then consumed by budget_retry_after in this function.
        query = re.search(r'let recent: Vec<DateTime<Utc>>=sqlx::query!\("/\*cp:tenancy_invitation_letters_recent\*/ ([^"]+)"\s*,invitation\)\.fetch_all\(&mut \*\*tx\)\.await\.map_err\(TenancyError::db\)\?\.into_iter\(\)\.map\(\|r\| r\.created_at\)\.collect\(\);', interval)
        self.assertIsNotNone(query, "resend budget query/data flow changed: update offline model")
        self.assertEqual(query.group(1), RECENT_SQL)
        self.assertIn("budget_retry_after(&recent, 1, window, now)", interval)
        self.assertIn("Duration::minutes(RESEND_INTERVAL_MINUTES)", interval)
        self.assertIn("pub const RESEND_INTERVAL_MINUTES: i64 = 60;", (root / "crates/control/src/invitation.rs").read_text())
        self.assertIn('body["scope"] = json!(scope);', (root / "crates/api/src/error.rs").read_text())

    def test_actual_supersession_rejects_wrong_clock_noop_and_broad_reset(self) -> None:
        for mutation in ("sent_at", "noop", "broad"):
            with self.subTest(mutation=mutation):
                stack = SupersessionStack(None)
                original = stack.sql
                def sql(statement: str) -> str:
                    if statement.startswith("UPDATE"):
                        if mutation == "noop":
                            return ""
                        if mutation == "sent_at":
                            statement = statement.replace("SET created_at=", "SET sent_at=")
                        if mutation == "broad":
                            statement = statement.split(" WHERE ", 1)[0] + ";"
                    return original(statement)
                evidence = SUPPORT["Evidence"]()
                with patch.object(stack, "sql", sql), patch("urllib.request.urlopen", stack.mail), contextlib.redirect_stdout(io.StringIO()):
                    SUPERSESSION["run"](stack, {"users": {"owner": SUPPORT["Client"](stack)}, "uid": lambda value: value}, evidence, SUPPORT)
                self.assertTrue(evidence.rows[0]["difference"])
                if mutation != "noop":
                    self.assertTrue(any(statement.startswith("UPDATE") for statement in stack.sql_calls), "must reach the aging seam")
                self.assertEqual(len(stack.messages), 1, "invalid fixture must fail before issuing a second letter")

    def test_actual_supersession_checks_all_nonterminal_hourly_rows(self) -> None:
        for state in ("pending", "sending", "deferred"):
            with self.subTest(state=state):
                stack = SupersessionStack(None)
                stack.outbox = (*stack.outbox, {**stack.outbox[0], "id": "other-letter", "state": state})
                evidence = SUPPORT["Evidence"]()
                with patch("urllib.request.urlopen", stack.mail), contextlib.redirect_stdout(io.StringIO()):
                    SUPERSESSION["run"](stack, {"users": {"owner": SUPPORT["Client"](stack)}, "uid": lambda value: value}, evidence, SUPPORT)
                self.assertTrue(evidence.rows[0]["difference"])
                self.assertIn("actual hourly resend window", evidence.rows[0]["actual"]["message"])
                self.assertEqual(len(stack.messages), 1)


class SupersessionStack(InvitationStack):
    def __init__(self, failure: str | None) -> None:
        super().__init__()
        self.failure = failure
        self.sql_calls: list[str] = []
        self.previous_token = ""
        self.now = datetime(2026, 11, 14, tzinfo=timezone.utc)
        letter = {"id": RID, "invitation_id": INVITATION_ID, "kind": "invitation", "state": "sent",
                  "created_at": self.now, "sent_at": self.now}
        self.foreign_letter = {**letter, "id": "foreign-outbox", "invitation_id": "foreign-invitation"}
        self.outbox = (letter, self.foreign_letter)

    def recent_count(self) -> int:
        return sum(row["invitation_id"] == INVITATION_ID and row["created_at"] > self.now - timedelta(hours=1)
                   and row["state"] not in {"cancelled", "failed"} for row in self.outbox)

    def wire(self, method: str, path: str, raw: bytes | None, headers: dict[str, str]) -> Any:
        self.calls.append((method, path))
        if path == "/api/v1/orgs":
            return self.response(201, {"id": "dedicated-org"})
        if path == "/api/auth/invitations/lookup":
            value = json.loads(raw)["token"]
            valid = value == self.current_token or (self.failure == "old-survives" and value == self.previous_token)
            self.lookups.append(200 if valid else 422)
            return self.response(200, {"email": self.items[0]["email"]}) if valid else self.response(
                422, {"code": "token_invalid", "message": "Invalid", "request_id": RID})
        if method == "GET":
            return self.response(200, {"items": self.items})
        if path.endswith("/resend"):
            if self.recent_count():
                if self.failure == "early-invalidation":
                    self.current_token = ""
                scope = {"scope": "invitation"}
                if self.failure == "scope-missing":
                    scope = {}
                elif self.failure == "scope-nested":
                    scope = {"details": {"scope": "invitation"}}
                elif self.failure in {"scope-sender", "scope-organization"}:
                    scope = {"scope": self.failure.removeprefix("scope-")}
                return self.response(429, {"code": "rate_limited", "message": "Wait", "request_id": RID, **scope})
            self.previous_token, self.current_token = self.current_token, "d" * 43
            self.outbox = (*self.outbox, {**self.outbox[0], "id": "second-outbox", "created_at": self.now, "sent_at": self.now})
            mailed = "f" * 43 if self.failure == "wrong-replacement" else self.current_token
            self.messages.append({"ID": "second", "To": [{"Address": self.items[0]["email"]}], "Text": "/invite#t=" + mailed})
            if self.failure == "revoked":
                self.items[0] = {**self.items[0], "state": "revoked"}
            return self.response(202, self.items[0])
        if self.items:
            return self.response(409, {"code": "already_exists", "message": "Exists", "request_id": RID})
        address = json.loads(raw)["email"].replace("@bücher.de", "@xn--bcher-kva.de")
        self.items = [{"id": INVITATION_ID, "email": address, "state": "pending"}]
        self.current_token = "e" * 43
        self.messages = [{"ID": "first", "To": [{"Address": address}], "Text": "/invite#t=" + self.current_token}]
        return self.response(201, self.items[0])

    def wait_outbox_quiet(self) -> None:
        pass

    def sql(self, statement: str) -> str:
        self.sql_calls.append(statement)
        target = f"id='{RID}' AND invitation_id='{INVITATION_ID}' AND kind='invitation' AND state='sent'"
        if statement == f"SELECT id FROM public.notification_outbox WHERE invitation_id='{INVITATION_ID}' AND kind='invitation' AND state='sent';":
            return RID
        update = re.fullmatch(r"UPDATE public.notification_outbox SET (created_at|sent_at)=now\(\)-interval '61 minutes' WHERE " + re.escape(target) + ";", statement)
        if update:
            field = update.group(1)
            self.outbox = tuple({**row, field: self.now - timedelta(minutes=61)} if row["id"] == RID else row for row in self.outbox)
            return ""
        if statement == f"SELECT count(*) FROM public.notification_outbox WHERE {target} AND created_at<=now()-interval '61 minutes';":
            return str(sum(row["id"] == RID and row["created_at"] <= self.now - timedelta(minutes=61) for row in self.outbox))
        recent = RECENT_SQL.replace("SELECT created_at", "SELECT count(*)").replace("$1", f"'{INVITATION_ID}'").replace(" ORDER BY created_at", ";")
        if statement == recent:
            return str(self.recent_count())
        raise AssertionError("unsupported or unscoped fixture SQL")


if __name__ == "__main__":
    unittest.main()
