"""Real Rust upstream checks for the Caddy contract; workloads moved unchanged."""
from __future__ import annotations

import http.client
import json
import re
import socket
import ssl
import threading
import time
import uuid
from contextlib import ExitStack
from datetime import datetime, timezone
from typing import Any

# The entrypoint registers this sibling before importing the Rust checks.
from caddy_support import (
    APP, INGEST, INGEST_HEADERS, LOCAL_HSTS, NEVER,
    Ports, RealProcess, Response, Results, _is_uuid,
    caddy_logs, caddy_status_counts, check_error_log_addresses, error_shape_ok,
    is_json_media, request, sibling, wait_for,
)


ingest_environment = sibling("ingest_fixture").ingest_environment
event_body = sibling("ingest_fixture").event_body


def rust_response(results: Results, processes: list[RealProcess], name: str, response: Response,
                  status: int, code: str | None = None, outcome: str | None = None) -> None:
    results.ingest_response(name, response, status, code=code)
    request_id = response.headers.get("x-request-id", "")
    results.check(bool(request_id) and wait_for(lambda: any(process.logged(request_id) for process in processes), 5),
                  f"{name}: response request_id is in a real Rust log")
    if outcome is not None:
        try:
            document = response.json()
        except (ValueError, UnicodeError):
            results.check(False, f"{name}: invalid JSON success object")
            return
        rows = document.get("results", [])
        valid = (set(document) == {"results"} and isinstance(rows, list) and len(rows) == 1
                 and isinstance(rows[0], dict) and set(rows[0]) == {"index", "event_id", "status", "accepted_at"}
                 and type(rows[0]["index"]) is int and rows[0]["index"] == 0
                 and isinstance(rows[0]["event_id"], str) and bool(rows[0]["event_id"])
                 and rows[0]["status"] == outcome and isinstance(rows[0]["accepted_at"], str))
        if valid:
            try:
                valid = datetime.fromisoformat(rows[0]["accepted_at"].replace("Z", "+00:00")).utcoffset() is not None
            except ValueError:
                valid = False
        results.check(valid, f"{name}: one {outcome} result in 202 schema, without error fields or request_id")


