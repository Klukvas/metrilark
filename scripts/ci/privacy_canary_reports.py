"""Canary «Данные» for report requests through the real `api` process (gate 5-fix-08).

privacy.md, «Проверка — canary «Данные»»: a report with unique filter and search
values must leave them in no log, error body or ClickHouse query text. The step
runs the real `api` binary on the ingest fixture's control plane and the compose
ClickHouse (role query_ro), signs in with a seeded dashboard session that is a
member of the canary organization, and calls the report routes exactly as the
cabinet does (GET, session cookie).

* The canary events carry an allowed marker in `utm_campaign` (the one place
  the contract stores a caller-supplied string); their forbidden fields carry
  the markers of privacy_canary.canary_values, which must never come back.
* Every route that takes a filter, a search or a path/query value gets a plain
  marker that is stored nowhere, and a hostile variant (quote, backslash,
  comment openers). Filter and search values are matched in Rust over day rows
  and never sent to ClickHouse (only dimension and dates are query parameters),
  so the hostile call must simply answer like the plain one. Calls with the
  stored allowed value must find its rows through the filter and search code
  paths, and every filtered 200 must echo the value under `filters`: that echo
  is stripped before the leak scan, so it is also the scan's positive control.
* Refused requests (a bad date, environment, goal, dimension, filter) carry the
  marker too: their error bodies must not echo it.
* Afterwards, with the api stopped and its output drained: no marker in its
  stdout/stderr, none in any system.*_log table, text_log or ClickHouse stdout.
  The `query` text of the report role's system.query_log rows is checked too;
  that check cannot fail today (the values never reach ClickHouse and
  query_masking_rules mask quoted literals), it guards a future splice. The
  role's row count must grow during the calls, or the check proves nothing.

Searches pass needles reversed, as in privacy_canary.py. The functions here
take the canary's own helpers as `Probes`, so this module never imports it.
"""
from __future__ import annotations

import importlib.util
import sys

import base64
import hashlib
import json
import os
import secrets
import urllib.error
import urllib.parse
import urllib.request
import uuid
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Any, Callable, Iterator
from zoneinfo import ZoneInfo

# Control plane, ClickHouse and the day builder need time right after the worker's first cycle.
CONTROL_SECONDS = 90
STREAM_PREFIX = "privacy-canary-"
# Placeholders for settings the report path never reaches; no real secrets.
FIXTURE_KEY = "fake-test-{}-key-32-characters-minimum"


def _sibling(name: str) -> Any:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


_calls = _sibling("privacy_canary_report_calls")
CallerValues, ReportCall = _calls.CallerValues, _calls.ReportCall
allowed_marker, typeid, filter_expression = _calls.allowed_marker, _calls.typeid, _calls.filter_expression
period_query, value_calls, data_calls, refusal_calls = (
    _calls.period_query, _calls.value_calls, _calls.data_calls, _calls.refusal_calls)
TYPEID_ALPHABET = _calls.TYPEID_ALPHABET


@dataclass(frozen=True)
class Probes:
    """The canary's own search helpers, handed over so there is no import cycle."""

    check_source: Callable[..., None]
    clickhouse: Callable[..., str]
    clickhouse_hits: Callable[[str], list[str]]


@dataclass(frozen=True)
class Reply:
    status: int
    headers: dict[str, str]
    body: bytes


def project_today(timezone: str, now: datetime | None = None) -> date:
    return (now or datetime.now(ZoneInfo("UTC"))).astimezone(ZoneInfo(timezone)).date()


def without_applied_filters(document: Any) -> Any:
    """A copy without `filters`: the one place a 200 report echoes the caller's values."""
    if isinstance(document, dict):
        return {key: without_applied_filters(item) for key, item in document.items() if key != "filters"}
    if isinstance(document, list):
        return [without_applied_filters(item) for item in document]
    return document


def scannable_body(reply: Reply) -> str:
    """The text searched for leaks: error bodies whole, 2xx bodies without the filter echo."""
    text = reply.body.decode(errors="replace")
    if not 200 <= reply.status < 300:
        return text
    try:
        return json.dumps(without_applied_filters(json.loads(text)))
    except ValueError:
        return text


def status_problem(call: ReportCall, status: int) -> str | None:
    if status >= 500:
        return f"{call.name}: server error HTTP {status}"
    if status not in call.expect:
        return f"{call.name}: HTTP {status}, expected {sorted(call.expect)}"
    return None


def log_scan_text(lines: list[str]) -> str:
    return "".join(lines)


