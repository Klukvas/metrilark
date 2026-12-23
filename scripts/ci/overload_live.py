#!/usr/bin/env python3
"""G2-12 local overload evidence: two tenants, bounded RSS/in-flight, contractual 503.

Uses the owned real-ingest fixture (disposable control plane + journal) after the
shell step has prepared Caddy and featureless binaries. Prolonged saturation of
one organization must shed only with the overload class from OpenAPI /
ADR-0002 §10 (`temporarily_unavailable`, metric reasons `body_budget` /
`load_shed`, Retry-After 5 ± 20 %), while a second organization keeps getting
202. Thresholds come from published config and ADR-0001/ADR-0010/capacity — not
from invented local numbers.
"""
from __future__ import annotations

import argparse
import errno
import http.client
import importlib.util
import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]

# ADR-0001 §10 «Чтение тела»: 64 MiB / 512 KiB = 128 slots; org share 20 % → 25.
# HttpConfig / crates/core default_max_in_flight = 256 (> 128 so body budget is reachable).
# capacity.md §2: ingestion RSS budget 256 MiB per instance.
# ADR-0002 §10 overload class: Retry-After 5 s ± 20 % → integers 4 / 5 / 6.
BODY_LIMIT = 512 * 1024
INFLIGHT_BODY_BYTES = 64 * 1024 * 1024
GLOBAL_BODY_SLOTS = INFLIGHT_BODY_BYTES // BODY_LIMIT
ORGANIZATION_BODIES = GLOBAL_BODY_SLOTS // 5
MAX_IN_FLIGHT = 256
RSS_BUDGET_BYTES = 256 * 1024 * 1024
BODY_TIMEOUT_SECONDS = 8
OVERLOAD_RETRY_AFTER = frozenset({"4", "5", "6"})
OVERLOAD_METRIC_REASONS = frozenset({"body_budget", "load_shed"})
# Three body-timeout cycles keeps holders cycling while probes continue.
HOLD_SECONDS = 3 * BODY_TIMEOUT_SECONDS
PROBE_INTERVAL_SECONDS = 0.5


def thresholds() -> dict[str, int | frozenset[str]]:
    """Published local-config ceilings the live pass must not invent past."""
    return {
        "max_in_flight": MAX_IN_FLIGHT,
        "organization_bodies": ORGANIZATION_BODIES,
        "global_body_slots": GLOBAL_BODY_SLOTS,
        "rss_budget_bytes": RSS_BUDGET_BYTES,
        "body_timeout_seconds": BODY_TIMEOUT_SECONDS,
        "hold_seconds": HOLD_SECONDS,
        "overload_retry_after": OVERLOAD_RETRY_AFTER,
        "overload_metric_reasons": OVERLOAD_METRIC_REASONS,
    }


def parse_reason_count(scrape: str, reason: str) -> int:
    """Sum `ingest_responses_total` for HTTP 503 with the closed metric reason."""
    total = 0
    for line in scrape.splitlines():
        match = re.fullmatch(r"ingest_responses_total\{([^}]*)\}\s+(\S+)", line)
        if match is None:
            continue
        labels = dict(re.findall(r'(\w+)="([^"]*)"', match[1]))
        if labels.get("status") != "503" or labels.get("reason") != reason:
            continue
        value = float(match[2])
        if not value.is_integer() or value < 0:
            raise RuntimeError("overload-live: invalid ingest_responses_total value")
        total += int(value)
    return total


def overload_metric_total(scrape: str) -> int:
    return sum(parse_reason_count(scrape, reason) for reason in sorted(OVERLOAD_METRIC_REASONS))


def classify_probe(status: int, headers: dict[str, str], body: dict[str, Any] | None) -> str:
    """Map one finished request to a distribution bucket.

    OpenAPI `IngestRetryableError` / ADR-0002 §10: overload answers 503 with
    `code=temporarily_unavailable` and Retry-After in the 5 ± 20 % class. The
    closed metric reason (`body_budget` / `load_shed`) is never in the JSON body.
    """
    if status == 202:
        return "accepted"
    if status == 408 and isinstance(body, dict) and body.get("code") == "request_timeout":
        return "body_timeout"
    if (
        status == 503
        and isinstance(body, dict)
        and body.get("code") == "temporarily_unavailable"
        and headers.get("retry-after") in OVERLOAD_RETRY_AFTER
    ):
        return "overload_503"
    return "unexpected"