def check_rust(ports: Ports, results: Results, bind: str) -> None:
    print("Through Caddy to two real ingest binaries, isolated control-pg and synchronous journal")
    e3 = sibling("journal_e3")
    with ExitStack() as stack:
        fixture = stack.enter_context(sibling("ingest_fixture").stack(ports, bind, ready=False, body_budget=True))
        nodes, cluster = fixture.nodes, fixture.cluster
        env, tenants, processes = fixture.environment, fixture.tenants, list(fixture.processes)
        api = RealProcess("api", {**env,
            "METRILARK__API__LISTEN_ADDR": f"{bind}:{ports.api}",
            "METRILARK__API__OPS_LISTEN_ADDR": f"{bind}:{ports.api_ops}",
            # Auth (1-04) refuses to start without its settings; fake test values only.
            # Inherit the migrated disposable control-plane endpoint from env;
            # API readiness connects to that fixture as cp_api.
            "METRILARK__ENV": "test",
            "METRILARK__CONTROL_DB__USER": "cp_api",
            "METRILARK__AUTH__ORIGIN": f"https://{APP}",
            "METRILARK__AUTH__MASTER_KID": "1",
            "METRILARK__AUTH__MASTER__VALUE": "fake-caddy-master-key-32-characters-min",
            "METRILARK__AUTH__PEPPER_KID": "1",
            "METRILARK__AUTH__PEPPER__VALUE": "fake-caddy-pepper-key-32-characters-min",
            "METRILARK__AUTH__SUPPRESSION_KEY__VALUE": "fake-caddy-suppression-key-32-chars",
            "METRILARK__AUTH__SMTP__HOST": "127.0.0.1",
            "METRILARK__AUTH__SMTP__PORT": "1",
            "METRILARK__AUTH__SMTP__FROM": "robot@example.test",
            "METRILARK__AUTH__SMTP__STARTTLS": "false",
            # Built at start, never reached by these routing checks.
            "METRILARK__LIFECYCLE_COPY__ENDPOINT": "http://127.0.0.1:1",
            "METRILARK__LIFECYCLE_COPY__BUCKET": "evidence",
            "METRILARK__LIFECYCLE_COPY__REGION": "garage",
            "METRILARK__LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": "GKfakefakefakefakefakefake",
            "METRILARK__LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": "fake-caddy-copy-secret",
            # Unreachable: the export jobs wait for a bucket check that never passes.
            "METRILARK__EXPORTS__ENDPOINT": "http://127.0.0.1:1",
            "METRILARK__EXPORTS__BUCKET": "exports",
            "METRILARK__EXPORTS__REGION": "garage",
            "METRILARK__EXPORTS__ACCESS_KEY_ID__VALUE": "GKfakefakefakefakefakefake",
            "METRILARK__EXPORTS__SECRET_ACCESS_KEY__VALUE": "fake-caddy-exports-secret",
        })
        stack.callback(api.stop)
        normal = {"Content-Type": "application/json", "Authorization": f"Bearer {tenants['normal']['backend_secret']}"}
        ready_instances: set[int] = set()

        def ready() -> bool:
            if any(process.child.poll() is not None for process in processes):
                raise RuntimeError("caddy-contract: an ingest process exited before authenticated readiness")
            answer = request(ports.https, INGEST, "POST", "/v1/events", body=event_body(), headers=normal)
            if answer.status == 202:
                rust_response(results, processes, "authenticated readiness", answer, 202, outcome="accepted")
                ready_instances.update(index for index, process in enumerate(processes)
                                       if process.logged(answer.headers.get("x-request-id", "")))
            return len(ready_instances) == 2

        if not results.check(wait_for(ready, 90), "authenticated 202 through Caddy confirms both real instances"):
            return
        check_real_statuses(ports, results, processes, nodes, tenants, normal, fixture.body_tenants)
        api_healthy = wait_for(lambda: request(ports.https, APP, "GET", "/api/session").status == 401)
        results.check(api_healthy, "api ready through Caddy (anonymous getSession: 401)")
        api_response = request(ports.https, APP, "GET", "/api/session")
        for header, expected in (("content-security-policy", INGEST_HEADERS["content-security-policy"]),
                                 ("cache-control", "no-store"), ("strict-transport-security", LOCAL_HSTS)):
            results.check(api_response.headers.get(header) == expected, f"/api: {header}")
        api_id = api_response.headers.get("x-request-id", "")
        results.check(_is_uuid(api_id) and wait_for(lambda: api.logged(api_id), 5), "/api: logged response request_id")
        check_metrics(ports, results)
        fresh = wait_for(lambda: nodes.psql("SELECT EXISTS (SELECT FROM journal.budget_snapshot "
                         "WHERE scope='global' AND written_at > clock_timestamp() - interval '5 seconds')") == "t", 10)
        if not results.check(fresh, "fresh sampler snapshot before the ACK deadline fault"):
            return
        # Last Rust check: do not restart the standby or send further writes.
        e3.docker("stop", "-t", "1", nodes.standby)
        started = time.monotonic()
        unavailable = request(ports.https, INGEST, "POST", "/v1/events", body=event_body(), headers=normal)
        elapsed = time.monotonic() - started
        rust_response(results, processes, "Rust 503 at ACK deadline", unavailable, 503, "temporarily_unavailable")
        results.check(23 <= elapsed <= 30, f"Rust ACK deadline: {elapsed:.1f}s (want about 25s)")
        results.check(unavailable.headers.get("retry-after") in {"4", "5", "6"}, "Rust 503: transient Retry-After 4–6")


