"""Owned live-stack HTTPS transport and bounded evidence collection (stdlib)."""
from __future__ import annotations

import copy
from contextvars import ContextVar
import hashlib
import json
import re
import runpy
import ssl
import subprocess
import time
import urllib.parse
import uuid
from dataclasses import dataclass, replace
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any, Callable

ROOT = Path(__file__).resolve().parents[2]
AUTH = runpy.run_path(str(ROOT / "scripts/ci/auth_http.py"))
TENANCY = runpy.run_path(str(ROOT / "scripts/ci/tenancy_http.py"))
LIVE = runpy.run_path(str(ROOT / "scripts/dev/live_stack.py"))
PASSWORD = TENANCY["PASSWORD"]
DIAGNOSTICS = runpy.run_path(str(Path(__file__).with_name("diagnostics.py")))
INVITATION_MAIL = runpy.run_path(str(Path(__file__).with_name("invitation_mail.py")))
REDACTOR = DIAGNOSTICS["Redactor"]()
REDACTOR.remember(PASSWORD, "password")
# The audit a file download writes: ADR-0003 п. 1 allows this GET write by name.
DOWNLOAD_AUDIT_ACTION = "export.downloaded"
OBSERVATIONS: ContextVar[list[dict[str, Any]] | None] = ContextVar("gate_http_observations", default=None)


@dataclass(frozen=True)
class NeedsVerdict:
    fact: str
    contract: tuple[str, ...]

    def __post_init__(self) -> None:
        if not isinstance(self.fact, str) or not self.fact.strip():
            raise ValueError("needs-verdict requires a nonempty observed fact")
        if not isinstance(self.contract, tuple) or not self.contract or not all(isinstance(quote, str) and quote.strip() for quote in self.contract):
            raise ValueError("needs-verdict requires nonempty contract quotes")


def needs_verdict(fact: str, contract: tuple[str, ...] = ()) -> NeedsVerdict:
    return NeedsVerdict(fact, contract)


@dataclass(frozen=True)
class Response:
    status: int
    headers: dict[str, str]
    payload: Any
    raw: bytes
    header_values: tuple[tuple[str, str], ...] = ()
    request_path: str = ""


def headers_all(response: Response, name: str) -> tuple[str, ...]:
    key = name.lower()
    if response.header_values:
        return tuple(value for header, value in response.header_values if header.lower() == key)
    return (response.headers[key],) if key in response.headers else ()


def cache_directives(response: Response) -> frozenset[str]:
    return frozenset(part.strip().lower().split("=", 1)[0].strip()
                     for value in headers_all(response, "cache-control") for part in value.split(",") if part.strip())


def validate_api_cache(response: Response) -> None:
    directives = cache_directives(response)
    assert "no-store" in directives, "API response lacks no-store"
    assert not {"public", "s-maxage"} & directives, "API response has contradictory shared cache directives"