def reply_is_json_object(reply: Reply) -> bool:
    try:
        return isinstance(json.loads(reply.body), dict)
    except ValueError:
        return False


def session_sql(user: str, email: str, digest_hex: str, organization: str) -> str:
    """A dashboard session of a viewer in the canary organization (cp_compat.seed_session shape)."""
    return f"""
INSERT INTO public."user" (id, email, email_canonical, name) VALUES ('{user}', '{email}', '{email}', 'Privacy canary reader');
INSERT INTO public.auth_session (id_hash, user_id, idle_expires_at, absolute_expires_at, reauth_at, amr, device_label)
VALUES (decode('{digest_hex}', 'hex'), '{user}', now() + interval '2 hours', now() + interval '3 hours',
        to_timestamp(0), ARRAY['password'], 'Privacy canary');
INSERT INTO public.membership (organization_id, user_id, role) VALUES ('{organization}', '{user}', 'viewer');
"""


def seed_session(fixture: Any, organization: str) -> str:
    """Seeds the session and returns the cookie header value the browser would send."""
    entropy = secrets.token_bytes(32)
    user = str(uuid.uuid4())
    fixture.control_sql(session_sql(user, f"report-reader-{uuid.uuid4().hex}@example.test",
                                    hashlib.sha256(entropy).hexdigest(), organization))
    return "__Host-mlk_session=" + base64.urlsafe_b64encode(entropy).decode().rstrip("=")


def project_row(fixture: Any) -> tuple[str, str, str]:
    """(project id, organization id, project timezone) of the normal canary tenant."""
    organization = fixture.organization_id()
    row = fixture.control_sql(
        "SELECT p.id::text, p.timezone FROM public.public_identifier k "
        "JOIN public.environment e ON e.id=k.environment_id JOIN public.project p ON p.id=e.project_id "
        f"WHERE k.value='{fixture.public_id.replace(chr(39), chr(39) * 2)}'").split("\t")
    if len(row) != 2:
        raise RuntimeError("privacy-canary: the canary project must resolve once")
    return row[0], organization, row[1] or "UTC"


def api_settings(fixture: Any, database: str, stream: str) -> dict[str, str]:
    """The `api` process on the fixture's control plane and the compose ClickHouse (query_ro)."""
    origin = f"http://127.0.0.1:{fixture.ports.api}"
    bind = os.environ.get("CI_BIND", "127.0.0.1")
    settings = {
        "ENV": "test",
        "API__LISTEN_ADDR": f"{bind}:{fixture.ports.api}",
        "API__OPS_LISTEN_ADDR": f"{bind}:{fixture.ports.api_ops}",
        "CONTROL_DB__HOST": "127.0.0.1", "CONTROL_DB__PORT": str(fixture.cluster.port),
        "CONTROL_DB__DATABASE": database, "CONTROL_DB__USER": "cp_api",
        "CONTROL_DB__PASSWORD": "unused-trust", "CONTROL_DB__MAX_CONNECTIONS": "4",
        "PROCESSING__STREAM": stream,
        "AUTH__ORIGIN": origin, "AUTH__TRUSTED_PROXIES": '["127.0.0.1"]',
        "AUTH__MASTER_KID": "1", "AUTH__MASTER__VALUE": FIXTURE_KEY.format("master"),
        "AUTH__PEPPER_KID": "1", "AUTH__PEPPER__VALUE": FIXTURE_KEY.format("pepper"),
        "AUTH__SUPPRESSION_KEY__VALUE": FIXTURE_KEY.format("suppression"),
        "AUTH__SMTP__HOST": "127.0.0.1", "AUTH__SMTP__PORT": os.environ.get("METRILARK_DEV_SMTP_PORT", "1"),
        "AUTH__SMTP__FROM": "robot@example.test", "AUTH__SMTP__STARTTLS": "false",
        # No letter, copy or export is produced by report GETs; these endpoints are never reached.
        "LIFECYCLE_COPY__ENDPOINT": "http://127.0.0.1:1", "LIFECYCLE_COPY__BUCKET": "lifecycle",
        "LIFECYCLE_COPY__REGION": "garage", "LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": "GKfakefakefakefakefakefake",
        "LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": "fake-test-lifecycle-secret",
        "EXPORTS__ENDPOINT": "http://127.0.0.1:1", "EXPORTS__BUCKET": "exports", "EXPORTS__REGION": "garage",
        "EXPORTS__ACCESS_KEY_ID__VALUE": "GKfakefakefakefakefakefake",
        "EXPORTS__SECRET_ACCESS_KEY__VALUE": "fake-test-exports-secret",
    }
    return {f"METRILARK__{key}": value for key, value in settings.items()}


