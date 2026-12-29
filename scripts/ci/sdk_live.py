#!/usr/bin/env python3
"""Run both production SDKs through the owned real-ingest/Caddy fixture.

The shell step prepares dependencies, plain binaries and borrowed Caddy first.
Reports and payload evidence stay in the worktree's private target directory.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
from contextlib import contextmanager, nullcontext
from datetime import datetime, timezone
from pathlib import Path
from threading import Event
from typing import Any, Iterator
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[2]
SERVER_SUITE = "real ingestion contracts — runs with METRILARK_INGEST_URL and METRILARK_INGEST_KEY, against the assembled stack after 2-32"
SERVER_TESTS = frozenset({
    "accepts a new event using production delivery",
    "recognizes identical event_id and byte-identical body as duplicate",
    "returns terminal HTTP 409 for a changed body with the same event_id without retrying",
    "returns ordered accepted, duplicate, conflict and rejected results within one batch",
    "returns terminal HTTP 401 for a well-formed unknown backend key without retrying",
    "handles a diagnostic singleton with X-Metrilark-Diagnostic",
    "accepts a diagnostic singleton with an issued X-Metrilark-Diagnostic token",
    # G2-11 / G2-26 — ADR-0002 §11: 410 stops the key; quota_exceeded waits 300 s.
    "returns terminal HTTP 410 for a deleting project key and stops every client with that key",
    "quota_exceeded preserves bytes and event_id, emits callback, then retries after the 300s wait",
})
BROWSER_TESTS = {
    "healthy": "healthy tracker contract through real Caddy and ingestion",
    "unavailable": "unavailable journal exposes class 5 and tracker honors Retry-After",
    "capacity": "closed journal exposes class 15 and tracker honors Retry-After",
    "event-race": "event key lock exposes class 1 and tracker recovers after Retry-After",
    "rate-limited": "organization key share exposes rate_limited and tracker recovers after Retry-After",
    # G2-10 — G-27 browser matrix against real ingestion.
    "two-tabs": "two tabs keep independent event IDs through real ingestion",
    "offline-online": "offline then online keeps the same event ID and bytes",
    "pagehide-beacon": "pagehide sends one beacon with a stable ID through real ingestion",
    "gone-one-tab": "a 410 in one tab stops that tab only; the other keeps sending",
    "quota-stop": "quota_exceeded exposes Retry-After 300 and stops the tracker",
}


def server_results(document: dict[str, Any]) -> int:
    assertions = [assertion for suite in document.get("testResults", [])
                  for assertion in suite.get("assertionResults", [])
                  if SERVER_SUITE in assertion.get("ancestorTitles", [])]
    if (document.get("success") is not True or len(assertions) != len(SERVER_TESTS)
            or {item.get("title") for item in assertions} != SERVER_TESTS
            or any(item.get("status") != "passed" for item in assertions)):
        raise RuntimeError("sdk-live: server contracts must all pass, with zero skips")
    return len(assertions)


def verify_journal(accepted: list[dict[str, Any]], rows: list[dict[str, Any]], *, source_class: int) -> int:
    ids = [event.get("event_id") for event in accepted]
    if not ids or any(not isinstance(value, str) or not value for value in ids) or len(set(ids)) != len(ids):
        raise RuntimeError("sdk-live: invalid accepted journal evidence")
    found = [row.get("event_id") for row in rows]
    if len(found) != len(ids) or set(found) != set(ids):
        # Event ids are generated per run and carry no personal data.
        missing = sorted(set(ids) - set(found))
        repeated = sorted({value for value in found if found.count(value) > 1})
        raise RuntimeError(f"sdk-live: journal evidence requires exactly one row per event; "
                           f"missing={missing} repeated={repeated}")
    expected = {event["event_id"]: event for event in accepted}
    for row in rows:
        event = expected[row["event_id"]]
        payload = json.loads(row["decoded_payload"])
        if (row.get("source_class") != source_class or payload.get("name") != event["name"]
                or payload.get("properties") != event.get("properties", {})):
            raise RuntimeError("sdk-live: journal evidence source/name/properties mismatch")
        if "occurred_at" in event:
            instant = datetime.fromisoformat(event["occurred_at"].replace("Z", "+00:00"))
            elapsed = instant - datetime(1970, 1, 1, tzinfo=timezone.utc)
            milliseconds = elapsed.days * 86400000 + elapsed.seconds * 1000 + elapsed.microseconds // 1000
            if payload.get("occurred_at") != milliseconds:
                raise RuntimeError("sdk-live: journal evidence occurred_at mismatch")
        if "url" in event:
            url = urlsplit(event["url"])
            clean = payload.get("url")
            if not isinstance(clean, dict) or clean.get("host") != url.hostname or clean.get("path") != url.path:
                raise RuntimeError("sdk-live: journal evidence URL mismatch")
            for name, values in parse_qs(url.query).items():
                if name in {"utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "ref"} and clean.get(name) != values[0]:
                    raise RuntimeError("sdk-live: journal evidence URL parameter mismatch")
    return len(rows)


def server_evidence(records: list[dict[str, Any]]) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    accepted = [record.get('event') for record in records if record.get('outcome') == 'accepted']
    rejected = [record for record in records if record.get('outcome') == 'rejected']
    # Four ordinary accepts + one issued-token diagnostic accept (3-06 S6).
    if (len(accepted) != 5 or len(records) != len(accepted) + len(rejected)
            or any(not isinstance(event, dict) for event in accepted)):
        raise RuntimeError('sdk-live: server contracts require five accepted event controls')
    # 410 is terminal (ADR-0002 §11); quota_exceeded retries and must not appear here.
    # Negative diagnostic (unknown token) stays; the issued-token path is accepted above.
    expected = {(400, 'diagnostic_token_invalid'), (401, 'unauthorized'), (202, 'event_too_old'),
                (410, 'project_unavailable')}
    ids = [record.get('event_id') for record in rejected]
    accepted_ids = {event.get('event_id') for event in accepted}
    if (len(rejected) != 4 or {(record.get('http_status'), record.get('code')) for record in rejected} != expected
            or any(not isinstance(value, str) or not value for value in ids)
            or len(set(ids)) != len(ids) or accepted_ids.intersection(ids)):
        raise RuntimeError('sdk-live: invalid or missing server rejection evidence')
    return accepted, rejected


def verify_server_evidence(records: list[dict[str, Any]], rows: list[dict[str, Any]]) -> int:
    accepted, rejected = server_evidence(records)
    rejected_ids = {record['event_id'] for record in rejected}
    if any(row.get('event_id') in rejected_ids for row in rows):
        raise RuntimeError('sdk-live: rejected server event reached journal')
    return verify_journal(accepted, rows, source_class=2)


def browser_results(document: dict[str, Any], phase: str) -> int:
    def specs(suites: list[dict[str, Any]]) -> list[dict[str, Any]]:
        return [spec for suite in suites for spec in [*suite.get("specs", []), *specs(suite.get("suites", []))]]

    selected = specs(document.get("suites", []))
    tests = [test for spec in selected for test in spec.get("tests", [])]
    if (len(selected) != 1 or selected[0].get("title") != BROWSER_TESTS[phase]
            or len(tests) != 1 or tests[0].get("expectedStatus") != "passed"
            or tests[0].get("status") != "expected" or document.get("errors")
            or len(tests[0].get("results", [])) != 1
            or tests[0]["results"][0].get("status") != "passed"):
        raise RuntimeError("sdk-live: browser contract must pass once, with zero skips/retries")
    return 1


def private_write(path: Path, contents: str) -> None:
    with open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o600)) as output:
        output.write(contents)


def run_package(package: str, arguments: list[str], environment: dict[str, str], directory: Path, label: str) -> None:
    print(f"sdk-live: running {label}", flush=True)
    result = subprocess.run(["pnpm", *arguments], cwd=ROOT / "sdk" / package, env=environment,
                            text=True, capture_output=True, timeout=300)
    private_write(directory / f"{label}.log", result.stdout + result.stderr)
    if result.returncode:
        raise RuntimeError(f"sdk-live: {label} failed (exit {result.returncode}); private report retained")


def run_server(fixture: Any, environment: dict[str, str], directory: Path) -> int:
    report, evidence = directory / "server.json", directory / "server-events.jsonl"
    if not environment.get("METRILARK_INGEST_DIAGNOSTIC_TOKEN"):
        raise RuntimeError("sdk-live: issued diagnostic token required for server positives")
    env = {**environment, "METRILARK_INGEST_URL": fixture.ingest_url + "/v1/events",
           "METRILARK_INGEST_KEY": fixture.server_key, "METRILARK_INGEST_RESOLVER_ADDRESS": "127.0.0.1",
           "METRILARK_INGEST_KEY_DELETING": fixture.deleting_key,
           "METRILARK_INGEST_KEY_PAUSED": fixture.paused_key,
           "METRILARK_SDK_LIVE_EVIDENCE": str(evidence)}
    # A parent shell must not disable TLS; issued tokens come from the fixture only.
    env.pop("NODE_TLS_REJECT_UNAUTHORIZED", None)
    run_package("server-ts", ["exec", "vitest", "run", "test/http.test.ts", "--reporter=json", f"--outputFile={report}"],
                env, directory, "server")
    count = server_results(json.loads(report.read_text()))
    records = [json.loads(line) for line in evidence.read_text().splitlines()]
    accepted, rejected = server_evidence(records)
    event_ids = tuple([event['event_id'] for event in accepted] + [record['event_id'] for record in rejected])
    verified = verify_server_evidence(records, fixture.journal_rows(event_ids))
    print(f"sdk-live: server contracts {count} passed, 0 skipped; {verified} accepted journal rows verified; "
          f"{len(rejected)} refused IDs have journal.event=0", flush=True)
    return count


def browser_journal_rows(fixture: Any, event_ids: tuple[str, ...]) -> list[dict[str, Any]]:
    # Detached keepalive request observation precedes delivery/commit. Retry the
    # exact accepted ID snapshot, never the SDK request or its CDP response.
    deadline = time.monotonic() + 30
    rows = fixture.journal_rows(event_ids)
    while len(rows) < len(event_ids) and time.monotonic() < deadline:
        time.sleep(0.1)
        rows = fixture.journal_rows(event_ids)
    return rows


@contextmanager
def browser_control(fixture: Any, directory: Path, phase: str) -> Iterator[str]:
    """Private Node/driver handshake; never intercept an ingestion request."""
    prefix = directory / f"control-{phase}"
    stopped = Event()
    deadline = time.monotonic() + 150

    def wait_file(suffix: str) -> bool:
        while not Path(f"{prefix}.{suffix}").exists():
            if stopped.wait(0.02):
                return False
            if time.monotonic() >= deadline:
                raise RuntimeError("sdk-live: browser control handshake timed out")
        return True

    def race_count(port: int, *, cancellable: bool = True) -> int | None:
        while time.monotonic() < deadline:
            if cancellable and stopped.is_set():
                return None
            try:
                return fixture.browser_event_race_count(port)
            except TimeoutError:
                # Retry a slow local scrape without holding up release on a
                # long socket timeout. Missing/invalid counters still fail.
                if cancellable and stopped.wait(0.02):
                    return None
        raise RuntimeError("sdk-live: event_id_race metrics observation timed out")

    def control() -> tuple[int, ...] | None:
        nonlocal deadline
        if phase == "event-race":
            if not wait_file("arm"):
                return
            # The bounded pre-arm wait includes package/browser startup. Give
            # the controlled phase its full deadline after the tracker arms it.
            deadline = time.monotonic() + 150
            event_id = json.loads(Path(f"{prefix}.arm").read_text())["event_id"]
            ports = (fixture.ports.ingest_ops, fixture.ports.ingest_ops_b)
            initial = tuple(race_count(port) for port in ports)
            if any(value is None for value in initial):
                return None
            before = tuple(value for value in initial if value is not None)
            held = fixture.browser_event_lock(event_id, timeout_seconds=max(1, deadline - time.monotonic()))
        else:
            with fixture.browser_key_share():
                private_write(Path(f"{prefix}.ready"), "ready\n")
                wait_file("release")
            return None

        finished = Event()

        def observe(port: int, baseline: int) -> bool:
            while not stopped.is_set() and not finished.is_set():
                if time.monotonic() >= deadline:
                    raise RuntimeError("sdk-live: event_id_race response observation timed out")
                try:
                    if fixture.browser_event_race_count(port) > baseline:
                        return True
                except TimeoutError:
                    pass  # The other instance can still confirm the first failure.
                finished.wait(0.02)
            return False

        with ThreadPoolExecutor(max_workers=len(ports)) as metrics:
            with held:
                private_write(Path(f"{prefix}.ready"), "ready\n")
                observers = [metrics.submit(observe, port, baseline) for port, baseline in zip(ports, before)]
                observed = False
                try:
                    while not stopped.is_set():
                        done, _ = wait(observers, timeout=0.02, return_when=FIRST_COMPLETED)
                        if done:
                            observed = any(observer.result() for observer in done)
                            break
                finally:
                    finished.set()
            # Release before joining a slow peer scrape; still propagate its
            # errors rather than discarding fixture failures after release.
            for observer in observers:
                observer.result()
        return before if observed else None

    with ThreadPoolExecutor(max_workers=1) as executor:
        worker = executor.submit(control)
        try:
            yield str(prefix)
        finally:
            stopped.set()
            # Propagates fixture errors as well as guaranteeing release on a
            # failed Playwright run before disposable database cleanup.
            before = worker.result(timeout=45)
        # Cancellation still releases the lock, but normal completion requires
        # proof of the first 503's specific cause, across both ingest instances.
        if phase == "event-race":
            ports = (fixture.ports.ingest_ops, fixture.ports.ingest_ops_b)
            if before is None or sum(race_count(port, cancellable=False) for port in ports) != sum(before) + 1:
                raise RuntimeError("sdk-live: expected exactly one event_id_race response")


def run_browser(fixture: Any, environment: dict[str, str], directory: Path, phase: str) -> int:
    evidence = directory / f"browser-{phase}-events.json"
    report = directory / f"browser-{phase}.json"
    env = {**environment, "METRILARK_INGEST_URL": fixture.ingest_url + "/v1/events",
           "METRILARK_BROWSER_PUBLIC_ID": fixture.public_id,
           "METRILARK_BROWSER_PAUSED_PUBLIC_ID": fixture.tenants["paused"]["public_id"],
           "METRILARK_BROWSER_DELETING_PUBLIC_ID": fixture.deleting_public_id,
           "METRILARK_BROWSER_ORIGIN": fixture.browser_origin,
           "METRILARK_SDK_LIVE_PHASE": phase, "METRILARK_SDK_LIVE_EVIDENCE": str(evidence),
           "PLAYWRIGHT_JSON_OUTPUT_FILE": str(report)}
    # Issued browser token is planted once in run_server; keep it for healthy dt.
    if "METRILARK_BROWSER_DIAGNOSTIC_TOKEN" in environment:
        env["METRILARK_BROWSER_DIAGNOSTIC_TOKEN"] = environment["METRILARK_BROWSER_DIAGNOSTIC_TOKEN"]
    controlled = phase in {"event-race", "rate-limited"}
    with browser_control(fixture, directory, phase) if controlled else nullcontext(None) as control:
        if control is not None:
            env = {**env, "METRILARK_SDK_LIVE_CONTROL": control}
        run_package("browser", ["exec", "playwright", "test", "--config", "playwright.live.config.ts", "--reporter=json"],
                    env, directory, f"browser-{phase}")
    count = browser_results(json.loads(report.read_text()), phase)
    document = json.loads(evidence.read_text())
    if document.get("phase") != phase:
        raise RuntimeError("sdk-live: browser evidence phase mismatch")
    accepted = document.get("accepted", [])
    accepted_phases = {"healthy", "event-race", "rate-limited", "two-tabs", "offline-online",
                       "pagehide-beacon", "gone-one-tab"}
    if phase in accepted_phases:
        if controlled and (len(accepted) != 1 or document.get("rejected") or document.get("unconfirmed")):
            raise RuntimeError("sdk-live: recovered browser requires one confirmed accepted event")
        if phase == "two-tabs" and len(accepted) != 2:
            raise RuntimeError("sdk-live: two-tabs requires two accepted events")
        if phase in {"offline-online", "pagehide-beacon", "gone-one-tab"} and len(accepted) != 1:
            raise RuntimeError(f"sdk-live: {phase} requires one accepted event")
        if accepted:
            verify_journal(accepted, browser_journal_rows(fixture, tuple(event["event_id"] for event in accepted)),
                           source_class=1)
    elif accepted:
        raise RuntimeError("sdk-live: refusing browser phase must not claim acceptance")
    rejected = document.get("rejected", [])
    if phase == "unavailable" and rejected:
        raise RuntimeError("sdk-live: ACK timeout is unconfirmed, not rejected")
    if phase == "quota-stop" and (len(rejected) != 1 or document.get("accepted") or document.get("unconfirmed")):
        raise RuntimeError("sdk-live: quota-stop requires one rejected control and no accepts")
    if phase == "gone-one-tab" and not rejected:
        raise RuntimeError("sdk-live: gone-one-tab requires the stopped tab's rejected control")
    if rejected and fixture.journal_rows(tuple(rejected)):
        raise RuntimeError("sdk-live: rejected browser event reached journal")
    print(f"sdk-live: browser {phase} {count} passed, 0 skipped; {len(accepted)} accepted journal rows verified", flush=True)
    return count


def run_with_fixture(module: Any, environment: dict[str, str], directory: Path) -> None:
    with module.stack() as fixture:
        # Plant tokens before server+browser so both positive paths share one issue.
        tokens = fixture.issue_diagnostic_tokens()
        environment = {
            **environment,
            "METRILARK_INGEST_DIAGNOSTIC_TOKEN": tokens["trusted_server"],
            "METRILARK_BROWSER_DIAGNOSTIC_TOKEN": tokens["public_browser"],
        }
        run_server(fixture, environment, directory)
        run_browser(fixture, environment, directory, "healthy")
        run_browser(fixture, environment, directory, "two-tabs")
        run_browser(fixture, environment, directory, "offline-online")
        run_browser(fixture, environment, directory, "pagehide-beacon")
        run_browser(fixture, environment, directory, "gone-one-tab")
        run_browser(fixture, environment, directory, "quota-stop")
        run_browser(fixture, environment, directory, "event-race")
        run_browser(fixture, environment, directory, "rate-limited")
        # G2-05 before privacy_close: needs an open journal. Kills ingest B; later
        # phases go through Caddy onto the surviving upstream.
        burst = fixture.concurrent_quota_burst()
        print(f"sdk-live: concurrent quota burst accepted={burst['accepted']} "
              f"quota_exceeded={burst['quota_exceeded']} unavailable={burst['unavailable']} "
              f"usage_delta={burst['usage_after'] - burst['usage_before']} "
              f"(stop={burst['stop_events']}+tol={burst['trial_tolerance']})", flush=True)
        # Pause only the fixture's owned replica. Always restore it before cleanup,
        # including a failed browser assertion or a timed-out runner.
        e3 = module.sibling("journal_e3")
        fresh = module.wait_for(lambda: fixture.nodes.psql(
            "SELECT EXISTS (SELECT FROM journal.budget_snapshot WHERE scope='global' "
            "AND written_at > clock_timestamp() - interval '5 seconds')") == "t", 10)
        if not fresh:
            raise RuntimeError("sdk-live: fresh sampler snapshot required before pausing replica")
        paused = False
        try:
            e3.docker("pause", fixture.nodes.standby)
            paused = True
            run_browser(fixture, environment, directory, "unavailable")
        finally:
            if paused:
                e3.docker("unpause", fixture.nodes.standby)
                fixture.nodes.enable_sync()
        unconfirmed = json.loads((directory / "browser-unavailable-events.json").read_text()).get("unconfirmed", [])
        if not unconfirmed or len(set(unconfirmed)) != len(unconfirmed):
            raise RuntimeError("sdk-live: unavailable phase needs unique unconfirmed controls")
        rows = fixture.journal_rows(tuple(unconfirmed))
        if len({row["event_id"] for row in rows}) != len(rows):
            raise RuntimeError("sdk-live: unconfirmed retries produced duplicate journal rows")
        print(f"sdk-live: {len(unconfirmed)} unconfirmed browser events have {len(rows)} journal rows after replica resumes", flush=True)
        # The guarded product function closes admission in this disposable DB.
        # session_user (not current_user) is its authority check.
        fixture.nodes.psql("SET SESSION AUTHORIZATION journal_maint; SELECT journal.privacy_close('sdk_live')")
        run_browser(fixture, environment, directory, "capacity")
        # SIGTERM drain flushes sdk_seen_report; the allowlisted versions must land in CP.
        for process in fixture.processes:
            process.stop()
        seen = fixture.control_sql(
            "SELECT count(*)::text FROM public.sdk_version_seen "
            "WHERE (sdk_name,major,minor,patch) IN (('browser',0,2,1),('node',0,1,0))"
        )
        if int(seen or "0") < 1:
            raise RuntimeError(
                "sdk-live: allowlisted browser 0.2.1 or node 0.1.0 must reach sdk_version_seen after drain"
            )
        print(f"sdk-live: sdk_version_seen has {seen} allowlisted row(s) of the current SDKs after drain", flush=True)
    print("sdk-live: 9 server and 10 browser contracts passed, 0 skipped; G2-05 burst verified", flush=True)


def run() -> None:
    spec = importlib.util.spec_from_file_location("ingest_fixture", Path(__file__).with_name("ingest_fixture.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    target = ROOT / "target" / "ci"
    target.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="sdk-live-", dir=target))
    print(f"sdk-live: private evidence {directory}", flush=True)
    ca = module._support.caddy_command("exec", "-T", "caddy", "cat", "/data/caddy/pki/authorities/local/root.crt")
    certificate = directory / "caddy-root.crt"
    private_write(certificate, ca)
    environment = {**os.environ, "NODE_EXTRA_CA_CERTS": str(certificate)}
    run_with_fixture(module, environment, directory)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    try:
        run()
    except (RuntimeError, OSError, ValueError, subprocess.SubprocessError) as error:
        # Driver messages contain phases/counts only; subprocess output stays private.
        detail = str(error) if isinstance(error, RuntimeError) and str(error).startswith("sdk-live:") else type(error).__name__
        print(f"sdk-live: failed: {detail}; inspect private reports", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