def check_real_statuses(ports: Ports, results: Results, processes: list[RealProcess], nodes: Any,
                        tenants: dict[str, dict[str, str]], normal: dict[str, str],
                        body_tenants: tuple[dict[str, str], ...]) -> None:
    def post(name: str, status: int, body: bytes = b"{}", headers: dict[str, str] | None = None,
             code: str | None = None, path: str = "/v1/events", outcome: str | None = None) -> Response:
        answer = request(ports.https, INGEST, "POST", path, body=body, headers=normal if headers is None else headers)
        rust_response(results, processes, name, answer, status, code, outcome)
        return answer

    event_id = f"edge-{uuid.uuid4().hex}"
    body = event_body(event_id)
    accepted = post("Rust accepted", 202, body, outcome="accepted")
    repeated = post("Rust repeat", 202, body, outcome="duplicate")
    original = accepted.json().get("results", [{}])[0]
    duplicate = repeated.json().get("results", [{}])[0]
    results.check(original.get("event_id") == duplicate.get("event_id") == event_id
                  and original.get("accepted_at") == duplicate.get("accepted_at"),
                  "byte-identical repeat preserves event_id and accepted_at")
    post("Rust conflict", 409, body.replace(b'"purchase"', b'"refund"'), code="event_conflict")
    results.check(nodes.psql(f"SELECT count(*) FROM journal.event WHERE event_id='{event_id}'") == "1",
                  "accepted, repeat and conflict leave exactly one journal event")
    post("Rust invalid payload", 400, b"{", code="invalid_payload")
    spoofed = str(uuid.uuid4())
    missing = post("Rust missing credential", 401, headers={"Content-Type": "application/json", "X-Request-Id": spoofed},
                   code="unauthorized")
    results.check(missing.headers.get("x-request-id") != spoofed and not any(p.logged(spoofed) for p in processes),
                  "client X-Request-Id is replaced and never logged by Rust")
    # request() sends the entire HTTP/1.1 body before reading: no reset is accepted.
    post("Rust invalid credential with fully sent 500 KiB", 401, b"x" * (500 * 1024),
         {"Content-Type": "application/json", "Authorization": "Bearer invalid"}, "unauthorized")
    post("Rust wrong key channel", 403, headers={"Content-Type": "application/json",
         "X-Metrilark-Project": tenants["normal"]["backend_secret"]}, code="wrong_key_type")
    for name, status, code in (("deleting", 410, "project_unavailable"), ("paused", 429, "quota_exceeded")):
        answer = post(f"Rust {name}", status, event_body(), {"Content-Type": "application/json",
                      "Authorization": f"Bearer {tenants[name]['backend_secret']}"}, code)
        if status == 429:
            results.check(answer.headers.get("retry-after") == "300", "paused environment: Retry-After 300")
    oversize = body[:-1] + b',"props":{"padding":"' + b"x" * (17 * 1024) + b'"}}'
    results.check(16 * 1024 < len(oversize) < 512 * 1024, "Rust size test is one event between 16 and 512 KiB")
    post("Rust event over 16 KiB", 413, oversize, code="payload_too_large")
    post("Rust unsupported media", 415, body, {**normal, "Content-Type": "text/plain"}, "unsupported_media_type")
    for length, status, code in ((4096, 401, "unauthorized"), (4097, 400, "invalid_payload")):
        for suffix in ("A", "%41"):
            query = "x=" + "x" * (length - 2 - len(suffix)) + suffix
            results.check(len(query.encode("ascii")) == length, f"query fixture is exactly {length} raw bytes")
            post(f"Rust raw query {length} bytes ending {suffix}", status,
                 headers={"Content-Type": "application/json"}, code=code, path=f"/v1/events?{query}")
    for tenant in body_tenants:
        for _ in processes:
            answer = request(ports.https, INGEST, "POST", "/v1/events", body=event_body(),
                             headers={"Content-Type": "application/json",
                                      "Authorization": f"Bearer {tenant['backend_secret']}"})
            results.check(answer.status == 202, "body fixture: seeded credential is ready through Caddy")
    before = caddy_status_counts()
    check_slow_body(ports, results, processes, tenants["normal"]["backend_secret"])
    check_hung_bodies(ports, results, processes, tuple(tenant["backend_secret"] for tenant in body_tenants[:10]))
    after: dict[str, float] = {}

    def counted_timeouts() -> bool:
        nonlocal after
        after = caddy_status_counts()
        return after.get("408", 0) - before.get("408", 0) >= 1 + HUNG_BODIES

    results.check(wait_for(counted_timeouts, 5), f"Caddy per-host metrics recorded all {1 + HUNG_BODIES} 408s (positive control)")
    results.check(all(after.get(code, 0) == before.get(code, 0) for code in ("499", "502", "503", "504")),
                  "stalled bodies add no Caddy 499/502/503/504")
    results.check(after.get("503", 0) == before.get("503", 0), "positive body phase: zero Caddy 503 delta")
    check_organization_body_budget(ports, results, processes, body_tenants[0]["backend_secret"],
                                   body_tenants[1]["backend_secret"])


HISTOGRAM = b"http_server_request_duration_seconds"