def process_rss_bytes(pid: int) -> int:
    """RSS of one live ingest PID via `ps` (KiB on Darwin and Linux procps)."""
    if pid <= 0:
        raise RuntimeError("overload-live: missing ingest pid")
    try:
        output = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True).strip()
    except (OSError, subprocess.SubprocessError) as error:
        # Darwin `ps` exits non-zero for a vanished PID; keep the driver message contractual.
        raise RuntimeError(f"overload-live: ps RSS sample failed for pid {pid}") from error
    if not output or not output.replace(" ", "").isdigit():
        raise RuntimeError("overload-live: ps did not return RSS")
    return int(output.split()[0]) * 1024


@dataclass
class ProbeSample:
    tenant: str
    bucket: str
    status: int


@dataclass
class OverloadEvidence:
    responses: Counter[str] = field(default_factory=Counter)
    overloaded_probes: list[ProbeSample] = field(default_factory=list)
    neighbor_probes: list[ProbeSample] = field(default_factory=list)
    peak_in_flight: int = 0
    max_rss_bytes: int = 0
    metric_delta: tuple[int, ...] = ()
    hold_seconds: float = 0.0

    def record(self, tenant: str, bucket: str, status: int) -> None:
        sample = ProbeSample(tenant, bucket, status)
        self.responses[bucket] += 1
        if tenant == "overloaded":
            self.overloaded_probes.append(sample)
        else:
            self.neighbor_probes.append(sample)


def evaluate_evidence(evidence: OverloadEvidence) -> dict[str, Any]:
    """Fail closed on any non-contractual answer or unbounded resource use."""
    if evidence.hold_seconds + 1e-9 < HOLD_SECONDS:
        raise RuntimeError("overload-live: hold window shorter than the published body-timeout cycles")
    if evidence.peak_in_flight <= 0:
        raise RuntimeError("overload-live: never observed in-flight holders")
    if evidence.peak_in_flight > MAX_IN_FLIGHT:
        raise RuntimeError(
            f"overload-live: peak in-flight {evidence.peak_in_flight} exceeds max_in_flight {MAX_IN_FLIGHT}"
        )
    # Saturation must occupy the org body budget on both instances (2 × 25).
    if evidence.peak_in_flight < 2 * ORGANIZATION_BODIES:
        raise RuntimeError(
            f"overload-live: peak in-flight {evidence.peak_in_flight} below two organization budgets"
        )
    if evidence.max_rss_bytes <= 0:
        raise RuntimeError("overload-live: RSS was never sampled")
    if evidence.max_rss_bytes > RSS_BUDGET_BYTES:
        raise RuntimeError(
            f"overload-live: max RSS {evidence.max_rss_bytes} exceeds budget {RSS_BUDGET_BYTES}"
        )
    if not evidence.overloaded_probes:
        raise RuntimeError("overload-live: no probes against the saturated organization")
    if any(sample.bucket != "overload_503" for sample in evidence.overloaded_probes):
        raise RuntimeError("overload-live: saturated organization received a non-contractual answer")
    if not evidence.neighbor_probes:
        raise RuntimeError("overload-live: no probes against the neighbor organization")
    if any(sample.bucket != "accepted" for sample in evidence.neighbor_probes):
        raise RuntimeError("overload-live: neighbor organization did not keep receiving 202")
    if len(evidence.metric_delta) != 2 or any(delta <= 0 for delta in evidence.metric_delta):
        raise RuntimeError("overload-live: both ingest instances must increment body_budget/load_shed")
    unexpected = evidence.responses.get("unexpected", 0)
    if unexpected:
        raise RuntimeError(f"overload-live: {unexpected} unexpected responses in the distribution")
    return {
        "hold_seconds": evidence.hold_seconds,
        "peak_in_flight": evidence.peak_in_flight,
        "max_rss_bytes": evidence.max_rss_bytes,
        "rss_budget_bytes": RSS_BUDGET_BYTES,
        "max_in_flight": MAX_IN_FLIGHT,
        "organization_bodies": ORGANIZATION_BODIES,
        "responses": dict(evidence.responses),
        "overloaded_probes": len(evidence.overloaded_probes),
        "neighbor_probes": len(evidence.neighbor_probes),
        "metric_delta": list(evidence.metric_delta),
    }