class Evidence:
    def __init__(self) -> None:
        self.rows: list[dict[str, Any]] = []

    def begin(self) -> None:
        """A fresh phase/setup capture prevents diagnostics from an earlier phase."""
        OBSERVATIONS.set([])

    def observations(self) -> list[dict[str, Any]]:
        return list(OBSERVATIONS.get() or [])

    def check(self, scenario: str, expected: str, action: Callable[[], Any], where: str,
              repro: str, *, candidate: str = "product",
              observations: list[dict[str, Any]] | None = None) -> None:
        started = time.monotonic()
        captured: list[dict[str, Any]] = []
        token = OBSERVATIONS.set(captured)
        finding = None
        failure = None
        try:
            result = action()
            classification = "needs-verdict" if isinstance(result, NeedsVerdict) else "pass"
            message = result.fact if isinstance(result, NeedsVerdict) else str(result)
            contract = result.contract if isinstance(result, NeedsVerdict) else ()
        except Exception as error:
            classification, message, contract = "difference", f"{type(error).__name__}: {error}", ()
            source: BaseException | None = error
            while source is not None:
                if getattr(source, "http_observations", None) is not None:
                    failure = source.http_observations
                    break
                source = source.__cause__
            kind = candidate if isinstance(error, AssertionError) else "harness-or-environment"
            finding = {"kind": kind, "what": message, "where": where, "repro": repro}
        finally:
            OBSERVATIONS.reset(token)
        parent = OBSERVATIONS.get()
        if parent is not None:
            parent.extend(captured)
        trace = observations if observations is not None else captured
        failed_trace = failure if failure is not None else trace
        actual = {"message": message, "http": failed_trace[-1] if failed_trace else
                  REDACTOR.http("[none]", "[no HTTP request in this check]"), "trace": trace[-12:], "trace_omitted": max(0, len(trace) - 12)}
        if contract:
            actual["contract_quotes"] = contract
        row = {"scenario": scenario, "expected": expected, "actual": actual,
               "classification": classification, "difference": classification == "difference",
               "elapsed_seconds": round(time.monotonic() - started, 3)}
        if finding is not None:
            row["candidate_finding"] = finding
        row = REDACTOR.value(row)
        self.rows.append(row)
        if classification == "needs-verdict":
            print("NEEDS-VERDICT | " + row["scenario"], flush=True)
            print("contract=" + "; ".join(row["actual"].get("contract_quotes", ())), flush=True)
        print(f"{row['scenario']} | classification={classification} | expected={row['expected']} | actual="
              + json.dumps(row["actual"], ensure_ascii=False), flush=True)

    def write(self, output: Path, inventory: dict[str, Any]) -> int:
        output.mkdir(parents=True, exist_ok=True)
        data = {"kind": "stage-1-preparation-execution", "stage_verdict": None,
                "scenarios": self.rows, "differences": sum(r["difference"] for r in self.rows),
                "needs_verdict": sum(r["classification"] == "needs-verdict" for r in self.rows),
                "deferred": inventory["deferred"]}
        (output / "http-results.json").write_text(json.dumps(REDACTOR.value(data), ensure_ascii=False, indent=2) + "\n")
        return 1 if data["differences"] else 0


def snapshot_failure(error: Exception) -> None:
    if getattr(error, "http_observations", None) is None:
        error.http_observations = list(OBSERVATIONS.get() or [])


def assert_equal(actual: Any, expected: Any, message: str = "") -> str:
    if actual != expected:
        where = snapshot_difference(expected, actual) if isinstance(actual, SnapshotDigest) and isinstance(expected, SnapshotDigest) else ""
        error = AssertionError(f"{message}: expected {expected!r}, actual {actual!r}{where}")
        snapshot_failure(error)
        raise error
    return str(actual)


BILLING_TIMERS_JOB = "billing_timers"
# crates/storage/src/billing/timer.rs TASK_LOCK (-0x2350_0000_0000_0002): the session lock a pass holds.
BILLING_TIMER_TASK_LOCK = -0x2350_0000_0000_0002


