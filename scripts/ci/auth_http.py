#!/usr/bin/env python3
"""Finite auth HTTP/SMTP scenarios against an already running, owned fixture.

No production defaults or secrets. Every request and response is checked against
its operation, status, schema, and required response headers when --schema is set.
"""
from __future__ import annotations

import argparse
import http.client
import json
import re
import runpy
import subprocess
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
# Contract 0-40 bounds an outage delay at 300 s. createExport's other 503,
# the full exports storage budget (4-06 D-4, finding B2-16), documents
# Retry-After 3600; the schema check below holds the bound to the contract.
OUTAGE_RETRY_MAX = 300
LONG_RETRY_MAX = {"createExport": 3600}
MAIL_MESSAGES = runpy.run_path(str(Path(__file__).with_name("mailpit_pages.py")))["messages"]
OPERATIONS = {
    "getSession",
    "login",
    "logout",
    "register",
    "confirmRegistration",
    "requestRecovery",
    "confirmRecovery",
    "reauthenticate",
    "confirmEmailChange",
    "getMe",
    "updateMe",
    "changePassword",
    "requestEmailChange",
    "cancelEmailChange",
    "listMySessions",
    "revokeMySession",
    "revokeOtherSessions",
    "listMySecurityEvents",
    "getAuthMethods",
    "startGoogle",
    "completeGoogle",
    "getMySignInMethods",
    "disconnectGoogle",
}