def _load_fixture() -> Any:
    spec = importlib.util.spec_from_file_location("ingest_fixture", Path(__file__).with_name("ingest_fixture.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _json_body(answer: Any) -> dict[str, Any] | None:
    if not answer.body:
        return None
    try:
        document = answer.json()
    except (ValueError, UnicodeError):
        return None
    return document if isinstance(document, dict) else None


def _abortive_close(raw: socket.socket) -> None:
    """Drop TIME_WAIT on the load-generator side (macOS EADDRNOTAVAIL under burst)."""
    raw.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))


def stalled_upload(port: int, credential: str) -> tuple[float, float, Any | None]:
    """Partial body that occupies one organization body slot until the 8 s deadline."""
    support = sys.modules["ingest_fixture"]._support
    sent: float | None = None
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=20) as raw:
            _abortive_close(raw)
            raw.sendall(
                (
                    "POST /v1/events HTTP/1.1\r\nHost: localhost\r\n"
                    f"Authorization: Bearer {credential}\r\n"
                    "Content-Type: application/json\r\n"
                    "Content-Length: 1000\r\nConnection: close\r\n\r\n{"
                ).encode()
            )
            sent = time.monotonic()
            response = http.client.HTTPResponse(raw, method="POST")
            response.begin()
            answered = time.monotonic()
            answer = support.Response(
                response.status,
                {k.lower(): v for k, v in response.getheaders()},
                response.read(),
            )
    except (http.client.HTTPException, OSError):
        failed = sent if sent is not None else 0.0
        return failed, failed, None
    return sent, answered, answer


def scrape_overload_metrics(ports: Any, request: Any, *, attempts: int = 20) -> tuple[int, ...]:
    """Read both ops scrapes; retry local ephemeral exhaustion without relaxing thresholds."""
    last_error: Exception | None = None
    for attempt in range(max(1, attempts)):
        try:
            counts = []
            for port in (ports.ingest_ops, ports.ingest_ops_b):
                try:
                    answer = request(port, "localhost", "GET", "/metrics", tls=False, timeout=2)
                except OSError as error:
                    # TimeoutError ⊂ OSError on macOS; EADDRNOTAVAIL (49) is port exhaustion.
                    raise RuntimeError("overload-live: metrics scrape failed") from error
                if answer.status != 200 or b"ingest_responses_total" not in answer.body:
                    raise RuntimeError("overload-live: missing real ingest metrics")
                counts.append(overload_metric_total(answer.body.decode()))
            return tuple(counts)
        except RuntimeError as error:
            cause = error.__cause__
            if (
                isinstance(cause, OSError)
                and cause.errno == errno.EADDRNOTAVAIL
                and attempt + 1 < attempts
            ):
                last_error = error
                time.sleep(0.25)
                continue
            raise
    assert last_error is not None
    raise last_error


