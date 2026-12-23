#!/usr/bin/env python3
"""Prepared F1 controls/F2 race for ADR-0003 §4/§16 (fix source: ticket 1-18).

Execution requires a fresh, disposable live_stack; --help/--list are offline.
The race waits for the actual tenancy_creator_lock waiter, never a guessed delay.
"""
from __future__ import annotations

import argparse
import base64
from contextvars import copy_context
import hashlib
import json
import os
import runpy
import re
import select
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
CHECKS = ("F1.foreign-valid-cookie", "F1.foreign-revoked-cookie", "F1.foreign-expired-cookie", "F2.delete-create-race")


def session(stack: Any, support: dict[str, Any], user: str) -> Any:
    raw = os.urandom(32)
    token = base64.urlsafe_b64encode(raw).rstrip(b"=").decode()
    digest = hashlib.sha256(raw).hexdigest()
    stack.sql(f"""INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,device_label)
      VALUES (decode('{digest}','hex'),'{user}',now()+interval '7 days',now()+interval '30 days','stage1-control');""")
    client = support["Client"](stack)
    client.cookie = "__Host-mlk_session=" + token
    support["REDACTOR"].remember({"cookie": client.cookie})
    client.request("GET", "/api/session", 200, "getSession")
    return client


def target_session_identity(payload: Any, target_id: str, support: dict[str, Any]) -> str:
    assert isinstance(payload, dict) and isinstance(payload.get("user"), dict), "target user unavailable"
    user_id = payload["user"].get("id")
    assert isinstance(user_id, str) and user_id, "target user unavailable"
    try:
        matches = support["fixture_uuid"](user_id) == target_id
    except (ValueError, TypeError, IndexError):
        matches = False
    assert matches, "session did not select target user"
    session_info = payload.get("session")
    assert isinstance(session_info, dict), "session identity unavailable"
    identity = session_info.get("id")
    assert isinstance(identity, str) and identity, "session identity unavailable"
    return identity


def login_control(stack: Any, source: Any, support: dict[str, Any], chains: dict[str, Any], kind: str) -> str:
    target, target_id = chains["seed_user"](stack, support, source, "control-" + kind, str(time.time_ns()))
    target_active = session(stack, support, target_id)
    target_baseline = stack.sql(f"SELECT id_hash,revoked_at,idle_expires_at,absolute_expires_at FROM public.auth_session WHERE user_id='{target_id}' ORDER BY id_hash;")
    foreign_id = support["fixture_uuid"](source.user_id)
    presented = session(stack, support, foreign_id)
    before = stack.sql(f"SELECT count(*) FROM public.auth_session WHERE user_id='{foreign_id}' AND revoked_at IS NULL;")
    if kind == "revoked":
        stack.sql(f"UPDATE public.auth_session SET revoked_at=now(),revoke_reason='logout' WHERE user_id='{foreign_id}' AND device_label='stage1-control';")
    elif kind == "expired":
        stack.sql(f"UPDATE public.auth_session SET idle_expires_at=now()-interval '1 second' WHERE user_id='{foreign_id}' AND device_label='stage1-control' AND revoked_at IS NULL;")
    # Capture the control only after deliberately changing the presented session.
    baseline = stack.sql(f"SELECT id_hash,revoked_at,idle_expires_at,absolute_expires_at FROM public.auth_session WHERE user_id='{foreign_id}' ORDER BY id_hash;")
    # All three cookies belong to the foreign user. HTTP prepare discards revoked
    # and expired cookies (presented=None), so these do not exercise SQL's revoked/
    # expiry filters. Same-user SQL coverage: crates/storage/tests/auth_login_cases/mod.rs.
    old_cookie = presented.cookie
    old_payload = presented.last_response.payload if presented.last_response is not None else None
    old_info = old_payload.get("session") if isinstance(old_payload, dict) else None
    old_session = old_info.get("id") if isinstance(old_info, dict) else None
    assert isinstance(old_session, str) and old_session, "presented session identity unavailable"
    login = presented.request("POST", "/api/auth/login", 200, "login",
                              {"email": target.email, "password": support["PASSWORD"]})
    new_session = target_session_identity(login, target_id, support)
    assert new_session != old_session, "login did not issue a new session identity"
    issued = support["headers_all"](presented.last_response, "set-cookie")
    session_cookies = [value.split(";", 1)[0] for value in issued if value.startswith("__Host-mlk_session=")]
    assert len(session_cookies) == 1 and session_cookies[0] == presented.cookie and presented.cookie != old_cookie, "login did not replace the presented cookie"
    token = presented.cookie.partition("=")[2]
    assert re.fullmatch(r"[A-Za-z0-9_-]{43}", token), "login issued an invalid session cookie"
    raw = base64.urlsafe_b64decode(token + "=")
    assert len(raw) == 32 and base64.urlsafe_b64encode(raw).rstrip(b"=").decode() == token, "login issued an invalid session cookie"
    assert stack.sql(f"SELECT id_hash,revoked_at,idle_expires_at,absolute_expires_at FROM public.auth_session WHERE user_id='{foreign_id}' ORDER BY id_hash;") == baseline, "foreign user sessions changed"
    digest = hashlib.sha256(raw).hexdigest()
    assert stack.sql(f"SELECT id_hash,revoked_at,idle_expires_at,absolute_expires_at FROM public.auth_session WHERE user_id='{target_id}' AND id_hash<>decode('{digest}','hex') ORDER BY id_hash;") == target_baseline, "unpresented target sessions changed"
    support["assert_equal"](source.send("GET", "/api/session").status, 200, "unrelated active session survives")
    support["assert_equal"](target_active.send("GET", "/api/session").status, 200, "unpresented target session survives")
    current = presented.request("GET", "/api/session", 200, "getSession")
    assert target_session_identity(current, target_id, support) == new_session, "followup session identity differs from login"
    assert int(before) >= 2, "active source and control sessions existed"
    return f"foreign {kind} cookie supplied with its CSRF: login succeeds as target; foreign and unpresented target sessions unchanged"