class Harness:
    last_headers: dict[str, str] = {}

    def __init__(self, base: str, mailpit: str, schema: bool) -> None:
        self.base = urllib.parse.urlsplit(base)
        hostname = self.base.hostname
        assert hostname is not None
        self.hostname = hostname
        self.origin = f"{self.base.scheme}://{self.base.netloc}"
        self.mailpit = mailpit
        self.ua = "Mozilla/5.0 Firefox/125.0 canary.user@example.test 203.0.113.42 canary-private-alpha"
        self.tokens: set[str] = set()
        self.cookie = ""
        self.csrf = ""
        self.seen: set[str] = set()
        self.count = 0
        self.validators: dict[tuple[str, str], Any] = {}
        self.operations: dict[tuple[str, str], Any] = {}
        self.contract: Any = None
        if schema:
            import yaml  # type: ignore[import-untyped]
            from jsonschema import Draft202012Validator, FormatChecker

            self.contract = yaml.safe_load(
                (ROOT / "docs/contracts/api.openapi.yaml").read_text()
            )
            for path, methods in self.contract["paths"].items():
                for method, op in methods.items():
                    if isinstance(op, dict) and op.get("operationId") in OPERATIONS:
                        self.operations[(method.upper(), "/api" + path)] = op
            assert len(self.operations) == 23
            self.validator = Draft202012Validator
            self.formats = FormatChecker()

    def resolve(self, value: Any) -> Any:
        while isinstance(value, dict) and "$ref" in value:
            ref = value["$ref"]
            assert ref.startswith("#/")
            value = self.contract
            for part in ref[2:].split("/"):
                value = value[part]
        return value

    def request(
        self,
        method: str,
        path: str,
        expected: int | tuple[int, ...],
        operation: str,
        body: Any = None,
        headers: dict[str, str] | None = None,
        authenticated: bool = True,
        raw: bytes | None = None,
    ) -> Any:
        sent = {"Origin": self.origin, "User-Agent": self.ua}
        if authenticated and self.cookie:
            sent.update({"Cookie": self.cookie, "X-CSRF-Token": self.csrf})
        if body is not None:
            sent["Content-Type"] = "application/json"
            raw = json.dumps(body, ensure_ascii=False).encode()
        if headers:
            for key, value in headers.items():
                if value == "__absent__":
                    sent.pop(key, None)
                else:
                    sent[key] = value
        connection = http.client.HTTPConnection(
            self.hostname, self.base.port, timeout=35
        )
        connection.request(method, path, body=raw, headers=sent)
        response = connection.getresponse()
        data = response.read()
        received = {k.lower(): v for k, v in response.getheaders()}
        self.last_headers = received
        connection.close()
        assert (
            response.status in (expected if isinstance(expected, tuple) else (expected,))
        ), f"{operation}: expected {expected}, got {response.status} {data[:200]!r}"
        payload = self.check_answer(method, path, operation, response.status, response.getheaders(), data)
        if received.get("set-cookie", "").startswith("__Host-mlk_session="):
            self.cookie = received["set-cookie"].split(";", 1)[0]
            value = self.cookie.split("=", 1)[1]
            if value:
                self.tokens.add(value)
        if payload and "csrf_token" in payload:
            self.csrf = payload["csrf_token"]
        self.seen.add(operation)
        self.count += 1
        return payload

    def check_answer(
        self,
        method: str,
        path: str,
        operation: str,
        status: int,
        headers: list[tuple[str, str]],
        data: bytes,
    ) -> Any:
        """Holds one answer to its operation in the contract; returns its body."""
        received = {k.lower(): v for k, v in headers}
        assert received.get("cache-control") == "no-store", operation
        for key, value in headers:
            if key.lower() == "set-cookie":
                assert "domain=" not in value.lower()
                assert all(
                    part in value
                    for part in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"]
                )
                assert re.search(r"Max-Age=\d+", value)
        payload = json.loads(data) if data else None
        request_id = received.get("x-request-id", "")
        assert str(uuid.UUID(request_id)) == request_id
        if status >= 400:
            assert payload is not None
            assert payload["request_id"] == request_id
        if self.contract:
            clean_path = urllib.parse.urlsplit(path).path
            if clean_path.startswith("/api/me/sessions/") and not clean_path.endswith(
                "revoke-others"
            ):
                clean_path = "/api/me/sessions/{session_id}"
            op = self.operations[(method, clean_path)]
            assert op["operationId"] == operation
            assert (
                str(status) in op["responses"]
            ), f"{operation}: undocumented status {status}"
            contract = self.resolve(op["responses"][str(status)])
            content = contract.get("content", {})
            if content:
                assert (
                    received.get("content-type", "").split(";")[0] == "application/json"
                )
                definition = self.resolve(content["application/json"]["schema"])
                # Local references resolve against the full OpenAPI document.
                from jsonschema import RefResolver

                validator = self.validator(
                    definition,
                    resolver=RefResolver.from_schema(self.contract),
                    format_checker=self.formats,
                )
                failures = list(validator.iter_errors(payload))
                assert (
                    not failures
                ), f"{operation}: schema violation at {[list(e.path) for e in failures]}"
            else:
                assert not data, f"{operation}: response must be empty"
            for key, definition in contract.get("headers", {}).items():
                # SessionCookie is conditional on confirmEmailChange, and on
                # acceptInvitation, which keeps the caller's own session.
                if operation in ("confirmEmailChange", "acceptInvitation") and key.lower() == "set-cookie":
                    continue
                assert key.lower() in received, f"{operation}: missing header {key}"
        if status in (429, 503):
            assert int(received["retry-after"]) >= 1
        if status == 503:
            # Contract 0-40: AuthUnavailable carries only these fields and a bounded delay.
            bound = LONG_RETRY_MAX.get(operation, OUTAGE_RETRY_MAX)
            assert int(received["retry-after"]) <= bound, operation
            if self.contract:
                header = self.resolve(op["responses"]["503"]).get("headers", {}).get("Retry-After", {})
                documented = self.resolve(header).get("schema", {}).get("maximum", OUTAGE_RETRY_MAX)
                assert bound == documented, f"{operation}: Retry-After bound {bound}, contract {documented}"
            assert set(payload) <= {"code", "message", "request_id"}, payload
            assert payload["code"] == "temporarily_unavailable", payload
        return payload

    def mail_messages(self, deadline: float) -> list[dict[str, Any]]:
        return MAIL_MESSAGES(self.mailpit, deadline)

    def token(self, recipient: str, path: str = "/confirm-email") -> str:
        deadline = time.monotonic() + 35
        while time.monotonic() < deadline:
            for message in self.mail_messages(deadline):
                if not any(
                    item["Address"].lower() == recipient.lower()
                    for item in message["To"]
                ):
                    continue
                with urllib.request.urlopen(
                    self.mailpit + "/api/v1/message/" + message["ID"], timeout=3
                ) as response:
                    full = json.load(response)
                match = re.search(
                    re.escape(path) + r"#t=([A-Za-z0-9_-]{43})", full.get("Text", "")
                )
                if match:
                    self.tokens.add(match[1])
                    return match[1]
            time.sleep(0.15)
        raise AssertionError(
            "outbox did not deliver a token to the owned Mailpit fixture"
        )

    def register(self, email: str, password: str) -> Any:
        self.request(
            "POST",
            "/api/auth/register",
            202,
            "register",
            {"email": email},
            authenticated=False,
        )
        token = self.token(email.strip())
        self.request(
            "POST",
            "/api/auth/register/confirm",
            422,
            "confirmRegistration",
            {"token": token, "password": "short"},
            authenticated=False,
        )
        return self.request(
            "POST",
            "/api/auth/register/confirm",
            200,
            "confirmRegistration",
            {"token": token, "password": password},
            authenticated=False,
        )