def fetch(port: int, path: str, cookie: str, *, timeout: float = 60) -> Reply:
    """One GET like the cabinet's: the session cookie, no body."""
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}", headers={"Cookie": cookie})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return Reply(response.status, {k.lower(): v for k, v in response.getheaders()}, response.read())
    except urllib.error.HTTPError as error:
        with error:
            return Reply(error.code, {k.lower(): v for k, v in error.headers.items()}, error.read())


def worker_stream(query: Callable[..., str], support: Any) -> str:
    """The stream the canary's real worker writes its checkpoints under."""
    found: list[str] = []

    def written() -> bool:
        found[:] = [line for line in query(
            f"SELECT stream FROM ingest_checkpoint WHERE startsWith(stream, '{STREAM_PREFIX}') "
            "ORDER BY written_at DESC LIMIT 1").split("\n") if line]
        return bool(found)

    if not support.wait_for(written, 60):
        raise RuntimeError("privacy-canary: the worker wrote no checkpoint for the report API to read")
    return found[0]


def report_api_output(results: Any, probes: Probes, support: Any, process: Any, searched: dict[str, str],
                      returncode: int | None) -> None:
    """Leak-scan the api's drained output; its exit code (and tail, if clean) when it stopped on its own.

    Call it after the process is stopped: stop() joins the reader thread, so the
    last request's log lines are in `process.lines`. `returncode` is taken
    before stop(), as only an exit of the api's own counts.
    """
    is_clean = probes.check_source(results, "API stdout+stderr", log_scan_text(process.lines), None, searched)
    for line in support.sibling("privacy_canary_raw").early_exit_report(
            returncode, process.lines, output_is_clean=is_clean):
        print(line.replace("worker", "api"))


@contextmanager
def api_process(fixture: Any, support: Any, stream: str,
                on_start_failure: Callable[[Any, int | None], None]) -> Iterator[Any]:
    process = support.RealProcess("api", api_settings(fixture, support.sibling("ingest_real_path").DATABASE, stream))
    failed = False
    try:
        def healthy() -> bool:
            if process.child.poll() is not None:
                return False
            try:
                return support.request(fixture.ports.api_ops, "localhost", "GET", "/healthz", tls=False, timeout=2).status == 200
            except OSError:
                return False

        if not support.wait_for(lambda: healthy() or process.child.poll() is not None, 60) or not healthy():
            failed = True
            returncode = process.child.poll()
            process.stop()
            on_start_failure(process, returncode)
            raise RuntimeError("privacy-canary: the api process did not become healthy")
        yield process
    finally:
        if not failed:
            process.stop()


def applied_filters_text(document: Any) -> str:
    """Every `filters` value of a report, as text: where a 200 echoes the caller's values."""
    if isinstance(document, dict):
        return "".join((json.dumps(item) if key == "filters" else "") + applied_filters_text(item)
                       for key, item in document.items())
    if isinstance(document, list):
        return "".join(applied_filters_text(item) for item in document)
    return ""


def echo_found(reply: Reply, value: str) -> bool:
    try:
        return reply.status == 200 and value in applied_filters_text(json.loads(reply.body))
    except ValueError:
        return False


def check_call_controls(results: Any, call: ReportCall, reply: Reply) -> None:
    if call.echo:
        results.check(echo_found(reply, call.echo),
                      f"report {call.name}: the stripped filter echo carried the value (scan control)")
    if call.serves:
        results.check(reply.status == 200 and call.serves in scannable_body(reply),
                      f"report {call.name}: rows carry the stored value (not an empty match)")


def check_replies(results: Any, probes: Probes, calls: list[ReportCall], replies: list[Reply],
                  reversed_needles: dict[str, str]) -> None:
    for call, reply in zip(calls, replies):
        problem = status_problem(call, reply.status)
        results.check(problem is None, problem or f"report {call.name}: HTTP {reply.status} as the contract says")
        results.check(reply_is_json_object(reply), f"report {call.name}: JSON object body")
        check_call_controls(results, call, reply)
        probes.check_source(results, f"report {call.name} body", scannable_body(reply), None, reversed_needles)
        probes.check_source(results, f"report {call.name} headers", json.dumps(reply.headers), None, reversed_needles)