class Stack:
    def __init__(self, state_dir: Path) -> None:
        namespace = LIVE["read_state"].__globals__
        namespace["STATE"] = state_dir.resolve() / "stack.env"
        self.state = LIVE["read_state"]()
        self.stack = self.state["METRILARK_LIVE_STACK"]
        self.container = self.state["METRILARK_LIVE_PG_CONTAINER"]
        self.origin = self.state["METRILARK_LIVE_BASE_URL"]
        self.mailpit = self.state["METRILARK_LIVE_MAILPIT_URL"]
        self.database = LIVE["DATABASE"]
        self.base = urllib.parse.urlsplit(self.origin)
        if self.base.scheme != "https" or self.base.hostname != LIVE["APP_HOST"]:
            raise ValueError("only the live_stack HTTPS app origin is accepted")
        for role in ("PG", "CADDY"):
            container = self.state[f"METRILARK_LIVE_{role}_CONTAINER"]
            result = subprocess.check_output(["docker", "inspect", "--format",
                '{{index .Config.Labels "metrilark.live.stack"}}', container], text=True, timeout=10).strip()
            assert_equal(result, self.stack, f"{role} stack ownership")

    def sql(self, statement: str) -> str:
        return subprocess.check_output(["docker", "exec", "-i", self.container,
            "psql", "-U", "postgres", "-d", self.database, "-X", "-v", "ON_ERROR_STOP=1", "-At"],
            input=statement, text=True, timeout=20, stderr=subprocess.PIPE).strip()

    def wire(self, method: str, path: str, body: bytes | None, headers: dict[str, str]) -> Response:
        context = ssl.create_default_context()
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE  # Fixture Caddy internal CA, loopback only.
        connection = LIVE["LoopbackTLS"](self.base.hostname, self.base.port, timeout=35, context=context)
        try:
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            raw = response.read()
            full_headers = tuple((key.lower(), value) for key, value in response.getheaders())
            keys = dict.fromkeys(key for key, _ in full_headers)
            # Set-Cookie cannot be comma-folded. Keep the full collection and
            # expose its first field only in the legacy convenience dictionary.
            received = {key: next(value for header, value in full_headers if header == key)
                        if key == "set-cookie" else ", ".join(value for header, value in full_headers if header == key)
                        for key in keys}
            try:
                payload = json.loads(raw) if raw else None
            except (ValueError, UnicodeError):
                payload = None
            return Response(response.status, received, payload, raw, full_headers)
        finally:
            connection.close()

    def snapshot(self) -> str:
        tables = ("organization", "membership", "invitation", "project", "environment", "backend_key",
                  "public_identifier", "project_settings", "project_domain", "audit_event", "user",
                  "one_time_token", "registration_request", "property_key_registry", "deletion_job",
                  "deletion_registry", "lifecycle_event", "auth_session", "authenticator", "account_event",
                  "notification_outbox", "user_identity")
        parts = [f"SELECT '{table}' AS kind,to_jsonb(t) AS row FROM public.\"{table}\" t" for table in tables]
        raw = self.sql("SELECT coalesce(json_agg(snapshot_rows),'[]'::json) FROM (" + " UNION ALL ".join(parts) + ") snapshot_rows;")
        return snapshot_digest(json.loads(raw))

    def pause_billing_timers(self) -> None:
        """Holds the API's in-process billing jobs (timer, provider outbox, reconcile).

        They write `organization.unpaid_since` and letters for any active
        organization without a subscription or trial (a second owned org such
        as the one of invitation.token-supersession), at the first tick after
        five minutes: a write the snapshot oracle cannot tell from a denied
        request's. The row is the one restore step 1 writes (ADR-0008 п. 14;
        the operator CLI offers only `all` and `deletion_runner`, and `all`
        would also pause the report reads this gate exercises). The jobs check
        it on every pass. Taking the timer's advisory lock (`TASK_LOCK`) once
        proves no billing-timer pass is mid-write; the provider outbox and
        reconcile passes hold their own locks, which this does not take, but
        they write only `provider_outbox`, which is not a snapshotted table.
        Not silenced, and without a lever: the quota letters (every 5 min) and
        the SDK-deprecation letters (hourly). They need usage or SDK traffic
        the gate never sends, so they have nothing to write in a gate run.
        """
        self.sql(f"INSERT INTO public.maintenance_pause (job,reason) VALUES ('{BILLING_TIMERS_JOB}','stage-1 gate: no background writer inside the state oracle') ON CONFLICT DO NOTHING;")
        self.sql(f"""SET lock_timeout='60s'; DO $$ BEGIN PERFORM pg_advisory_lock({BILLING_TIMER_TASK_LOCK}); PERFORM pg_advisory_unlock({BILLING_TIMER_TASK_LOCK}); END $$;""")
        held = self.sql(f"SELECT count(*) FROM public.maintenance_pause WHERE job='{BILLING_TIMERS_JOB}';")
        if held != "1":
            raise RuntimeError("billing timers pause is not in place; the state oracle would race a background writer")

    def wait_outbox_quiet(self) -> None:
        # No worker fields are excluded from the GET oracle. Wait for real
        # delivery before each baseline; a GET-created/changed row remains visible.
        deadline = time.monotonic() + 35
        while self.sql("SELECT count(*) FROM public.notification_outbox WHERE state IN ('pending','deferred','sending');") != "0":
            if time.monotonic() >= deadline:
                raise RuntimeError("outbox did not quiesce before safe-read snapshot")
            time.sleep(0.15)