def snapshot(container: str, database: str = "metrilark104") -> str:
    sql = """SELECT md5(string_agg(row_to_json(t)::text, '' ORDER BY row_to_json(t)::text)) FROM (
      SELECT 'user' AS kind,to_jsonb(u) AS row FROM public.\"user\" u UNION ALL
      SELECT 'token',to_jsonb(t) FROM public.one_time_token t UNION ALL
      SELECT 'identity',to_jsonb(i) FROM public.user_identity i UNION ALL
      SELECT 'request',to_jsonb(r) FROM public.registration_request r UNION ALL
      SELECT 'event',to_jsonb(e) FROM public.account_event e UNION ALL
      SELECT 'outbox',to_jsonb(o) FROM public.notification_outbox o
    ) t"""
    return subprocess.check_output(
        [
            "docker",
            "exec",
            container,
            "psql",
            "-U",
            "postgres",
            "-d",
            database,
            "-Atc",
            sql,
        ],
        text=True,
    ).strip()


def field_code(payload: Any) -> str:
    return payload["details"]["fields"][0]["code"]


def expire_tokens(container: str, kind: str) -> None:
    subprocess.run(
        [
            "docker",
            "exec",
            container,
            "psql",
            "-U",
            "postgres",
            "-d",
            "metrilark104",
            "-Atc",
            "UPDATE public.one_time_token SET expires_at=now()-interval '1 second'"
            f" WHERE kind='{kind}' AND consumed_at IS NULL",
        ],
        check=True,
        capture_output=True,
    )


def email_shapes(h: Harness) -> None:
    """Both 422 email codes over HTTP, before any mail budget is spent."""
    for address, code in [
        ("not-an-email", "email_invalid"),
        ("é@example.test", "email_unsupported"),
    ]:
        payload = h.request(
            "POST",
            "/api/auth/register",
            422,
            "register",
            {"email": address},
            authenticated=False,
        )
        assert field_code(payload) == code, f"register {address!r}: {payload}"