def check_metrics(ports: Ports, results: Results) -> None:
    """/metrics is served on the ops listeners only; Caddy never routes them (ticket 1-11).

    The direct scrape is the positive control: without it a 404 through Caddy
    would also pass for a binary that has no metrics at all."""
    for name, port in (("ingest", ports.ingest_ops), ("api", ports.api_ops)):
        direct = request(port, "localhost", "GET", "/metrics", tls=False)
        results.check(direct.status == 200 and HISTOGRAM in direct.body,
                      f"{name}: ops listener serves /metrics with the request histogram (got {direct.status})")
    results.ingest_response("/metrics on ingest.", request(ports.https, INGEST, "GET", "/metrics"), 404, code="not_found")
    via_api = request(ports.https, APP, "GET", "/api/metrics")
    results.check(via_api.status == 404 and HISTOGRAM not in via_api.body,
                  f"/api/metrics through Caddy: 404 from the public router (got {via_api.status})")
    via_app = request(ports.https, APP, "GET", "/metrics")
    results.check(via_app.status != 200 and HISTOGRAM not in via_app.body,
                  f"/metrics on the dashboard host: not served (got {via_app.status})")


def check_slow_body(ports: Ports, results: Results, processes: list[RealProcess], credential: str) -> None:
    """One authenticated stalled body against Rust, bounded to 7–9.5 s."""
    previous_logs = caddy_logs()
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    with context.wrap_socket(socket.create_connection(("127.0.0.1", ports.https), timeout=12), server_hostname=INGEST) as tls:
        tls.sendall((f"POST /v1/events HTTP/1.1\r\nHost: {INGEST}\r\n"
                     f"Authorization: Bearer {credential}\r\nContent-Type: application/json\r\n"
                     "Content-Length: 1000\r\nConnection: close\r\n\r\n{").encode())
        started = time.monotonic()
        response = http.client.HTTPResponse(tls, method="POST")
        response.begin()
        ended = time.monotonic()
        slow = Response(response.status, {k.lower(): v for k, v in response.getheaders()}, response.read())
        elapsed = ended - started
        results.check(7 <= elapsed <= 9.5, f"stalled body: Rust deadline in 7–9.5s, got {elapsed:.1f}s")
        rust_response(results, processes, "authenticated stalled body", slow, 408, "request_timeout")
    check_error_log_addresses(results, previous_logs)


HUNG_BODIES = 200
# Owner decision 2026-12-01: an organization may occupy at most 20% of the
# 64 MiB body pool, rounded down to 25 whole 512 KiB reservations per instance.
# Ten independent seeded organizations send 20 bodies each. Round robin over
# the same two local instances keeps the unchanged 200-body positive workload
# below both the organization quota and the 128-body global pool.
BODIES_PER_INSTANCE = 128
ORGANIZATION_BODIES = 25


def stalled_upload(ports: Ports, credential: str) -> tuple[float, float, Response | None]:
    """(send completion, headers completion, response) of the existing upload."""
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    sent: float | None = None
    try:
        with context.wrap_socket(socket.create_connection(("127.0.0.1", ports.https), timeout=20),
                                 server_hostname=INGEST) as tls:
            tls.sendall((f"POST /v1/events HTTP/1.1\r\nHost: {INGEST}\r\n"
                         f"Authorization: Bearer {credential}\r\nContent-Type: application/json\r\n"
                         "Content-Length: 1000\r\nConnection: close\r\n\r\n{").encode())
            sent = time.monotonic()
            response = http.client.HTTPResponse(tls, method="POST")
            response.begin()
            answered = time.monotonic()
            answer = Response(response.status, {k.lower(): v for k, v in response.getheaders()}, response.read())
    except (http.client.HTTPException, OSError):
        # Missing responses fail the count check and have no timing sample.
        failed = sent if sent is not None else 0.0
        return failed, failed, None
    return sent, answered, answer


def hung_response_issues(answer: Response) -> tuple[str, ...]:
    """Field names only: diagnostics must never expose response/log contents."""
    request_id = answer.headers.get("x-request-id", "")
    checks = (
        (answer.status == 408, "status"),
        (_is_uuid(request_id), "request_id UUID"),
        (answer.headers.get("strict-transport-security") == LOCAL_HSTS, "HSTS"),
        (is_json_media(answer.headers.get("content-type", "")), "content-type"),
        *((answer.headers.get(header) == value, header) for header, value in INGEST_HEADERS.items()),
        *((header not in answer.headers, header) for header in NEVER),
    )
    issues = tuple(name for ok, name in checks if not ok)
    if not answer.body:
        return (*issues, "empty JSON body")
    try:
        document = answer.json()
    except (ValueError, UnicodeError):
        return (*issues, "invalid JSON object")
    body_checks = ((error_shape_ok(document), "Error schema"),
                   (isinstance(document, dict) and document.get("code") == "request_timeout", "body code"),
                   (isinstance(document, dict) and document.get("request_id") == request_id, "body request_id"))
    return (*issues, *(name for ok, name in body_checks if not ok))


UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")


def rust_completions(process: RealProcess, status: int) -> set[str]:
    """Request ids of `request completed` events with `status` in one Rust log
    (crates/server/src/lib.rs: the id is a field of the request span)."""
    found: set[str] = set()
    for line in list(process.lines):
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if not isinstance(record, dict) or record.get("message") != "request completed":
            continue
        if record.get("status") != status:
            continue
        found.update(UUID.findall(line))
    return found


def parse_body_budget_count(scrape: str) -> float:
    count = 0.0
    for line in scrape.splitlines():
        match = re.fullmatch(r"ingest_responses_total\{([^}]*)\}\s+(\S+)", line)
        if match is None:
            continue
        labels = dict(re.findall(r'(\w+)="([^"]*)"', match[1]))
        if labels.get("status") != "503" or labels.get("reason") != "body_budget":
            continue
        value = float(match[2])
        if not value.is_integer() or value < 0:
            raise RuntimeError("caddy-contract: invalid Rust body budget counter")
        count += value
    return count


def body_budget_counts(ports: Ports) -> tuple[float, ...]:
    counts = []
    for port in (ports.ingest_ops, ports.ingest_ops_b):
        answer = request(port, "localhost", "GET", "/metrics", tls=False)
        if answer.status != 200 or HISTOGRAM not in answer.body:
            raise RuntimeError("caddy-contract: missing real ingest metrics")
        counts.append(parse_body_budget_count(answer.body.decode()))
    return tuple(counts)


def check_organization_body_budget(ports: Ports, results: Results, processes: list[RealProcess],
                                   credential: str, other_credential: str) -> None:
    """The existing fixed local fixture crosses the 25-per-backend org quota.

    Four early Rust refusals witness that both quotas are occupied before the
    finite request from another organization; the final overlap proves it.
    """
    previous_logs = caddy_logs()
    before, rust_before = caddy_status_counts(), body_budget_counts(ports)
    found: list[tuple[float, float, Response | None]] = []
    lock = threading.Lock()

    def one() -> None:
        outcome = stalled_upload(ports, credential)
        with lock:
            found.append(outcome)

    threads = [threading.Thread(target=one) for _ in range(2 * ORGANIZATION_BODIES + 4)]
    for thread in threads:
        thread.start()

    def quotas_occupied() -> bool:
        with lock:
            refused = [answer for _, _, answer in found if answer is not None and answer.status == 503]
        return len(refused) == 4 and all(after - before == 2 for after, before in zip(body_budget_counts(ports), rust_before))

    occupied = wait_for(quotas_occupied, 5)
    results.check(occupied, "body quota: four actual 503s, two reason=body_budget refusals on each backend")
    started = time.monotonic()
    other = None
    if occupied:
        try:
            other = request(ports.https, INGEST, "POST", "/v1/events", body=event_body(), timeout=3,
                            headers={"Content-Type": "application/json", "Authorization": f"Bearer {other_credential}"})
        except (http.client.HTTPException, OSError):
            results.check(False, "body quota: other-org finite request reset or failed")
    ended = time.monotonic()
    for thread in threads:
        thread.join(timeout=25)
    held = [(start, end, answer) for start, end, answer in found if answer is not None and answer.status == 408]
    refused = [answer for _, _, answer in found if answer is not None and answer.status == 503]
    results.check(len(found) == 54 and len(held) == 50 and len(refused) == 4
                  and all(not hung_response_issues(answer) for _, _, answer in held),
                  "body quota: exactly 50 complete 408s and four 503s, no reset/502")
    results.check(len(held) == 50 and max(start for start, _, _ in held) <= started
                  and ended < min(end for _, end, _ in held),
                  "body quota: other-org request occurred while all 50 held bodies were open")
    if other is not None:
        rust_response(results, processes, "body quota: parallel other organization", other, 202, outcome="accepted")
    for answer in refused:
        rust_response(results, processes, "body quota: same organization", answer, 503, "temporarily_unavailable")
        results.check(answer.headers.get("retry-after") in {"4", "5", "6"}, "body quota: Retry-After 4–6")
    for status, answers, per_instance in ((408, [answer for _, _, answer in held], 25), (503, refused, 2)):
        ids = {answer.headers.get("x-request-id", "") for answer in answers}

        def logged() -> bool:
            completed = [rust_completions(process, status) for process in processes]
            return (len(ids) == 2 * per_instance and all(sum(request_id in done for done in completed) == 1 for request_id in ids)
                    and all(len(ids & done) == per_instance for done in completed))

        results.check(wait_for(logged, 10), f"body quota: unique Rust {status} UUIDs, exactly {per_instance} per backend")
    after: dict[str, float] = {}

    def counted() -> bool:
        nonlocal after
        after = caddy_status_counts()
        return after.get("503", 0) - before.get("503", 0) == 4 and after.get("408", 0) - before.get("408", 0) == 50

    results.check(wait_for(counted, 5), "body quota: separate Caddy metric delta is exactly four 503s and fifty 408s")
    results.check(all(after.get(code, 0) == before.get(code, 0) for code in ("499", "502", "504")),
                  "body quota: no Caddy 499/502/504")
    check_error_log_addresses(results, previous_logs)