def print_data_diagnostics(probes: Probes, project: str, path: str, reply: Reply, allowed: str) -> None:
    """Why the stored value was not served: the report's body and what ClickHouse holds for the project.

    Only printed after the leak scan of this body is clean, so no forbidden marker is shown.
    """
    print(f"  diag| GET {path.split('?')[0].rsplit('/', 3)[-3:]} -> HTTP {reply.status}: {reply.body.decode(errors='replace')[:1500]}")
    try:
        held = probes.clickhouse(
            "SELECT source_class, analytic_date, utm_campaign, visitor_id IS NULL, bill_class, count() FROM events_raw "
            "WHERE project_id = {p:UUID} GROUP BY ALL ORDER BY analytic_date, source_class FORMAT TSV", {"p": project})
    except RuntimeError as error:
        held = f"unreadable: {error}"
    print("  diag| events_raw (source, date, utm_campaign, visitor is NULL, bill, n):")
    print("\n".join("  diag|   " + line.replace(allowed, "<allowed>") for line in held.split("\n")))


def check_allowed_value_is_served(results: Any, probes: Probes, project: str, fixture: Any, support: Any, cookie: str,
                                  base: str, query: tuple[tuple[str, str], ...], allowed: str) -> None:
    """Positive control: the stored allowed marker comes back through the real API."""
    path = ReportCall("control", f"{base}/reports/breakdown/utm_campaign", query, frozenset({200})).url_path()
    last: list[Reply] = []

    def served() -> bool:
        last[:] = [fetch(fixture.ports.api, path, cookie)]
        return allowed in last[0].body.decode(errors="replace")

    ok = support.wait_for(served, CONTROL_SECONDS)
    results.check(ok, "report control: the stored utm_campaign marker is served by breakdown/utm_campaign")
    if not ok and last:
        print_data_diagnostics(probes, project, path, last[0], allowed)


def report_role() -> str:
    return os.environ.get("METRILARK__CLICKHOUSE_QUERY__USER", "query_ro")


def query_log_rows(probes: Probes) -> int:
    """Rows of the report role in system.query_log (flushed first)."""
    probes.clickhouse("SYSTEM FLUSH LOGS")
    return int(probes.clickhouse("SELECT count() FROM system.query_log WHERE user = {u:String}",
                                 {"u": report_role()}) or "0")


def check_query_log(results: Any, probes: Probes, rows_before: int, markers: dict[str, str]) -> None:
    """The report role's queries grew during the calls (control); no marker in their `query` text."""
    rows_after = query_log_rows(probes)
    results.check(rows_after > rows_before,
                  f"report control: system.query_log gained report-role rows during the calls ({rows_before} -> {rows_after})")
    for label, reverse in markers.items():
        spliced = probes.clickhouse("SELECT count() FROM system.query_log WHERE user = {u:String} "
                                    "AND position(query, reverse({r:String})) > 0", {"u": report_role(), "r": reverse})
        results.check(spliced == "0", f"report {label}: absent from the query text of the report role's queries")


def check_clickhouse_logs(results: Any, probes: Probes, markers: dict[str, str]) -> None:
    for label, reverse in markers.items():
        hits = probes.clickhouse_hits(reverse[::-1])
        results.check(not hits, f"report {label}: absent from system.*_log and ClickHouse output"
                                f"{': found in ' + ', '.join(hits) if hits else ''}")


def run(results: Any, fixture: Any, probes: Probes, values: Any, needles: dict[str, str],
        support: Any) -> None:
    """Call every report route with the canary values and search every place they could land."""
    print("Report API (real api process, seeded dashboard session)")
    project, organization, timezone = project_row(fixture)
    cookie = seed_session(fixture, organization)
    base = f"/api/v1/orgs/{typeid('org', organization)}/projects/{typeid('prj', project)}"
    today = project_today(timezone)
    query = period_query(today - timedelta(days=1), today)
    funnel = typeid("fnl", str(uuid.uuid4()))
    calls = (data_calls(base, query, values.allowed) + value_calls(base, query, values, funnel)
             + refusal_calls(base, query, values.plain))
    searched = {**needles, **values.never_stored()}

    def start_failed(process: Any, returncode: int | None) -> None:
        report_api_output(results, probes, support, process, searched, returncode)

    with api_process(fixture, support, worker_stream(probes.clickhouse, support), start_failed) as api:
        check_allowed_value_is_served(results, probes, project, fixture, support, cookie, base, query, values.allowed)
        rows_before = query_log_rows(probes)
        replies = [fetch(fixture.ports.api, call.url_path(), cookie) for call in calls]
        check_replies(results, probes, calls, replies, searched)
        returncode = api.child.poll()
    report_api_output(results, probes, support, api, searched, returncode)
    check_query_log(results, probes, rows_before, values.never_stored())
    check_clickhouse_logs(results, probes, values.never_stored())