def normalization_vectors(h: Harness) -> None:
    """0-39 raw inputs are accepted/rejected after normalization, not by schema length."""
    vectors = json.loads((ROOT / "docs/contracts/fixtures/vectors/auth.json").read_text())
    for index, vector in enumerate(vectors["emails"]):
        expected = 422 if "field_code" in vector else 202
        payload = h.request(
            "POST", "/api/auth/recovery", expected, "requestRecovery",
            {"email": vector["input"]},
            {"X-Forwarded-For": f"100.81.{index}.1"}, authenticated=False,
        )
        if expected == 422:
            assert field_code(payload) == vector["field_code"], vector["id"]
    for index, vector in enumerate(vectors["passwords"]):
        caller = Harness(h.origin, h.mailpit, h.contract is not None)
        forwarded = {"X-Forwarded-For": f"100.80.{index}.1"}
        address = f"vector-{index}-{time.time_ns()}@example.test"
        caller.request("POST", "/api/auth/register", 202, "register", {"email": address}, forwarded, authenticated=False)
        token = caller.token(address)
        valid_length = vector["new_length_valid"]
        payload = caller.request(
            "POST", "/api/auth/register/confirm", (200, 422) if valid_length else 422,
            "confirmRegistration", {"token": token, "password": vector["input"]},
            forwarded, authenticated=False,
        )
        if not valid_length:
            expected = "too_long" if vector["normalized_length"] > 128 else "password_too_short"
            assert field_code(payload) == expected, vector["id"]
        elif "details" in payload:
            # 0-39 length acceptance does not bypass the independent offline filter.
            assert field_code(payload) == "password_breached", vector["id"]
        else:
            assert caller.cookie.startswith("__Host-mlk_session="), vector["id"]
        h.tokens.update(caller.tokens)
    print(f"auth-normalization-vectors PASS passwords={len(vectors['passwords'])} emails={len(vectors['emails'])}")


def repeated_request_ids_are_replaced(h: Harness) -> None:
    """Exercise the real API policy with two individually valid Caddy ids."""
    supplied = [str(uuid.uuid4()), str(uuid.uuid4())]
    connection = http.client.HTTPConnection(h.hostname, h.base.port, timeout=35)
    connection.putrequest("GET", "/api/session")
    for value in supplied:
        connection.putheader("X-Request-Id", value)
    connection.endheaders()
    response = connection.getresponse()
    payload = json.loads(response.read())
    generated = response.getheader("X-Request-Id")
    connection.close()
    assert response.status == 401
    assert generated not in supplied and str(uuid.UUID(generated)) == generated
    assert payload["request_id"] == generated


def dead_tokens(
    h: Harness, container: str, recovery: str, address: str, password: str
) -> None:
    """A used token and an expired token are both rejected with 422 token_invalid."""
    replay = h.request(
        "POST",
        "/api/auth/recovery/confirm",
        422,
        "confirmRecovery",
        {"token": recovery, "password": password + "again"},
        authenticated=False,
    )
    assert replay["code"] == "token_invalid", replay
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": password})
    h.request(
        "POST",
        "/api/me/email",
        202,
        "requestEmailChange",
        {"email": "expired-" + address},
    )
    token = h.token("expired-" + address, "/confirm-email-change")
    expire_tokens(container, "email_change")
    expired = h.request(
        "POST", "/api/auth/email/confirm", 422, "confirmEmailChange", {"token": token}
    )
    assert expired["code"] == "token_invalid", expired


def login_lockout(h: Harness, address: str) -> None:
    """Three wrong passwords lock the address; the fourth attempt gets 429 with Retry-After.

    The requests come from their own forwarded address, so the per-prefix login window
    spent by the rest of the scenario does not decide the outcome.
    """
    forwarded = {"X-Forwarded-For": "198.51.100.1, 203.0.113.9"}
    attempt = {"email": address, "password": "a-wrong-password-for-lockout"}
    for _ in range(3):
        h.request(
            "POST",
            "/api/auth/login",
            401,
            "login",
            attempt,
            forwarded,
            authenticated=False,
        )
    locked = h.request(
        "POST", "/api/auth/login", 429, "login", attempt, forwarded, authenticated=False
    )
    assert locked["code"] == "rate_limited", locked


def admin_sql(container: str, sql: str) -> None:
    """Runs against the maintenance database, so it works while metrilark104 is closed."""
    subprocess.run(
        [
            "docker",
            "exec",
            container,
            "psql",
            "-U",
            "postgres",
            "-d",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "-Atc",
            sql,
        ],
        check=True,
        capture_output=True,
    )