def await_marker(process: subprocess.Popen[bytes], marker: bytes, timeout: float) -> str:
    deadline = time.monotonic() + timeout
    output = b""
    assert process.stdout is not None
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError("lock holder exited before acquiring the user lock")
        if select.select([process.stdout], [], [], min(0.1, max(0, deadline - time.monotonic())))[0]:
            output += os.read(process.stdout.fileno(), 4096)
            if marker in output:
                return output.decode()
    raise RuntimeError("timeout acquiring the fixture user lock")


def await_creator_wait(stack: Any, holder_pid: int, timeout: float = 10) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        waiting = stack.sql(f"""SELECT count(*) FROM pg_stat_activity
          WHERE query LIKE '/*cp:tenancy_creator_lock*/%'
            AND wait_event_type='Lock' AND {holder_pid}=ANY(pg_blocking_pids(pid));""")
        if waiting == "1":
            return
        time.sleep(0.05)
    raise RuntimeError("tenancy_creator_lock did not wait on the owned user-row holder within 10 seconds")


def delete_create_race(stack: Any, source: Any, support: dict[str, Any], chains: dict[str, Any]) -> str:
    _, user = chains["seed_user"](stack, support, source, "race", str(time.time_ns()))
    client = session(stack, support, user)
    command = ["docker", "exec", "-i", stack.container, "psql", "-U", "postgres", "-d", stack.database,
               "-X", "-qAt", "-v", "ON_ERROR_STOP=1"]
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    results: list[Any] = []
    errors: list[Exception] = []
    name = "Gate org A " + str(time.time_ns())
    application = "stage1-race-" + str(time.time_ns())
    support["REDACTOR"].remember_fixture_markers([name])

    def create() -> None:
        try:
            results.append(client.send("POST", "/api/v1/orgs", {"name": name}))
        except Exception as error:
            errors.append(error)

    worker = threading.Thread(target=copy_context().run, args=(create,), daemon=True)
    try:
        assert process.stdin is not None
        process.stdin.write(f"""SET application_name='{application}'; SET statement_timeout='20s'; SET idle_in_transaction_session_timeout='25s';
          BEGIN; SELECT 'PID:'||pg_backend_pid();
          SELECT id FROM public."user" WHERE id='{user}' FOR UPDATE;
          SELECT 'STAGE1_LOCKED';
        """.encode())
        process.stdin.flush()
        output = await_marker(process, b"STAGE1_LOCKED", 5)
        holder_pid = int(next(line[4:] for line in output.splitlines() if line.startswith("PID:")))
        worker.start()
        await_creator_wait(stack, holder_pid)
        # Same PostgreSQL session owns the row lock and deletes before release.
        process.stdin.write(f"SET SESSION AUTHORIZATION cp_api; SELECT public.account_delete_request('{user}'); COMMIT;\n\\q\n".encode())
        process.stdin.flush()
        process.communicate(timeout=20)
        assert process.returncode == 0, "owned delete transaction failed"
        worker.join(timeout=40)
        assert not worker.is_alive(), "create HTTP worker exceeded its transport timeout"
        if errors:
            raise RuntimeError("create request failed in the transport") from errors[0]
        assert len(results) == 1, "create request produced no result"
        response = results[0]
        # Gather every invariant before asserting, including when the HTTP status differs.
        state = stack.sql(f"""SELECT state||','||(email IS NULL)::text||','||(deleted_at IS NOT NULL)::text
          FROM public."user" WHERE id='{user}';""")
        orgs = stack.sql(f"SELECT count(*) FROM public.organization WHERE created_by='{user}';")
        memberships = stack.sql(f"SELECT count(*) FROM public.membership WHERE user_id='{user}';")
        support["assert_equal"]((response.status, orgs, state, memberships), (401, "0", "deleted,true,true", "0"),
                                "ADR-0003 §16: delete before create lock release (fix source: 1-18)")
        support["validate_api_cache"](response)
        support["assert_equal"](support["code"](response), "unauthorized")
        return "observed tenancy_creator_lock waiting; same-session account delete committed; create 401; no organization/membership"
    finally:
        try:
            # The host docker CLI alone cannot guarantee its server session closed.
            if process.poll() is None:
                try:
                    stack.sql(f"SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name='{application}';")
                finally:
                    process.terminate()
                    try:
                        process.communicate(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.communicate(timeout=5)
        finally:
            if worker.ident is not None:
                worker.join(timeout=40)
            for stream in (process.stdin, process.stdout, process.stderr):
                if stream is not None:
                    stream.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print(json.dumps({"checks": CHECKS, "fresh_stack_required": True, "fix_source": "1-18",
                          "norm": "ADR-0003 §4/§16",
                          "registration_mails": 1, "password_attempts": 3}))
        return 0
    if not args.state_dir or not args.output_dir:
        parser.error("--state-dir and --output-dir are required for execution")
    support = runpy.run_path(str(HERE / "support.py"))
    chains = runpy.run_path(str(HERE / "chains.py"))
    evidence = support["Evidence"]()
    evidence.begin()
    try:
        stack = support["Stack"](args.state_dir)
        source = support["person"](stack, "race-source")
        for kind in ("valid", "revoked", "expired"):
            evidence.check(f"b.F1.foreign-{kind}-cookie", "foreign cookie supplied → target login succeeds; foreign and unpresented target sessions unchanged",
                           lambda kind=kind: login_control(stack, source, support, chains, kind),
                           "ADR-0003 §4; fix source: ticket 1-18", "fresh stack; foreign " + kind + " cookie supplied → target login")
        evidence.check("a.F2.delete-create-race", "ADR-0003 §16: create 401, no organization, deleted user without memberships",
                       lambda: delete_create_race(stack, source, support, chains), "ADR-0003 §16; fix source: 1-18; tenancy_creator_lock; account_delete_request",
                       "hold user row → HTTP create waits → same-session account delete → COMMIT")
    except Exception as error:
        evidence.check("race.setup", "fresh fixture available", lambda: chains["setup_failed"](type(error).__name__),
                       "race.py", "fresh owned live_stack", candidate="harness-or-environment")
    return evidence.write(args.output_dir, {"deferred": []})


if __name__ == "__main__":
    raise SystemExit(main())
