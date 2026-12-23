"""Offline check of tests/load/profiles.json against the documents that set its numbers.

k6 is not installed offline, so instead of `k6 inspect` this validates the
profile schema, the runs table of docs/reviews/performance.md, the SLO and RSS
figures of the operations and capacity documents, ADR-0009/ADR-0003 rates and
that each scenario kind has an exported function in its k6 script.
"""
from __future__ import annotations

import importlib.util
import json
import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


guard = load("metrilark_load_guard", HERE / "guard.py")
traffic = load("metrilark_load_traffic", HERE / "traffic.py")
DOCUMENT = guard.load_profiles(HERE / "profiles.json")
PROFILES = DOCUMENT["profiles"]
TABLE_ROW = re.compile(r"^\| `([a-z0-9_]+)` \| ([^|]+) \| ([^|]+) \|")


def peak(profile: dict) -> float:
    return max(guard.scenario_peak(spec) for spec in profile["scenarios"].values())


def docs_table() -> dict[str, tuple[float, float]]:
    rows = {}
    for line in (ROOT / "docs/reviews/performance.md").read_text().splitlines():
        match = TABLE_ROW.match(line)
        if match:
            rates = [float(number) for number in re.findall(r"\d+", match[2])]
            minutes = re.search(r"(\d+) мин", match[3])
            rows[match[1]] = (max(rates), float(minutes[1]) if minutes else -1.0)
    return rows


class Schema(unittest.TestCase):
    def test_every_profile_validates(self) -> None:
        self.assertEqual(set(PROFILES), {"baseline_40", "steady_500", "above_ceiling", "abuse_5000",
                                         "login_abuse_1000", "worker_replay"})

    def test_a_broken_profile_is_rejected(self) -> None:
        broken = json.loads(json.dumps(PROFILES["steady_500"]))
        broken["thresholds"] = {}
        with self.assertRaises(ValueError):
            guard.validate_profile("x", broken, DOCUMENT["rss_budget_mib"])
        broken = json.loads(json.dumps(PROFILES["steady_500"]))
        broken["duration_s"] = 60
        with self.assertRaises(ValueError):
            guard.validate_profile("x", broken, DOCUMENT["rss_budget_mib"])
        broken = json.loads(json.dumps(PROFILES["login_abuse_1000"]))
        broken["scenarios"]["abuse"] = {"kind": "abuse", "rate": 1, "duration_s": 600}
        with self.assertRaises(ValueError):
            guard.validate_profile("x", broken, DOCUMENT["rss_budget_mib"])

    def test_every_profile_has_tagged_thresholds_and_runner_criteria(self) -> None:
        for name, profile in PROFILES.items():
            self.assertIn("unexpected_status", profile["thresholds"], name)
            latency = profile["thresholds"].get("http_req_duration{scenario:events,expected_response:true}")
            self.assertEqual(latency, [f"p(95)<{DOCUMENT['slo']['ingest_ack_p95_ms']}"], name)
            ingest_peak = sum(guard.scenario_peak(spec) for spec in profile["scenarios"].values()
                              if spec["kind"] in ("events", "abuse"))
            # docs/operations/README.md judges ACK windows up to 500 EPS of input; above it they are excluded.
            self.assertEqual(bool(profile["runner"].get("slo_windows")), ingest_peak <= 500, name)

    def test_generator_cpus_leave_the_vm_to_the_stand(self) -> None:
        cpus = {name: profile["k6_cpus"] for name, profile in PROFILES.items()}
        self.assertEqual(cpus.pop("abuse_5000"), 3)
        self.assertEqual(set(cpus.values()), {1})

    def test_every_profile_says_what_it_proves(self) -> None:
        for name, profile in PROFILES.items():
            self.assertTrue(profile["proves"] and profile["does_not_prove"], name)
        broken = json.loads(json.dumps(PROFILES["steady_500"]))
        broken["k6_cpus"] = 4
        with self.assertRaises(ValueError):
            guard.validate_profile("x", broken, DOCUMENT["rss_budget_mib"])

    def test_ceiling_window_starts_after_the_burst_is_spent(self) -> None:
        runner = PROFILES["above_ceiling"]["runner"]
        stages = PROFILES["above_ceiling"]["scenarios"]["events"]["stages"]
        ceiling = DOCUMENT["global_ceiling_eps"]
        # The offered rate first exceeds the ceiling during the second stage; the bucket's
        # 660-token burst then drains at (800 - 660) EPS ≈ 4.7 s. The windows start later.
        over_from = stages[0][0] + stages[1][0] * (ceiling - stages[0][1]) / (stages[1][1] - stages[0][1])
        self.assertGreater(runner["ceiling_settle_s"], over_from + ceiling / (stages[-1][1] - ceiling))
        self.assertGreaterEqual(runner["ceiling_window_s"], 60)
        self.assertEqual(runner["ceiling_floor"], 0.95)