DROP_SESSIONS = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname='metrilark104' AND pid<>pg_backend_pid()"


def database_open(container: str, open_: bool) -> None:
    admin_sql(
        container, f"ALTER DATABASE metrilark104 ALLOW_CONNECTIONS {str(open_).lower()}"
    )
    admin_sql(container, DROP_SESSIONS)


def database_read_only(container: str, read_only: bool) -> None:
    value = "on" if read_only else "off"
    admin_sql(
        container,
        f"ALTER DATABASE metrilark104 SET default_transaction_read_only = {value}",
    )
    admin_sql(container, DROP_SESSIONS)


FAKE_TOKEN = "A" * 43
OUTAGE_CALLS = [
    ("GET", "/api/session", "getSession", None),
    ("POST", "/api/auth/logout", "logout", None),
    (
        "POST",
        "/api/auth/login",
        "login",
        {"email": "absent@example.test", "password": "a-test-password-unique-2026!"},
    ),
    ("POST", "/api/auth/register", "register", {"email": "absent@example.test"}),
    (
        "POST",
        "/api/auth/register/confirm",
        "confirmRegistration",
        {"token": FAKE_TOKEN, "password": "a-test-password-unique-2026!"},
    ),
    ("POST", "/api/auth/recovery", "requestRecovery", {"email": "absent@example.test"}),
    (
        "POST",
        "/api/auth/recovery/confirm",
        "confirmRecovery",
        {"token": FAKE_TOKEN, "password": "a-test-password-unique-2026!"},
    ),
    (
        "POST",
        "/api/auth/reauth",
        "reauthenticate",
        {"password": "a-test-password-unique-2026!"},
    ),
    ("POST", "/api/auth/email/confirm", "confirmEmailChange", {"token": FAKE_TOKEN}),
    ("GET", "/api/me", "getMe", None),
    ("PATCH", "/api/me", "updateMe", {"name": "Outage"}),
    (
        "POST",
        "/api/me/password",
        "changePassword",
        {"new_password": "another-test-password-2026!"},
    ),
    ("POST", "/api/me/email", "requestEmailChange", {"email": "absent@example.test"}),
    ("DELETE", "/api/me/email", "cancelEmailChange", None),
    ("GET", "/api/me/sessions", "listMySessions", None),
    (
        "DELETE",
        "/api/me/sessions/ses_00000000000000000000000000",
        "revokeMySession",
        None,
    ),
    ("POST", "/api/me/sessions/revoke-others", "revokeOtherSessions", None),
    ("GET", "/api/me/security-events", "listMySecurityEvents", None),
    ("GET", "/api/auth/methods", "getAuthMethods", None),
    ("POST", "/api/auth/google/start", "startGoogle", {"intent": "sign_in"}),
    ("POST", "/api/auth/google/complete", "completeGoogle", {"code": "c", "state": "s"}),
    ("GET", "/api/me/sign-in-methods", "getMySignInMethods", None),
    ("DELETE", "/api/me/google", "disconnectGoogle", None),
]


def same_answer(first: Any, second: Any) -> bool:
    drop = {"request_id"}
    return {k: v for k, v in first.items() if k not in drop} == {
        k: v for k, v in second.items() if k not in drop
    }