def run_with_fixture(module: Any) -> dict[str, Any]:
    support = module._support
    evidence = OverloadEvidence()
    stop = threading.Event()
    open_lock = threading.Lock()
    open_count = 0

    def bump(delta: int) -> None:
        nonlocal open_count
        with open_lock:
            open_count += delta
            evidence.peak_in_flight = max(evidence.peak_in_flight, open_count)

    with module.stack(body_budget=True) as fixture:
        if len(fixture.body_tenants) < 2:
            raise RuntimeError("overload-live: body_budget seed must provide two organizations")
        overloaded = fixture.body_tenants[0]["backend_secret"]
        neighbor = fixture.body_tenants[1]["backend_secret"]
        before = scrape_overload_metrics(fixture.ports, support.request)
        holders: list[threading.Thread] = []

        def hold(port: int) -> None:
            while not stop.is_set():
                bump(1)
                try:
                    _start, _end, answer = stalled_upload(port, overloaded)
                finally:
                    bump(-1)
                if answer is None:
                    continue
                body = _json_body(answer)
                bucket = classify_probe(answer.status, answer.headers, body)
                # Holders themselves finish as 408 after BODY_TIMEOUT, or 503 once saturated.
                if bucket not in {"body_timeout", "overload_503"}:
                    evidence.responses["unexpected"] += 1
                else:
                    evidence.responses[bucket] += 1

        for port in (fixture.ports.ingest, fixture.ports.ingest_b):
            for _ in range(ORGANIZATION_BODIES + 2):
                thread = threading.Thread(target=hold, args=(port,), daemon=True)
                holders.append(thread)
                thread.start()

        def saturated() -> bool:
            try:
                after = scrape_overload_metrics(fixture.ports, support.request)
            except RuntimeError:
                # Metrics may time out while holders are still filling both budgets.
                return False
            return all(now > start for now, start in zip(after, before)) and evidence.peak_in_flight >= 2 * ORGANIZATION_BODIES

        if not support.wait_for(saturated, 15):
            stop.set()
            for thread in holders:
                thread.join(timeout=20)
            raise RuntimeError("overload-live: failed to saturate both organization body budgets")

        started = time.monotonic()
        deadline = started + HOLD_SECONDS
        while time.monotonic() < deadline:
            for process in fixture.processes:
                evidence.max_rss_bytes = max(
                    evidence.max_rss_bytes, process_rss_bytes(process.child.pid)
                )
            with open_lock:
                saturated_now = open_count >= 2 * ORGANIZATION_BODIES
            # Neighbor fairness is checked every tick; overloaded probes only while
            # both org budgets are still held, so a holder 408→retry gap cannot
            # turn a legitimate 202 into a false non-contractual failure.
            tenants = (("neighbor", neighbor),)
            if saturated_now:
                tenants = (("overloaded", overloaded), ("neighbor", neighbor))
            for tenant, credential in tenants:
                try:
                    answer = support.request(
                        fixture.ports.ingest,
                        "localhost",
                        "POST",
                        "/v1/events",
                        body=module.event_body(),
                        headers={"Content-Type": "application/json", "Authorization": f"Bearer {credential}"},
                        tls=False,
                        timeout=5,
                    )
                except OSError as error:
                    if error.errno == errno.EADDRNOTAVAIL:
                        # Load-generator ephemeral exhaustion, not an ingest answer.
                        continue
                    # Other socket failures are not contractual 503/202; count them.
                    evidence.record(tenant, "unexpected", 0)
                    continue
                body = _json_body(answer)
                bucket = classify_probe(answer.status, answer.headers, body)
                evidence.record(tenant, bucket, answer.status)
            time.sleep(PROBE_INTERVAL_SECONDS)

        evidence.hold_seconds = time.monotonic() - started
        # Stop holders before the closing scrape so macOS can free ephemeral ports
        # (EADDRNOTAVAIL / errno 49) without weakening contractual thresholds.
        stop.set()
        for thread in holders:
            thread.join(timeout=20)
        after = scrape_overload_metrics(fixture.ports, support.request)
        evidence.metric_delta = tuple(now - start for now, start in zip(after, before))
        for process in fixture.processes:
            if process.child.poll() is not None:
                raise RuntimeError("overload-live: an ingest process exited during the hold window")
            evidence.max_rss_bytes = max(evidence.max_rss_bytes, process_rss_bytes(process.child.pid))

    return evaluate_evidence(evidence)


def private_failure_report(directory: Path | None, error: BaseException) -> None:
    """Keep the full traceback in the private evidence dir; stdout stays phase-only."""
    if directory is None:
        return
    try:
        (directory / "failure.txt").write_text(
            "".join(traceback.format_exception(type(error), error, error.__traceback__)),
            encoding="utf-8",
        )
    except OSError:
        pass


def run() -> Path:
    module = _load_fixture()
    target = ROOT / "target" / "ci"
    target.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="overload-live-", dir=target))
    print(f"overload-live: private evidence {directory}", flush=True)
    print(
        "overload-live: thresholds "
        f"max_in_flight={MAX_IN_FLIGHT} organization_bodies={ORGANIZATION_BODIES} "
        f"rss_budget_mib={RSS_BUDGET_BYTES // (1024 * 1024)} hold_s={HOLD_SECONDS}",
        flush=True,
    )
    try:
        summary = run_with_fixture(module)
    except BaseException as error:
        private_failure_report(directory, error)
        raise
    (directory / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(
        "overload-live: ok "
        f"peak_in_flight={summary['peak_in_flight']} "
        f"max_rss_mib={summary['max_rss_bytes'] / (1024 * 1024):.1f} "
        f"overloaded_503={summary['overloaded_probes']} "
        f"neighbor_202={summary['neighbor_probes']} "
        f"metric_delta={summary['metric_delta']}",
        flush=True,
    )
    return directory


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    directory: Path | None = None
    try:
        directory = run()
    except (RuntimeError, OSError, ValueError, subprocess.SubprocessError) as error:
        private_failure_report(directory, error)
        detail = str(error) if isinstance(error, RuntimeError) and str(error).startswith("overload-live:") else type(error).__name__
        print(f"overload-live: failed: {detail}; inspect private reports", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