class DocumentNumbers(unittest.TestCase):
    def test_runs_table_matches_the_profiles(self) -> None:
        table = docs_table()
        self.assertEqual(set(table), set(PROFILES))
        for name, profile in PROFILES.items():
            self.assertEqual(table[name], (peak(profile), profile["duration_s"] / 60), name)

    def test_slo_matches_operations(self) -> None:
        text = (ROOT / "docs/operations/README.md").read_text()
        self.assertIn(f"p95 ≤ {DOCUMENT['slo']['ingest_ack_p95_ms']} мс серверной обработки до 500 EPS", text)
        self.assertIn(f"p95 ≤ {DOCUMENT['slo']['freshness_p95_s']} с от `accepted_at`", text)

    def test_rss_budgets_match_capacity(self) -> None:
        text = (ROOT / "docs/architecture/capacity.md").read_text()
        for role, label in (("INGEST", "ingestion"), ("WORKER", "worker"), ("API", "API (control и query)")):
            self.assertIn(f"| {label} | **{DOCUMENT['rss_budget_mib'][role]} МиБ** |", text)

    def test_adr_rates(self) -> None:
        adr9 = (ROOT / "docs/adr/0009-tech-stack-hosting.md").read_text()
        self.assertIn("40 EPS; целевой 500 EPS × 30 мин", adr9)
        self.assertIn("abuse 5000 rps × 10 мин", adr9)
        self.assertEqual((peak(PROFILES["baseline_40"]), PROFILES["baseline_40"]["duration_s"]), (40, 600))
        self.assertEqual((peak(PROFILES["steady_500"]), PROFILES["steady_500"]["duration_s"]), (500, 1800))
        self.assertEqual(guard.scenario_peak(PROFILES["abuse_5000"]["scenarios"]["abuse"]), 5000)
        self.assertEqual(PROFILES["abuse_5000"]["duration_s"], 600)
        adr3 = (ROOT / "docs/adr/0003-dashboard-auth-sessions.md").read_text()
        self.assertIn("k6 login-abuse 1000 запросов/с — RSS API меньше 384 МиБ", adr3)
        self.assertEqual(guard.scenario_peak(PROFILES["login_abuse_1000"]["scenarios"]["login"]), 1000)

    def test_the_ceiling_profile_crosses_the_service_ceiling_and_the_target_does_not(self) -> None:
        ceiling = DOCUMENT["global_ceiling_eps"]
        self.assertEqual(ceiling, round(600 * 1.1))  # crates/ingestion/src/admission/nominal.rs SCALE
        self.assertGreater(peak(PROFILES["above_ceiling"]), ceiling)
        self.assertLess(peak(PROFILES["steady_500"]), ceiling)
        self.assertEqual(peak(PROFILES["above_ceiling"]), traffic.DEFAULT_TOP_RATE_EPS)

    def test_replay_holds_the_worker_for_the_whole_backlog(self) -> None:
        replay = PROFILES["worker_replay"]
        self.assertEqual(replay["runner"]["hold_worker_s"], replay["duration_s"])
        self.assertEqual(replay["runner"]["drain_eps_min"], 2000)


class Scripts(unittest.TestCase):
    def test_each_scenario_kind_has_an_exported_function(self) -> None:
        for name, profile in PROFILES.items():
            script = (HERE / "k6" / f"{profile['script']}.js").read_text()
            for spec in profile["scenarios"].values():
                self.assertRegex(script, rf"export function {spec['kind']}\(", name)

    def test_the_shape_is_built_once_and_shared_by_every_vu(self) -> None:
        """k6 runs init code once per VU: a per-VU copy of the shape ate the Docker VM (steady_500, 2026-12-22)."""
        library = (HERE / "k6/lib.js").read_text()
        self.assertEqual(library.count('open(required("SHAPE"))'), 2)
        self.assertEqual(library.count("new SharedArray("), 2)
        for script in ("ingest", "login"):
            text = (HERE / "k6" / f"{script}.js").read_text()
            with self.subTest(script=script):
                self.assertNotIn("SHAPE", text.replace("sharedShape", ""))
                self.assertNotIn("flatten(", text)
                self.assertIn("sharedShape(TARGETS)", text)

    def test_abuse_prefixes_are_outside_the_shape(self) -> None:
        script = (HERE / "k6/ingest.js").read_text()
        prefixes = [int(n) for n in re.search(r"ABUSE_PREFIXES = \[([0-9, ]+)\]", script)[1].split(",")]
        self.assertTrue(all(traffic.BENCHMARK_PREFIXES <= prefix < 512 for prefix in prefixes))

    def test_sdk_version_matches_the_browser_sdk(self) -> None:
        version = re.search(r"VERSION = '([^']+)'", (ROOT / "sdk/browser/src/queue.ts").read_text())[1]
        self.assertIn(f'"browser/{version}"', (HERE / "k6/lib.js").read_text())


if __name__ == "__main__":
    unittest.main()