class SnapshotDigest(str):
    """The digest the oracle compares, with the normalized rows it came from.

    Equality is the digest's alone; the rows only serve `snapshot_difference`,
    which names where two snapshots differ without printing any value.
    """
    tables: dict[str, list[dict[str, Any]]]

    def __new__(cls, digest: str, tables: dict[str, list[dict[str, Any]]]) -> "SnapshotDigest":
        value = super().__new__(cls, digest)
        value.tables = tables
        return value


ROW_KEYS = ("id", "organization_id", "user_id", "project_id")


def _row_key(row: dict[str, Any]) -> str | None:
    """The row's own id, else the ids that together name it (a membership)."""
    if "id" in row:
        return f"id={row['id']}"
    parts = [f"{key}={row[key]}" for key in ROW_KEYS[1:] if key in row]
    return "|".join(parts) if parts else None


def _unmatched(old: list[dict[str, Any]], new: list[dict[str, Any]]) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Rows only in `old` and only in `new`, equal rows cancelling one for one."""
    rest = list(new)
    only_old = []
    for row in old:
        if row in rest:
            rest.remove(row)
        else:
            only_old.append(row)
    return only_old, rest


def snapshot_difference(before: SnapshotDigest, after: SnapshotDigest) -> str:
    """Per table: rows changed (with the changed column names), added, removed.

    Rows are paired by their own key only to find the columns that moved; the
    output carries table names, column names and counts, never a value or a key.
    """
    lines = []
    for table in sorted({*before.tables, *after.tables}):
        gone, new = _unmatched(before.tables.get(table, []), after.tables.get(table, []))
        changed, columns = 0, set()
        for row in list(gone):
            key = _row_key(row)
            twin = next((other for other in new if key is not None and _row_key(other) == key), None)
            if twin is None:
                continue
            gone.remove(row)
            new.remove(twin)
            changed += 1
            columns |= {name for name in {*row, *twin} if row.get(name) != twin.get(name)}
        if changed or gone or new:
            lines.append(f"{table}: {changed} changed (columns: {', '.join(sorted(columns)) or 'none'}), {len(new)} added, {len(gone)} removed")
    return " [differs in " + "; ".join(lines) + "]" if lines else " [rows equal after normalization; only the digest differs]"


def snapshot_digest(records: list[dict[str, Any]]) -> SnapshotDigest:
    normalized = []
    tables: dict[str, list[dict[str, Any]]] = {}
    for record in records:
        row = record["row"]
        if record["kind"] == "audit_event" and row.get("action") == DOWNLOAD_AUDIT_ACTION:
            # ADR-0003 п. 1: the other GET write allowed, one entry per file sent.
            continue
        if record["kind"] == "auth_session":
            # Only hourly activity touch is permitted. Preserve the expiry
            # offset from its exact touch formula, so arbitrary expiry edits fail.
            seen = datetime.fromisoformat(row["last_seen_at"])
            idle = datetime.fromisoformat(row["idle_expires_at"])
            absolute = datetime.fromisoformat(row["absolute_expires_at"])
            row = {**{key: value for key, value in row.items() if key not in ("last_seen_at", "idle_expires_at")},
                   "activity_expiry_offset": str(idle - min(seen + timedelta(days=7), absolute))}
        normalized.append(json.dumps({"kind": record["kind"], "row": row}, sort_keys=True))
        tables.setdefault(record["kind"], []).append(row)
    return SnapshotDigest(hashlib.sha256(json.dumps(sorted(normalized)).encode()).hexdigest(), tables)


class Client(AUTH["Harness"]):
    def __init__(self, stack: Stack) -> None:
        super().__init__(stack.origin, stack.mailpit, False)
        self.stack = stack
        self.user_id = ""
        self.email = ""
        self.last_response: Response | None = None

    def mail_checkpoint(self) -> frozenset[str]:
        return INVITATION_MAIL["checkpoint"](self.mailpit)

    def token(self, recipient: str, path: str = "/confirm-email", *, after: frozenset[str] | None = None) -> str:
        if after is None:
            return super().token(recipient, path)
        value = INVITATION_MAIL["token"](self.mailpit, recipient, path, after)
        self.tokens.add(value)
        REDACTOR.remember({"token": value})
        return value

    def send(self, method: str, path: str, body: Any = None,
             headers: dict[str, str] | None = None, authenticated: bool = True,
             raw: bytes | None = None) -> Response:
        sent = {"Origin": self.origin, "User-Agent": self.ua}
        if authenticated and self.cookie:
            sent.update({"Cookie": self.cookie, "X-CSRF-Token": self.csrf})
        if body is not None:
            sent["Content-Type"] = "application/json"
            raw = json.dumps(body).encode()
        for key, value in (headers or {}).items():
            if value == "__absent__":
                sent.pop(key, None)
            else:
                sent[key] = value
        REDACTOR.remember(body)
        REDACTOR.remember(sent)
        trace = OBSERVATIONS.get()
        try:
            result = self.stack.wire(method, path, raw, sent)
        except Exception as error:
            if trace is not None:
                trace.append(REDACTOR.http(method, path, error=error))
            snapshot_failure(error)
            raise
        REDACTOR.remember(result.payload)
        if trace is not None:
            trace.append(REDACTOR.http(method, path, result))
        self.last_headers = result.headers
        self.last_response = result
        for cookie in headers_all(result, "set-cookie"):
            if cookie.startswith("__Host-mlk_session="):
                self.cookie = cookie.split(";", 1)[0]
        if isinstance(result.payload, dict) and "csrf_token" in result.payload:
            self.csrf = result.payload["csrf_token"]
        return result

    def request(self, method: str, path: str, expected: int | tuple[int, ...], operation: str,
                body: Any = None, headers: dict[str, str] | None = None, **kwargs: Any) -> Any:
        try:
            if operation in {"login", "reauthenticate"}:
                attempts = getattr(self.stack, "password_attempts", 0) + 1
                self.stack.password_attempts = attempts
                if attempts > 10:
                    raise RuntimeError("fixture would exceed the real single-IP login budget; stop setup")
            result = self.send(method, path, body, headers, **kwargs)
            allowed = expected if isinstance(expected, tuple) else (expected,)
            assert result.status in allowed, f"{operation}: expected {expected}, actual HTTP {result.status} code={code(result)}"
            validate_api_cache(result)
            if result.status >= 400:
                assert isinstance(result.payload, dict) and set(("code", "request_id")) <= set(result.payload), operation
                assert result.payload["request_id"] == result.headers.get("x-request-id"), operation
            self.seen.add(operation)
            return result.payload
        except Exception as error:
            snapshot_failure(error)
            raise

    def seed_stepup(self) -> None:
        """SEEDED freshness for fixture setup; never evidence of a real challenge.

        Caddy preserves one client IP, so repeated setup reauths would consume
        the real shared login budget. d performs the actual post-expiry reauth.
        """
        user = fixture_uuid(self.user_id)
        self.stack.sql(f"UPDATE public.auth_session SET reauth_at=now() WHERE user_id='{user}' AND revoked_at IS NULL;")

    def reauth(self) -> None:
        self.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": PASSWORD})


def code(response: Response) -> str:
    return str(response.payload.get("code")) if isinstance(response.payload, dict) else "no-json-code"


def fixture_uuid(typeid: str) -> str:
    value = TENANCY["uuid_of"](typeid)
    return str(uuid.UUID(value))


def person(stack: Stack, label: str, suffix: str | None = None) -> Client:
    client = Client(stack)
    client.email = f"stage1-{label}-{suffix or time.time_ns()}@example.test"
    client.user_id = client.register(client.email, PASSWORD)["user"]["id"]
    return client


def clone_client(client: Any) -> Any:
    """Cookie/CSRF responses from deliberate stale probes stay on the probe."""
    return copy.copy(client)


def refresh_sessions(fixture: dict[str, Any]) -> None:
    for client in {id(value): value for value in fixture["users"].values()}.values():
        client.request("GET", "/api/session", 200, "getSession")


def next_response(client: Any, path: str, headers: dict[str, str]) -> Response:
    """Follow at most three same-origin Next service redirects, retaining trace."""
    def origin(url: str) -> tuple[str, str | None, int | None]:
        parsed = urllib.parse.urlsplit(url)
        assert parsed.scheme in {"http", "https"} and not parsed.username and not parsed.password, "invalid redirect origin"
        return parsed.scheme.lower(), parsed.hostname, parsed.port if parsed.port is not None else (443 if parsed.scheme == "https" else 80)
    client = clone_client(client)
    current = urllib.parse.urljoin(client.origin, path)
    for step in range(4):
        assert origin(current) == origin(client.origin), "external redirect rejected before network"
        parsed = urllib.parse.urlsplit(current)
        actual_path = urllib.parse.urlunsplit(("", "", parsed.path or "/", parsed.query, ""))
        result = client.send("GET", actual_path, headers=headers)
        if result.status not in {301, 302, 303, 307, 308}:
            return replace(result, request_path=actual_path)
        assert not any(re.search(r"(?:^|[\n,])\s*__Host-mlk_session\s*=", value, re.IGNORECASE)
                       for value in headers_all(result, "set-cookie")), "Next redirect forwarded session Set-Cookie"
        assert not result.raw, "Next service redirect has a nonempty body"
        locations = headers_all(result, "location")
        assert len(locations) == 1 and locations[0], "Next redirect needs one Location"
        target = urllib.parse.urljoin(current, locations[0])
        assert origin(target) == origin(client.origin), "external redirect rejected before network"
        destination = urllib.parse.urlsplit(target)
        # Next's custom setter preserves the raw ordinary query, including
        # ordering, duplicate values, blanks and percent encoding.
        def query_pairs(query: str, rsc: bool) -> list[str]:
            return [pair for pair in query.split("&") if pair and (pair.partition("=")[0] == "_rsc") == rsc]
        original_rsc = query_pairs(parsed.query, True)
        target_rsc = query_pairs(destination.query, True)
        rsc_headers = [value for key, value in headers.items() if key.lower() == "rsc"]
        normalization = (result.status == 307 and rsc_headers == ["1"]
                         and destination.path == parsed.path and not destination.fragment
                         and len(target_rsc) == 1 and target_rsc != original_rsc
                         and query_pairs(parsed.query, False) == query_pairs(destination.query, False))
        directives = cache_directives(result)
        assert not {"public", "s-maxage"} & directives, "Next redirect has contradictory shared cache directives"
        if not normalization or headers_all(result, "cache-control"):
            assert {"private", "no-store"} <= directives, "Next redirect requires private and no-store directives"
        assert step < 3, "Next redirect limit exceeded (maximum 3 redirects)"
        current = target
    raise AssertionError("unreachable redirect state")
