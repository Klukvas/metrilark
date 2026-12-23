"""Offline witnesses for the fixed local Caddy body-budget contract."""
from __future__ import annotations

import contextlib
import io
import json
import sys
import threading
import unittest
import uuid
from collections import Counter
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import caddy_support as support

rust = support.sibling("caddy_rust")
fixture = support.sibling("ingest_fixture")


class BodyBudgetContractTests(unittest.TestCase):
    def test_positive_workload_remains_200_with_twenty_per_organization(self) -> None:
        credentials = tuple(f"fixture-{index}" for index in range(10))
        workload = rust.hung_credentials(credentials)
        self.assertEqual(len(workload), 200)
        self.assertEqual(Counter(workload), {credential: 20 for credential in credentials})
        for invalid in (credentials[:9], (*credentials[:9], credentials[0]), (*credentials[:9], "")):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                rust.hung_credentials(invalid)

    def test_optional_seed_keeps_legacy_names_and_requires_all_ten_body_tenants(self) -> None:
        names = ["normal", "paused", "deleting", *(f"body_{index}" for index in range(10))]
        tenants = {name: {"public_id": f"public-{name}", "backend_secret": f"fixture-{name}"} for name in names}
        legacy = {name: tenants[name] for name in names[:3]}
        self.assertEqual(fixture.validate_tenants(legacy), legacy)
        self.assertEqual(fixture.validate_tenants(tenants, body_budget=True), tenants)
        invalid = [legacy, {name: tenant for name, tenant in tenants.items() if name != "body_9"},
                   {**tenants, "body_9": tenants["body_0"]},
                   {**tenants, "body_9": {**tenants["body_9"], "extra": "unexpected"}},
                   {**tenants, "body_9": {**tenants["body_9"], "backend_secret": ""}}]
        for rows in invalid:
            with self.subTest(rows=rows), self.assertRaises(RuntimeError):
                fixture.validate_tenants(rows, body_budget=True)
        with self.assertRaises(RuntimeError):
            fixture.validate_tenants(tenants)

    def test_default_shared_fixture_does_not_opt_in_to_extra_tenants(self) -> None:
        legacy = fixture.IngestFixture(None, {name: {} for name in ("normal", "paused", "deleting")}, (), None, None, {})
        with patch.object(fixture, "preflight"), patch.object(fixture, "_setup", return_value=legacy) as setup:
            with fixture.stack(SimpleNamespace(), "127.0.0.1", ready=False) as actual:
                self.assertIs(actual, legacy)
                self.assertEqual(set(actual.tenants), {"normal", "paused", "deleting"})
                self.assertEqual(actual.body_tenants, ())
        self.assertFalse(setup.call_args.kwargs["body_budget"])

    def test_reason_counter_excludes_other_503_causes_and_rejects_bad_values(self) -> None:
        scrape = '\n'.join([
            'ingest_responses_total{status="503",reason="body_budget"} 2',
            'ingest_responses_total{reason="body_budget",status="503"} 3',
            'ingest_responses_total{status="503",reason="cache_miss_timeout"} 40',
            'ingest_responses_total{status="408",reason="body_budget"} 50',
        ])
        self.assertEqual(rust.parse_body_budget_count(scrape), 5)
        self.assertEqual(rust.parse_body_budget_count(scrape.splitlines()[2]), 0)
        for value in ("-1", "0.5", "NaN", "inf"):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                rust.parse_body_budget_count(f'ingest_responses_total{{status="503",reason="body_budget"}} {value}')

    def negative_check(self, *, wrong_reason: bool = False, other_status: int = 202,
                       outside_overlap: bool = False) -> list[str]:
        processes = [SimpleNamespace(lines=[]) for _ in range(2)]
        for process in processes:
            process.logged = lambda request_id, process=process: any(request_id in line for line in process.lines)
        release = threading.Event()
        lock = threading.Lock()
        upload_count = 0
        scrape_count = 0

        def response(status: int, owner: int) -> support.Response:
            request_id = str(uuid.uuid4())
            processes[owner].lines.append(json.dumps({"message": "request completed", "status": status, "request_id": request_id}))
            payload = ({"results": [{"index": 0, "event_id": "fixture", "status": "accepted", "accepted_at": "2026-12-01T00:00:00Z"}]}
                       if status == 202 else {"code": "request_timeout" if status == 408 else "temporarily_unavailable",
                                               "message": "fixture", "request_id": request_id})
            return support.Response(status, {**support.INGEST_HEADERS, "strict-transport-security": support.LOCAL_HSTS,
                                              "content-type": "application/json", "x-request-id": request_id,
                                              **({"retry-after": "5"} if status == 503 else {})}, json.dumps(payload).encode())

        def upload(_ports: object, _credential: str) -> tuple[float, float, support.Response]:
            nonlocal upload_count
            with lock:
                index = upload_count
                upload_count += 1
            if index < 50:
                self.assertTrue(release.wait(3))
            return 1, 9 if index < 50 else 2, response(408 if index < 50 else 503, index % 2)

        def other(*_args: object, **_kwargs: object) -> support.Response:
            release.set()
            return response(other_status, 0)

        def counts() -> dict[str, float]:
            nonlocal scrape_count
            scrape_count += 1
            return {"503": 4 if scrape_count > 1 else 0, "408": 50 if scrape_count > 1 else 0}

        def wait(predicate: object, _timeout: float) -> bool:
            for _ in range(100):
                if predicate():
                    return True
                threading.Event().wait(0.001)
            release.set()
            return False

        results = support.Results()
        with patch.object(rust, "stalled_upload", side_effect=upload), patch.object(rust, "request", side_effect=other), \
                patch.object(rust, "caddy_logs", return_value=""), patch.object(rust, "check_error_log_addresses"), \
                patch.object(rust, "caddy_status_counts", side_effect=counts), \
                patch.object(rust, "body_budget_counts", side_effect=lambda _: (0, 0) if not upload_count or wrong_reason else (2, 2)), \
                patch.object(rust, "wait_for", side_effect=wait), \
                patch.object(rust.time, "monotonic", return_value=10 if outside_overlap else 3), \
                contextlib.redirect_stdout(io.StringIO()):
            rust.check_organization_body_budget(SimpleNamespace(https=443), results, processes, "fixture-blocked", "fixture-other")
        self.assertEqual(upload_count, 54)
        return results.failures

    def test_negative_phase_requires_rust_reason_both_backends_and_parallel_success(self) -> None:
        self.assertEqual(self.negative_check(), [])
        self.assertTrue(any("reason=body_budget" in failure for failure in self.negative_check(wrong_reason=True)))
        self.assertTrue(any("want 202" in failure for failure in self.negative_check(other_status=503)))
        self.assertTrue(any("while all 50" in failure for failure in self.negative_check(outside_overlap=True)))


if __name__ == "__main__":
    unittest.main()