def outage(h: Harness, container: str, existing: str, password: str) -> None:
    """Contract 0-40 for 1-04: a database that is down or read-only gives 503 everywhere,
    the same 503 for known and unknown addresses, and never ends the session."""
    cookie = h.cookie
    database_open(container, False)
    try:
        for index, (method, path, operation, body) in enumerate(OUTAGE_CALLS):
            # Its own forwarded address per call, so spent login/mail windows do not answer first.
            h.request(
                method,
                path,
                503,
                operation,
                body,
                {"X-Forwarded-For": f"198.18.{index}.1"},
            )
            assert (
                "set-cookie" not in h.last_headers
            ), f"{operation}: 503 must not touch cookies"
            assert h.cookie == cookie
        h.request(
            "POST",
            "/api/auth/register",
            415,
            "register",
            headers={"Content-Type": "text/html"},
            authenticated=False,
            raw=b"",
        )
        h.request(
            "POST",
            "/api/auth/register",
            400,
            "register",
            headers={"Content-Type": "application/json"},
            authenticated=False,
            raw=b"{",
        )
        h.request(
            "POST",
            "/api/auth/login",
            403,
            "login",
            {"email": existing, "password": password},
            {"Origin": "null"},
            authenticated=False,
        )
        known = h.request(
            "POST",
            "/api/auth/login",
            503,
            "login",
            {"email": existing, "password": password},
            {"X-Forwarded-For": "198.18.100.1"},
            authenticated=False,
        )
        unknown = h.request(
            "POST",
            "/api/auth/login",
            503,
            "login",
            {"email": "absent-" + existing, "password": password},
            {"X-Forwarded-For": "198.18.100.2"},
            authenticated=False,
        )
        assert same_answer(known, unknown)
    finally:
        database_open(container, True)
    h.request("GET", "/api/session", 200, "getSession")
    read_only_parity(h, container, existing, password)
    h.request("GET", "/api/session", 200, "getSession")


def read_only_parity(h: Harness, container: str, existing: str, password: str) -> None:
    """After failover the database reads but refuses writes: answers must not depend on the address."""
    absent = "absent-" + existing
    calls = [
        (
            "/api/auth/login",
            "login",
            lambda address: {"email": address, "password": password},
            False,
        ),
        ("/api/auth/register", "register", lambda address: {"email": address}, False),
        (
            "/api/auth/recovery",
            "requestRecovery",
            lambda address: {"email": address},
            False,
        ),
        (
            "/api/me/email",
            "requestEmailChange",
            lambda address: {"email": address},
            True,
        ),
    ]
    database_read_only(container, True)
    try:
        for index, (path, operation, body, authenticated) in enumerate(calls):
            answers = [
                h.request(
                    "POST",
                    path,
                    503,
                    operation,
                    body(address),
                    {"X-Forwarded-For": f"198.19.{index}.{n}"},
                    authenticated=authenticated,
                )
                for n, address in enumerate((existing, absent))
            ]
            assert same_answer(
                *answers
            ), f"{operation}: read-only answer depends on the address"
    finally:
        database_read_only(container, False)


def control_names(h: Harness) -> None:
    """Server and contract agree on names: no Unicode Cc (C0, DEL, C1) characters.
    A C1 character slipped past the schema once (schemathesis, PATCH /me)."""
    for name in ["X\u008d", "a\tb", "\u007f"]:
        h.request("PATCH", "/api/me", 422, "updateMe", {"name": name})
        if h.contract:
            schema = h.resolve(h.contract["components"]["schemas"]["UserPatch"])
            assert list(h.validator(schema).iter_errors({"name": name})), name


def google_off(h: Harness) -> None:
    """The default configuration: no Google, and nothing to disconnect (ADR-0014).
    Called with a fresh step-up. The flow itself is tested against a loopback
    stand-in in crates/api/src/google/http_tests; google_contract.py holds the
    answers of that suite to the contract."""
    methods = h.request("GET", "/api/auth/methods", 200, "getAuthMethods", authenticated=False)
    assert methods == {"google": False}
    for path, operation, body in OFF_CALLS:
        h.request("POST", path, 404, operation, body, authenticated=False)
        assert "set-cookie" not in h.last_headers, operation
    mine = h.request("GET", "/api/me/sign-in-methods", 200, "getMySignInMethods")
    assert mine == {"password": True, "google": None, "google_available": False, "step_up": "password"}
    h.request("DELETE", "/api/me/google", 404, "disconnectGoogle")


