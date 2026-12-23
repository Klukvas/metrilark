"""Monthly SLO report (4-08 S17): its queries are the ones promtool runs on the
S8 reference series (ops/observability/rules/tests/slo_report_test.yml), and
its arithmetic on a fake Prometheus API. The metric-name case needs PyYAML
(alert_metrics.py) and runs in the alert-rules step; plain python3 skips it."""
from __future__ import annotations

import importlib.util
import json
import re
import sys
import unittest
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from fake_prometheus import FakePrometheus  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]
PROMTOOL_CASES = ROOT / "ops/observability/rules/tests/slo_report_test.yml"
HAS_YAML = importlib.util.find_spec("yaml") is not None


def load(name: str, path: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


REPORT = load("slo_report_under_test", "ops/observability/slo_report.py")
PROM = sys.modules["prometheus_api"]
MAINTENANCE = sys.modules["maintenance"]
TEMPLATES = {**{name: q.template for name, q in REPORT.QUERIES.items()},
             "degraded_since": PROM.DEGRADED_SINCE_QUERY, "guard_seen": PROM.GUARD_SEEN_QUERY}


def utc(text: str) -> float:
    return datetime.fromisoformat(text).replace(tzinfo=timezone.utc).timestamp()


def template_pattern(template: str) -> re.Pattern[str]:
    return re.compile(re.escape(template).replace(re.escape("{range}"), r"(\d+)m") + "$")


PATTERNS = {name: template_pattern(template) for name, template in TEMPLATES.items()}


def parse(query: str) -> tuple[str, int]:
    for name, pattern in PATTERNS.items():
        match = pattern.match(query)
        if match:
            return name, int(match.group(1)) if match.groups() else 0
    raise AssertionError(f"not a query of the report: {query}")


# November 2026: 43 200 minutes, 8 640 windows. Sub-range values answer the
# excluded maintenance: 45 min on the 10th, 15 of the 30 min on the 20th.
MONTH = 43_200
CANNED = {
    ("minutes_evaluated", MONTH): {"": 43_150}, ("minutes_evaluated", 45): {"": 45}, ("minutes_evaluated", 15): {"": 15},
    ("minutes_bad", MONTH): {"": 160}, ("minutes_bad", 45): {"": 30},
    ("ack_windows_counted", MONTH): {"": 4_000}, ("ack_windows_counted", 45): {"": 9}, ("ack_windows_counted", 15): {"": 3},
    ("ack_windows_bad", MONTH): {"": 30}, ("ack_windows_bad", 45): {"": 9},
    ("ack_pooled_good", MONTH): {"": 50_000}, ("ack_pooled_fast", MONTH): {"": 48_000},
    ("freshness_windows", MONTH): {"": 8_640}, ("freshness_windows", 45): {"": 9}, ("freshness_windows", 15): {"": 3},
    ("freshness_bad", MONTH): {"": 100}, ("freshness_bad", 45): {"": 9},
    ("report_requests", MONTH): {"aggregates_short": 1_000, "aggregates_long": 150, "raw": 400},
    ("report_requests", 60): {"aggregates_short": 10},
    ("report_within_target", MONTH): {"aggregates_short": 960, "aggregates_long": 150, "raw": 370},
    ("report_within_target", 60): {"aggregates_short": 10},
    ("report_rejected", MONTH): {"": 20},
}
DEGRADED = ((utc("2026-11-05T10:00:30"), utc("2026-11-05T10:30:30")),
            (utc("2026-11-12T23:50:00"), utc("2026-11-13T00:20:00")))
BAD_MINUTES = ((utc("2026-11-08T10:00"), utc("2026-11-08T10:20"), 1.0),   # 20 min: an outage
               (utc("2026-11-15T05:00"), utc("2026-11-15T05:10"), None),  # no sample: bad
               (utc("2026-11-15T05:10"), utc("2026-11-15T05:18"), 1.0),   # 18 min with the gap
               (utc("2026-11-18T07:00"), utc("2026-11-18T07:10"), 1.0),   # 10 min: not an outage
               (utc("2026-11-10T02:00"), utc("2026-11-10T02:45"), 1.0))   # excluded maintenance


def answer(query: str, at: float) -> list[tuple[dict[str, str], float]]:
    if query == REPORT.MINUTE_SERIES:
        for start, end, value in BAD_MINUTES:
            if start < at <= end:
                return [] if value is None else [({}, value)]
        return [({}, 0.0)]
    name, minutes = parse(query)
    if name == "guard_seen":
        return [({}, 2.0)]
    if name == "degraded_since":
        return [({}, start) for start, end in DEGRADED if start <= at < end]
    values = CANNED.get((name, minutes), {})
    return [({"report_class": key} if key else {}, value) for key, value in values.items()]


WINDOWS = [
    MAINTENANCE.MaintenanceWindow(datetime(2026, 11, 10, 2, tzinfo=timezone.utc), datetime(2026, 11, 10, 2, 45, tzinfo=timezone.utc),
                                  datetime(2026, 11, 5, tzinfo=timezone.utc), "Обновление PostgreSQL"),
    MAINTENANCE.MaintenanceWindow(datetime(2026, 11, 20, 3, tzinfo=timezone.utc), datetime(2026, 11, 20, 3, 30, tzinfo=timezone.utc),
                                  datetime(2026, 11, 16, tzinfo=timezone.utc), "Смена ключей журнала"),
    MAINTENANCE.MaintenanceWindow(datetime(2026, 11, 25, 1, tzinfo=timezone.utc), datetime(2026, 11, 25, 1, 30, tzinfo=timezone.utc),
                                  datetime(2026, 11, 24, tzinfo=timezone.utc), "Анонс опоздал"),
]


class PromtoolParityTest(unittest.TestCase):
    def test_promtool_cases_run_exactly_the_report_queries(self) -> None:
        expressions = re.findall(r"^\s*- expr: (.+)$", PROMTOOL_CASES.read_text(encoding="utf-8"), re.M)
        covered = {parse(expression)[0] for expression in expressions}
        self.assertEqual(covered, set(TEMPLATES))

    @unittest.skipUnless(HAS_YAML, "PyYAML comes from the CI venv of the alert-rules step")
    def test_report_queries_use_only_known_series(self) -> None:
        metrics = load("alert_metrics_for_report", "scripts/ci/alert_metrics.py")
        _, recorded = metrics.rule_expressions(metrics.load_rule_documents())
        defined, _ = metrics.scan_macros(metrics.load_crate_sources())
        config = json.loads(metrics.EXPORTERS.read_text(encoding="utf-8"))
        used = {f"report:{name}": metrics.promql_metric_names(t.format(range="5m")) for name, t in TEMPLATES.items()}
        used["report:minutes"] = metrics.promql_metric_names(REPORT.MINUTE_SERIES)
        self.assertEqual(metrics.metric_errors(used, recorded, defined, config), [])


class ReportTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with FakePrometheus(answer) as fake:
            cls.report = REPORT.build_report(PROM.PrometheusClient(fake.url), "2026-11", WINDOWS)

    def test_maintenance_exclusion_follows_the_method(self) -> None:
        self.assertEqual(self.report["excluded_maintenance"], [
            {"start": "2026-11-10T02:00:00Z", "end": "2026-11-10T02:45:00Z"},
            {"start": "2026-11-20T03:00:00Z", "end": "2026-11-20T03:15:00Z"},  # 60 min a month
        ])
        outside_slot = MAINTENANCE.MaintenanceWindow(
            datetime(2026, 11, 3, 0, 30, tzinfo=timezone.utc), datetime(2026, 11, 3, 1, 20, tzinfo=timezone.utc),
            datetime(2026, 10, 30, tzinfo=timezone.utc), "x")
        start, end = REPORT.month_bounds("2026-11")
        self.assertEqual(MAINTENANCE.excluded_intervals([outside_slot], start, end),
                         [(datetime(2026, 11, 3, 1, tzinfo=timezone.utc), datetime(2026, 11, 3, 1, 20, tzinfo=timezone.utc))])

    def test_availability_counts_unevaluated_minutes_as_bad(self) -> None:
        a = self.report["availability"]
        self.assertEqual((a["minutes"], a["excluded_minutes"], a["unevaluated_minutes"], a["bad_minutes"]),
                         (43_140, 60, 50, 180))
        self.assertAlmostEqual(a["availability"], 1 - 180 / 43_140)
        self.assertTrue(a["met"])

    def test_latency_numerator_denominator_and_few_data_mark(self) -> None:
        lat = self.report["latency"]
        self.assertEqual((lat["windows"], lat["counted_windows"], lat["bad_windows"]), (8_628, 3_988, 21))
        self.assertEqual((lat["pooled_fast"], lat["pooled_good"]), (48_000, 50_000))
        self.assertTrue(lat["few_data"])
        self.assertTrue(lat["met"])

    def test_freshness_and_reports(self) -> None:
        fr, rep = self.report["freshness"], self.report["reports"]
        self.assertEqual((fr["windows"], fr["bad_windows"], fr["missing_windows"], fr["met"]), (8_628, 91, 0, False))
        short, long_, raw = (rep["classes"][name] for name in REPORT.REPORT_CLASSES)
        self.assertEqual((short["requests"], short["within_target"], short["met"]), (980, 940, True))
        self.assertEqual((long_["enough_data"], long_["met"]), (False, False))
        self.assertEqual((raw["requests"], raw["within_target"], raw["met"]), (400, 370, False))
        self.assertEqual((rep["queue_rejected"], rep["requests_and_rejected"], rep["queue_met"]), (20, 1_550, False))

    def test_degradation_windows_and_time(self) -> None:
        deg = self.report["degradation"]
        self.assertEqual([w["start"] for w in deg["windows"]], ["2026-11-05T10:00:30Z", "2026-11-12T23:50:00Z"])
        self.assertAlmostEqual(deg["seconds"], 3_600, delta=2 * REPORT.MINUTE)
        self.assertTrue(deg["durability_target_met"])

    def test_outages_over_15_minutes_include_minutes_without_samples(self) -> None:
        self.assertEqual(self.report["outages_over_15m"], [
            {"start": "2026-11-08T10:00:00Z", "end": "2026-11-08T10:20:00Z", "minutes": 20},
            {"start": "2026-11-15T05:00:00Z", "end": "2026-11-15T05:18:00Z", "minutes": 18},
        ])

    def test_text_marks_few_data_and_missing_promote_source(self) -> None:
        text = REPORT.render_text(self.report)
        self.assertIn("мало данных", text)
        self.assertIn("aggregates_long: в пределах цели 150 из 150; недостаточно данных", text)
        self.assertIn(f"Этапы promote: {REPORT.PROMOTE_SOURCE_MISSING}", text)

    def test_hour_exclusions_widen_and_merge(self) -> None:
        self.assertEqual(REPORT.aligned([(3_700.0, 3_900.0), (7_100.0, 7_300.0), (60.0, 120.0)], 3_600),
                         [(0, 10_800)])


if __name__ == "__main__":
    unittest.main()
