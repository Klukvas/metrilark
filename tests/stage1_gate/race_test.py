"""Offline deterministic ordering and cleanup for the prepared F2 race."""
from __future__ import annotations

import contextlib
import io
import json
import runpy
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
R = runpy.run_path(str(HERE / "race.py"))
S = runpy.run_path(str(HERE / "support.py"))


class RotationControls(unittest.TestCase):
    target_id = "00000000-0000-0000-0000-000000000002"
    foreign_id = "00000000-0000-0000-0000-000000000001"

    def control(self, kind: str = "valid", defect: str = "") -> list[tuple[str, dict[str, str]]]:
        calls: list[tuple[str, dict[str, str]]] = []
        target_id, foreign_id = self.target_id, self.foreign_id
        cookie = "__Host-mlk_session=" + "A" * 43
        snapshots: dict[str, int] = {}
        class Stack:
            origin, mailpit = "https://app.test", "http://localhost"
            def sql(self, query: str) -> str:
                nonlocal snapshots
                if query.startswith("SELECT id_hash"):
                    owner = target_id if target_id in query else foreign_id
                    snapshots = {**snapshots, owner: snapshots.get(owner, 0) + 1}
                    if snapshots[owner] > 1 and defect == ("target-mutated" if owner == target_id else "foreign-mutated"):
                        return "changed"
                return "2" if "count(*)" in query else "unchanged"
            def wire(self, method: str, path: str, body: bytes, headers: dict[str, str]) -> object:
                calls.append((path, headers.copy()))
                login = path.endswith("login")
                switched = defect != "no-switch" and (login or headers.get("Cookie") == cookie)
                user = target_id if switched else foreign_id
                if (defect == "wrong-followup" and not login) or (defect == "wrong-login" and login):
                    user = foreign_id
                session_id = "ses_new" if switched and defect != "old-identity" else "ses_presented"
                if not login and defect == "different-followup":
                    session_id = "ses_other"
                payload = {"csrf_token": "new", "user": {"id": user}, "session": {"id": session_id}}
                values = (("cache-control", "no-store"), ("content-type", "application/json"))
                if login and defect != "no-switch":
                    issued = "" if defect == "empty-cookie" else "invalid" if defect == "invalid-cookie" else "presented1" if defect == "old-cookie" else "A" * 43
                    values += (("set-cookie", "__Host-mlk_session=" + issued + "; Secure"),)
                return S["Response"](200, dict(values), payload, b"", values)
        stack = Stack()
        source = S["Client"](stack)
        source.user_id, source.cookie, source.csrf = foreign_id, "__Host-mlk_session=source", "source-csrf"
        actors = []
        def session(*args: object) -> object:
            actor = S["Client"](stack)
            actor.cookie, actor.csrf = f"__Host-mlk_session=presented{len(actors)}", f"valid-csrf{len(actors)}"
            actor.last_response = S["Response"](200, {}, {"session": {"id": "ses_presented"}}, b"")
            actors.append(actor)
            return actor
        support = {**S, "fixture_uuid": lambda value: value}
        with mock.patch.dict(R["login_control"].__globals__, session=session):
            R["login_control"](stack, source, support,
                {"seed_user": lambda *args: (SimpleNamespace(email="fixture@example.test"), target_id)}, kind)
        self.assertEqual(stack.password_attempts, 1)
        return calls

    def test_http200_without_account_switch_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "target user"):
            self.control(defect="no-switch")

    def test_real_typeid_conversion_matches_seeded_raw_uuid(self) -> None:
        identity = R["target_session_identity"]({"user": {"id": "usr_00000000000000000000000002"},
                   "session": {"id": "ses_new"}}, self.target_id, S)
        self.assertEqual(identity, "ses_new")

    def test_malformed_identity_fails_with_fixed_safe_message(self) -> None:
        for payload in ({"user": {"id": "private-identity"}, "session": {"id": "private-session"}},
                        {"user": {"id": "target"}, "session": None}):
            support = {"fixture_uuid": lambda value: (_ for _ in ()).throw(ValueError("private-identity"))}
            with self.assertRaisesRegex(AssertionError, "target user") as caught:
                R["target_session_identity"](payload, self.target_id, support)
            self.assertNotIn("private-identity", str(caught.exception))
        with self.assertRaisesRegex(AssertionError, "session identity unavailable"):
            R["target_session_identity"]({"user": {"id": "target"}, "session": []}, "target", {"fixture_uuid": lambda value: value})

    def test_foreign_valid_revoked_expired_cookie_is_supplied_with_its_csrf(self) -> None:
        for kind in ("valid", "revoked", "expired"):
            calls = self.control(kind)
            login = next(headers for path, headers in calls if path.endswith("login"))
            self.assertEqual(login["Cookie"], "__Host-mlk_session=presented1")
            self.assertEqual(login["X-CSRF-Token"], "valid-csrf1")

    def test_foreign_and_unpresented_target_sessions_must_stay_unchanged(self) -> None:
        for defect in ("foreign-mutated", "target-mutated"):
            with self.subTest(defect=defect), self.assertRaisesRegex(AssertionError, "sessions changed"):
                self.control(defect=defect)

    def test_list_names_foreign_controls_and_norm_without_open_status(self) -> None:
        stdout = io.StringIO()
        with mock.patch("sys.argv", ["race.py", "--list"]), contextlib.redirect_stdout(stdout):
            self.assertEqual(R["main"](), 0)
        result = json.loads(stdout.getvalue())
        self.assertEqual(result["checks"][:3], [f"F1.foreign-{kind}-cookie" for kind in ("valid", "revoked", "expired")])
        self.assertEqual((result["password_attempts"], result["registration_mails"]), (3, 1))
        self.assertEqual(result["norm"], "ADR-0003 §4/§16")
        self.assertEqual(result["fix_source"], "1-18")
        self.assertNotIn("known_open", result)

    def test_new_cookie_and_identity_are_required(self) -> None:
        for defect in ("wrong-login", "wrong-followup", "different-followup", "old-identity", "old-cookie", "empty-cookie", "invalid-cookie"):
            with self.subTest(defect=defect), self.assertRaises(AssertionError):
                self.control(defect=defect)