OFF_CALLS = [
    ("/api/auth/google/start", "startGoogle", {"intent": "sign_in"}),
    ("/api/auth/google/complete", "completeGoogle", {"code": "c", "state": "s"}),
]


def run(h: Harness, container: str) -> None:
    password = "a-test-password-unique-2026!"
    suffix = str(time.time_ns())
    email = f"auth-{suffix}@example.test"
    h.request("GET", "/api/session", 401, "getSession", authenticated=False)
    for headers in [
        {"Origin": "__absent__"},
        {"Origin": "null"},
        {"Sec-Fetch-Site": "same-site"},
        {"Origin": "https://ingest.example.test"},
    ]:
        h.request(
            "POST",
            "/api/auth/login",
            403,
            "login",
            {"email": email, "password": password},
            headers,
            authenticated=False,
        )
    for content in ["text/html", "application/x-www-form-urlencoded"]:
        h.request(
            "POST",
            "/api/auth/register",
            415,
            "register",
            headers={"Content-Type": content},
            authenticated=False,
            raw=b"",
        )
    h.request(
        "POST",
        "/api/auth/register",
        400,
        "register",
        headers={"Content-Type": "application/json"},
        raw=b"{",
        authenticated=False,
    )
    h.request(
        "POST",
        "/api/auth/register",
        422,
        "register",
        {"email": email, "unknown": True},
        authenticated=False,
    )
    repeated_request_ids_are_replaced(h)
    normalization_vectors(h)
    email_shapes(h)
    session = h.register(" \t" + email + "\u3000", password)
    inventory = json.loads((ROOT / "scripts/ci/auth_operations.json").read_text())
    for operation in inventory:
        if operation["method"] == "get":
            continue
        route = ("/api" + operation["path"]).replace(
            "{session_id}", "ses_00000000000000000000000000"
        )
        h.request(
            operation["method"].upper(),
            route,
            415,
            operation["operationId"],
            headers={"Content-Type": "text/html"},
            raw=b"",
        )

    assert session["session"]["reauth_valid_until"] is None
    own = session["session"]["id"]
    h.request(
        "POST",
        "/api/me/password",
        403,
        "changePassword",
        {"new_password": password + "new"},
    )
    h.request(
        "PATCH", "/api/me", 403, "updateMe", {"name": "A"}, {"X-CSRF-Token": "bad"}
    )
    h.request("PATCH", "/api/me", 422, "updateMe", {"name": "A", "extra": 1})
    control_names(h)
    h.request("PATCH", "/api/me", 200, "updateMe", {"name": "Owned auth fixture"})
    h.request("POST", "/api/auth/reauth", 403, "reauthenticate", {"password": "wrong"})
    reauth = h.request(
        "POST", "/api/auth/reauth", 200, "reauthenticate", {"password": password}
    )
    assert reauth["reauth_at"] < reauth["valid_until"]
    assert h.request("GET", "/api/session", 200, "getSession")["session"]["id"] == own
    google_off(h)
    before = snapshot(container)
    for _ in range(2):
        h.request("GET", "/api/me", 200, "getMe")
        h.request("GET", "/api/session", 200, "getSession")
        h.request("GET", "/api/me/sessions", 200, "listMySessions")
        h.request("GET", "/api/me/security-events?limit=1", 200, "listMySecurityEvents")
    assert before == snapshot(container), "safe methods changed business state"
    h.request("GET", "/api/me/security-events?cursor=bad", 422, "listMySecurityEvents")
    page = h.request(
        "GET", "/api/me/security-events?limit=1", 200, "listMySecurityEvents"
    )
    if page["next_cursor"]:
        h.request(
            "GET",
            "/api/me/security-events?cursor=" + urllib.parse.quote(page["next_cursor"]),
            200,
            "listMySecurityEvents",
        )
    h.request(
        "POST", "/api/me/email", 202, "requestEmailChange", {"email": "new-" + email}
    )
    h.request("DELETE", "/api/me/email", 204, "cancelEmailChange")
    h.request(
        "POST", "/api/me/email", 202, "requestEmailChange", {"email": "next-" + email}
    )
    token = h.token("next-" + email, "/confirm-email-change")
    h.request(
        "POST", "/api/auth/email/confirm", 204, "confirmEmailChange", {"token": token}
    )
    h.request("GET", "/api/session", 200, "getSession")
    h.request(
        "POST",
        "/api/auth/login",
        200,
        "login",
        {"email": "next-" + email, "password": password},
        authenticated=False,
    )
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": password})
    h.request(
        "POST",
        "/api/me/password",
        204,
        "changePassword",
        {"new_password": password + "new"},
    )
    h.request("GET", "/api/session", 200, "getSession")
    h.request("POST", "/api/me/sessions/revoke-others", 204, "revokeOtherSessions")
    h.request(
        "DELETE",
        "/api/me/sessions/ses_00000000000000000000000000",
        404,
        "revokeMySession",
    )
    own = h.request("GET", "/api/session", 200, "getSession")["session"]["id"]
    h.request("DELETE", "/api/me/sessions/" + own, 204, "revokeMySession")
    h.request("GET", "/api/session", 401, "getSession")
    h.request(
        "POST",
        "/api/auth/recovery",
        202,
        "requestRecovery",
        {"email": "next-" + email},
        authenticated=False,
    )
    token = h.token("next-" + email, "/recover")
    h.request(
        "POST",
        "/api/auth/recovery/confirm",
        200,
        "confirmRecovery",
        {"token": token, "password": password + "recovered"},
        authenticated=False,
    )
    dead_tokens(h, container, token, email, password + "recovered")
    h.request("POST", "/api/auth/logout", 204, "logout")
    login_lockout(h, "next-" + email)
    for index, unicode_password in enumerate(["ﬃ" * 5, "a\u030a" * 65]):
        address = f"unicode-{index}-{suffix}@example.test"
        if index == 0:
            h.ua = "HbbTV/1.5.1 (; Vendor; Model; 1.0; canary-private-alpha; canary-private-beta)"
        h.register(address, unicode_password)
        labels = h.request("GET", "/api/me/sessions", 200, "listMySessions")
        assert not any(
            marker in json.dumps(labels)
            for marker in ["canary-private", "canary.user", "203.0.113.42", "125.0"]
        ), "private User-Agent component persisted"
        h.request(
            "POST",
            "/api/auth/login",
            200,
            "login",
            {"email": address, "password": unicode_password},
            authenticated=False,
        )
        h.request(
            "POST",
            "/api/auth/reauth",
            200,
            "reauthenticate",
            {"password": unicode_password},
        )
        h.request("POST", "/api/auth/logout", 204, "logout")
    # Leave a live session behind so later fuzzing reaches authenticated handlers.
    # A separate forwarded address keeps this login out of the spent prefix window.
    h.request(
        "POST",
        "/api/auth/login",
        200,
        "login",
        {"email": address, "password": unicode_password},
        {"X-Forwarded-For": "203.0.113.20"},
        authenticated=False,
    )
    outage(h, container, address, unicode_password)
    assert h.seen == OPERATIONS, f"missing operations: {sorted(OPERATIONS-h.seen)}"
    print(
        f"auth-http PASS requests={h.count} operations={len(h.seen)} schema={h.contract is not None}"
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--api", default="http://127.0.0.1:18094")
    parser.add_argument("--mailpit", default="http://127.0.0.1:18084")
    parser.add_argument("--container", default="metrilark104-auth-pg")
    parser.add_argument("--schema", action="store_true")
    parser.add_argument("--wal-canary", action="store_true")
    args = parser.parse_args()
    harness = Harness(args.api, args.mailpit, args.schema)
    run(harness, args.container)
    if args.wal_canary:
        runpy.run_path(str(Path(__file__).with_name("auth_wal_canary.py")))["check"](
            args.container, harness.tokens
        )


if __name__ == "__main__":
    main()