def hung_credentials(credentials: tuple[str, ...]) -> tuple[str, ...]:
    if len(credentials) != 10 or len(set(credentials)) != 10 or not all(credentials):
        raise ValueError("caddy-contract: positive body check needs ten distinct fixture credentials")
    return tuple(credential for credential in credentials for _ in range(HUNG_BODIES // 10))


def check_hung_bodies(ports: Ports, results: Results, processes: list[RealProcess], credentials: tuple[str, ...]) -> None:
    """ADR-0010 п. 7: 200 stalled bodies through Caddy to real Rust, all hung at
    once (proved by overlap, not by thread start), each only 408 in 7–9.5 s."""
    previous_logs = caddy_logs()
    found: list[tuple[float, float, Response | None]] = []
    lock = threading.Lock()

    def one(credential: str) -> None:
        outcome = stalled_upload(ports, credential)
        with lock:
            found.append(outcome)

    threads = [threading.Thread(target=one, args=(credential,)) for credential in hung_credentials(credentials)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
    answered = [(start, end, answer) for start, end, answer in found if answer is not None]
    results.check(len(answered) == HUNG_BODIES, f"hung bodies: {len(answered)} of {HUNG_BODIES} answered")
    late = [end - start for start, end, _answer in answered if not 7 <= end - start <= 9.5]
    results.check(not late, f"hung bodies: {len(late)} outside 7–9.5 s from their own start")
    if answered:
        overlap = max(start for start, _end, _answer in answered) < min(end for _start, end, _answer in answered)
        results.check(overlap, "hung bodies: all were open at the same moment (max start < min end)")
    ids = [answer.headers.get("x-request-id", "") for _start, _end, answer in answered]
    per_instance = [0] * len(processes)
    ownership: list[list[bool]] = []

    def all_logged() -> bool:
        nonlocal per_instance, ownership
        # Rust's own completion event with 408, not merely the id somewhere in
        # its log: a Caddy-made 408 must not pass for a Rust answer.
        completed = [rust_completions(process, 408) for process in processes]
        ownership = [[_is_uuid(request_id) and request_id in done for done in completed]
                     for request_id in ids]
        per_instance = [sum(owners[index] for owners in ownership) for index in range(len(processes))]
        return all(sum(owners) == 1 for owners in ownership)

    if ids:
        wait_for(all_logged, 10)
    violations = [f"response {index + 1}: {', '.join(issues)}"
                  for index, ((_start, _end, answer), owners) in enumerate(zip(answered, ownership))
                  if (issues := (*hung_response_issues(answer),
                                 *(("Rust log ownership",) if sum(owners) != 1 else ())))]
    distinct = len({uuid.UUID(request_id) for request_id in ids if _is_uuid(request_id)})
    if distinct != HUNG_BODIES:
        violations.append(f"distinct UUID count {distinct}, want {HUNG_BODIES}")
    examples = "; ".join(violations[:3]) or "none"
    results.check(not violations, f"hung bodies: all {HUNG_BODIES} complete 408 contracts, unique UUIDs and exactly one "
                  f"Rust process per UUID; violations={len(violations)}; examples: {examples}")
    results.check(all(0 < count <= BODIES_PER_INSTANCE for count in per_instance),
                  f"hung bodies: both instances served, none above {BODIES_PER_INSTANCE} ({per_instance})")
    check_error_log_addresses(results, previous_logs)

