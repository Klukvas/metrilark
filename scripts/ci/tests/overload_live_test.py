"""Offline contracts for G2-12 overload counting and published thresholds."""
from __future__ import annotations

import importlib.util
import sys
import unittest
from collections import Counter
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "overload_live", Path(__file__).resolve().parents[1] / "overload_live.py"
)
assert SPEC is not None and SPEC.loader is not None
live = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = live
SPEC.loader.exec_module(live)


class OverloadThresholdTests(unittest.TestCase):
    def test_thresholds_match_adr_and_default_config_not_invented_locals(self) -> None:
        # ADR-0001 §10 body pool 64 MiB / 512 KiB, org 20 %; HttpConfig max_in_flight;
        # capacity.md §2 ingestion RSS 256 MiB; ADR-0002 §10 class 5 ± 20 %.
        values = live.thresholds()
        self.assertEqual(values["max_in_flight"], 256)
        self.assertEqual(values["global_body_slots"], 128)
        self.assertEqual(values["organization_bodies"], 25)
        self.assertEqual(values["rss_budget_bytes"], 256 * 1024 * 1024)
        self.assertEqual(values["body_timeout_seconds"], 8)
        self.assertEqual(values["hold_seconds"], 24)
        self.assertEqual(values["overload_retry_after"], frozenset({"4", "5", "6"}))
        self.assertEqual(values["overload_metric_reasons"], frozenset({"body_budget", "load_shed"}))
        self.assertGreater(values["max_in_flight"], values["global_body_slots"])
        self.assertEqual(values["organization_bodies"], values["global_body_slots"] // 5)

    def test_reason_counter_sums_only_matching_503_and_rejects_bad_values(self) -> None:
        scrape = "\n".join(
            [
                'ingest_responses_total{status="503",reason="body_budget"} 2',
                'ingest_responses_total{reason="load_shed",status="503"} 3',
                'ingest_responses_total{status="503",reason="ack_deadline"} 40',
                'ingest_responses_total{status="408",reason="body_budget"} 50',
            ]
        )
        self.assertEqual(live.parse_reason_count(scrape, "body_budget"), 2)
        self.assertEqual(live.parse_reason_count(scrape, "load_shed"), 3)
        self.assertEqual(live.overload_metric_total(scrape), 5)
        for value in ("-1", "0.5", "NaN", "inf"):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                live.parse_reason_count(
                    f'ingest_responses_total{{status="503",reason="body_budget"}} {value}',
                    "body_budget",
                )

    def test_classify_probe_accepts_only_contractual_overload_and_202(self) -> None:
        # OpenAPI IngestRetryableError: client sees temporarily_unavailable, not the metric reason.
        self.assertEqual(
            live.classify_probe(503, {"retry-after": "5"}, {"code": "temporarily_unavailable"}),
            "overload_503",
        )
        self.assertEqual(
            live.classify_probe(503, {"retry-after": "4"}, {"code": "temporarily_unavailable"}),
            "overload_503",
        )
        self.assertEqual(
            live.classify_probe(503, {"retry-after": "6"}, {"code": "temporarily_unavailable"}),
            "overload_503",
        )
        self.assertEqual(live.classify_probe(202, {}, {"results": []}), "accepted")
        self.assertEqual(
            live.classify_probe(408, {}, {"code": "request_timeout"}),
            "body_timeout",
        )
        for bad in (
            (503, {"retry-after": "5"}, {"code": "body_budget"}),
            (503, {"retry-after": "15"}, {"code": "temporarily_unavailable"}),
            (503, {}, {"code": "temporarily_unavailable"}),
            (429, {"retry-after": "5"}, {"code": "rate_limited"}),
            (500, {}, {"code": "temporarily_unavailable"}),
        ):
            with self.subTest(bad=bad):
                self.assertEqual(live.classify_probe(*bad), "unexpected")


class OverloadEvidenceTests(unittest.TestCase):
    def evidence(self, **overrides: object) -> live.OverloadEvidence:
        base = live.OverloadEvidence(
            responses=Counter({"overload_503": 10, "accepted": 10, "body_timeout": 50}),
            overloaded_probes=[live.ProbeSample("overloaded", "overload_503", 503) for _ in range(10)],
            neighbor_probes=[live.ProbeSample("neighbor", "accepted", 202) for _ in range(10)],
            peak_in_flight=50,
            max_rss_bytes=64 * 1024 * 1024,
            metric_delta=(3, 4),
            hold_seconds=live.HOLD_SECONDS,
        )
        for name, value in overrides.items():
            setattr(base, name, value)
        return base

    def test_evaluate_evidence_accepts_bounded_two_tenant_pass(self) -> None:
        summary = live.evaluate_evidence(self.evidence())
        self.assertEqual(summary["peak_in_flight"], 50)
        self.assertEqual(summary["overloaded_probes"], 10)
        self.assertEqual(summary["neighbor_probes"], 10)
        self.assertEqual(summary["metric_delta"], [3, 4])

    def test_evaluate_evidence_rejects_short_hold_or_unbounded_in_flight(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "hold window"):
            live.evaluate_evidence(self.evidence(hold_seconds=live.HOLD_SECONDS - 1))
        with self.assertRaisesRegex(RuntimeError, "max_in_flight"):
            live.evaluate_evidence(self.evidence(peak_in_flight=live.MAX_IN_FLIGHT + 1))
        with self.assertRaisesRegex(RuntimeError, "two organization budgets"):
            live.evaluate_evidence(self.evidence(peak_in_flight=live.ORGANIZATION_BODIES))

    def test_evaluate_evidence_rejects_rss_over_budget_and_noncontractual_answers(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "RSS"):
            live.evaluate_evidence(self.evidence(max_rss_bytes=live.RSS_BUDGET_BYTES + 1))
        with self.assertRaisesRegex(RuntimeError, "non-contractual"):
            live.evaluate_evidence(
                self.evidence(
                    overloaded_probes=[live.ProbeSample("overloaded", "unexpected", 500)],
                    responses=Counter({"unexpected": 1, "accepted": 1}),
                )
            )
        with self.assertRaisesRegex(RuntimeError, "neighbor"):
            live.evaluate_evidence(
                self.evidence(
                    neighbor_probes=[live.ProbeSample("neighbor", "overload_503", 503)],
                )
            )
        with self.assertRaisesRegex(RuntimeError, "both ingest"):
            live.evaluate_evidence(self.evidence(metric_delta=(2, 0)))
        with self.assertRaisesRegex(RuntimeError, "unexpected responses"):
            live.evaluate_evidence(
                self.evidence(responses=Counter({"overload_503": 10, "accepted": 10, "unexpected": 1}))
            )

    def test_process_rss_bytes_reads_ps_kib_and_rejects_garbage(self) -> None:
        with patch.object(live.subprocess, "check_output", return_value=" 4096\n") as check:
            self.assertEqual(live.process_rss_bytes(42), 4096 * 1024)
        self.assertEqual(check.call_args.args[0], ["ps", "-o", "rss=", "-p", "42"])
        with patch.object(live.subprocess, "check_output", return_value="not-a-number\n"):
            with self.assertRaisesRegex(RuntimeError, "ps did not return RSS"):
                live.process_rss_bytes(42)
        with self.assertRaisesRegex(RuntimeError, "missing ingest pid"):
            live.process_rss_bytes(0)
        with patch.object(
            live.subprocess,
            "check_output",
            side_effect=FileNotFoundError("ps"),
        ):
            with self.assertRaisesRegex(RuntimeError, "ps RSS sample failed"):
                live.process_rss_bytes(42)

    def test_scrape_overload_metrics_requires_both_ops_ports(self) -> None:
        ports = SimpleNamespace(ingest_ops=11, ingest_ops_b=12)

        def metrics(port: int, *_args: object, **_kwargs: object) -> SimpleNamespace:
            body = (
                '# TYPE ingest_responses_total counter\n'
                f'ingest_responses_total{{status="503",reason="body_budget"}} {port - 10}\n'
            ).encode()
            return SimpleNamespace(status=200, body=body)

        self.assertEqual(live.scrape_overload_metrics(ports, metrics), (1, 2))
        with self.assertRaisesRegex(RuntimeError, "missing real ingest metrics"):
            live.scrape_overload_metrics(
                ports,
                lambda *_a, **_k: SimpleNamespace(status=200, body=b"no counters"),
            )

    def test_scrape_overload_metrics_retries_ephemeral_exhaustion(self) -> None:
        ports = SimpleNamespace(ingest_ops=11, ingest_ops_b=12)
        calls = {"n": 0}

        def flaky(port: int, *_args: object, **_kwargs: object) -> SimpleNamespace:
            calls["n"] += 1
            if calls["n"] < 3:
                raise OSError(live.errno.EADDRNOTAVAIL, "Can't assign requested address")
            body = (
                '# TYPE ingest_responses_total counter\n'
                f'ingest_responses_total{{status="503",reason="body_budget"}} {port - 10}\n'
            ).encode()
            return SimpleNamespace(status=200, body=body)

        with patch.object(live.time, "sleep"):
            self.assertEqual(live.scrape_overload_metrics(ports, flaky, attempts=5), (1, 2))
        self.assertGreaterEqual(calls["n"], 3)


if __name__ == "__main__":
    unittest.main()