class Waiting(unittest.TestCase):
    def test_wait_observes_lock_query_and_blocking_holder(self) -> None:
        queries: list[str] = []
        def sql(query: str) -> str:
            queries.append(query)
            return "0" if len(queries) == 1 else "1"
        with mock.patch("time.sleep"):
            R["await_creator_wait"](SimpleNamespace(sql=sql), 42)
        self.assertEqual(len(queries), 2)
        self.assertIn("/*cp:tenancy_creator_lock*/", queries[0])
        self.assertIn("wait_event_type='Lock'", queries[0])
        self.assertIn("42=ANY(pg_blocking_pids(pid))", queries[0])

    def test_wait_timeout_is_bounded(self) -> None:
        with mock.patch("time.monotonic", side_effect=(0, 0, 11)), mock.patch("time.sleep"):
            with self.assertRaisesRegex(RuntimeError, "did not wait"):
                R["await_creator_wait"](SimpleNamespace(sql=lambda query: "0"), 42)


class Race(unittest.TestCase):
    def run_race(self, *, status: int = 401, timeout: bool = False) -> tuple[list[str], object]:
        events: list[str] = []
        class Input(io.BytesIO):
            def write(self, data: bytes) -> int:
                events.append(data.decode())
                return super().write(data)
        class Process:
            stdin, stdout, stderr = Input(), io.BytesIO(), io.BytesIO()
            returncode = None
            def poll(self) -> int | None:
                return self.returncode
            def communicate(self, timeout: int) -> tuple[bytes, bytes]:
                self.returncode = 0
                return b"", b""
            def terminate(self) -> None:
                events.append("terminate")
                self.returncode = 0
        process = Process()
        def sql(query: str) -> str:
            if "state||" in query:
                return "deleted,true,true"
            return "0"
        def wait(*args: object) -> None:
            events.append("observed-waiter")
            if timeout:
                raise RuntimeError("wait timeout")
        client = SimpleNamespace(send=lambda *args: SimpleNamespace(status=status))
        support = {"REDACTOR": SimpleNamespace(remember_fixture_markers=lambda values: None),
                   "assert_equal": lambda actual, expected, *args: self.assertEqual(actual, expected),
                   "validate_api_cache": lambda result: None, "code": lambda result: "unauthorized"}
        stack = SimpleNamespace(container="owned-pg", database="fixture", sql=sql)
        with mock.patch("subprocess.Popen", return_value=process), \
             mock.patch.dict(R["delete_create_race"].__globals__, session=lambda *args: client,
                             await_marker=lambda *args: "PID:42\nSTAGE1_LOCKED", await_creator_wait=wait):
            call = lambda: R["delete_create_race"](stack, None, support, {"seed_user": lambda *args: (None, "00000000-0000-0000-0000-000000000001")})
            if timeout:
                with self.assertRaisesRegex(RuntimeError, "wait timeout"):
                    call()
            elif status != 401:
                with self.assertRaises(AssertionError):
                    call()
            else:
                call()
        return events, process

    def test_same_holder_session_deletes_only_after_observed_wait(self) -> None:
        events, process = self.run_race()
        self.assertIn('FOR UPDATE', events[0])
        self.assertIn("BEGIN", events[0])
        self.assertEqual(events[1], "observed-waiter")
        self.assertIn("SET SESSION AUTHORIZATION cp_api", events[2])
        self.assertIn("account_delete_request", events[2])
        self.assertIn("COMMIT", events[2])
        self.assertTrue(process.stdin.closed)

    def test_created_201_violates_delete_before_create_norm(self) -> None:
        self.run_race(status=201)

    def test_wait_failure_terminates_holder_and_closes_streams(self) -> None:
        events, process = self.run_race(timeout=True)
        self.assertIn("terminate", events)
        self.assertFalse(any("account_delete_request" in event for event in events))
        self.assertTrue(process.stdin.closed)


if __name__ == "__main__":
    unittest.main()
