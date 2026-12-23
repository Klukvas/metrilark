"""Offline tests of the generator's VU cap, its verdict lines and its memory peak."""
from __future__ import annotations

import importlib.util
import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


generator = load("metrilark_load_generator", HERE / "generator.py")
guard = load("metrilark_load_guard", HERE / "guard.py")
PROFILES = guard.load_profiles(HERE / "profiles.json")["profiles"]

# (pre-allocated, max) per scenario: pinned so a change of the constants or the formula is seen here.
EXPECTED = {
    "baseline_40": {"events": (12, 74)},
    "steady_500": {"events": (35, 341)},
    "above_ceiling": {"events": (50, 341)},
    "worker_replay": {"events": (35, 341)},
    "login_abuse_1000": {"login": (60, 303), "events": (12, 37)},
    "abuse_5000": {"abuse": (260, 327), "events": (12, 13)},
}


def vus(plan: dict) -> dict[str, tuple[int, int]]:
    return {name: (entry["pre_allocated_vus"], entry["max_vus"]) for name, entry in plan["scenarios"].items()}


class Cap(unittest.TestCase):
    def test_the_cap_fits_the_memory_limit(self) -> None:
        self.assertEqual(generator.vu_cap(), 341)
        self.assertLessEqual(generator.vu_cap() * generator.VU_BUDGET_MIB + generator.K6_BASE_MIB,
                             generator.K6_MEMORY_MIB)
        self.assertEqual(generator.K6_MEMORY, f"{generator.K6_MEMORY_MIB}m")

    def test_every_profile_gets_its_pinned_vus(self) -> None:
        self.assertEqual(set(EXPECTED), set(PROFILES))
        for name, profile in PROFILES.items():
            plan = generator.vu_plan(profile)
            self.assertEqual(vus(plan), EXPECTED[name], name)
            self.assertLessEqual(sum(high for _, high in vus(plan).values()), plan["cap"], name)
            self.assertTrue(all(low <= high for low, high in vus(plan).values()), name)
            self.assertEqual(plan["capped"], name != "baseline_40", name)

    def test_the_offered_rate_is_left_alone(self) -> None:
        before = repr(PROFILES["abuse_5000"])
        generator.vu_plan(PROFILES["abuse_5000"])
        self.assertEqual(repr(PROFILES["abuse_5000"]), before)

    def test_a_rate_whose_concurrency_is_above_the_cap_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            generator.vu_plan({"scenarios": {"x": {"kind": "events", "rate": 10_000, "duration_s": 60}}})

    def test_k6_gets_the_plan_and_lib_js_computes_no_vus(self) -> None:
        argv = generator.k6_command("c", "i", 1, "steady_500", "ingest", Path("/r"), [], ("u", "o"), [],
                                    generator.vu_plan(PROFILES["steady_500"]))
        self.assertIn('VU_PLAN={"events":[35,341]}', argv)
        lib = (HERE / "k6/lib.js").read_text()
        self.assertIn('JSON.parse(required("VU_PLAN"))', lib)
        self.assertIsNone(re.search(r"(preAllocatedVUs|maxVUs)\s*:\s*Math", lib))


class Verdict(unittest.TestCase):
    def facts(self, dropped: float, peak: float | None = 700.0) -> dict:
        profile = PROFILES["abuse_5000"]
        return {"generator_vus": generator.vu_plan(profile), "generator_memory_peak_mib": peak,
                "summary": {"metrics": {"dropped_iterations": {"values": {"count": dropped}}}}}

    def checks(self, facts: dict) -> dict:
        profile = PROFILES["abuse_5000"]
        return {check.name: check for check in
                guard.rate_checks(profile, facts["summary"], facts["generator_vus"]) + guard.generator_checks(facts)}

    def test_the_cap_and_the_peak_are_informational_lines(self) -> None:
        checks = self.checks(self.facts(0))
        capped = checks["generator capped at 341 VUs (informational)"]
        self.assertTrue(capped.passed)
        self.assertIn("abuse: pre-allocated 260, max 327 (uncapped 3050)", capped.detail)
        peak = checks["generator memory peak (informational)"]
        self.assertTrue(peak.passed)
        self.assertIn("700 MiB", peak.detail)
        self.assertNotIn("generator-limited", checks["k6 dropped_iterations = 0"].detail)

    def test_a_shortfall_under_the_cap_reads_as_the_generators_fail(self) -> None:
        dropped = self.checks(self.facts(12))["k6 dropped_iterations = 0"]
        self.assertFalse(dropped.passed)
        self.assertIn("generator-limited: capped at 341 VUs", dropped.detail)

    def test_missing_records_say_so(self) -> None:
        checks = {check.name: check for check in guard.generator_checks({})}
        self.assertEqual(checks["generator VUs (informational)"].detail, "not recorded")
        self.assertEqual(checks["generator memory peak (informational)"].detail, "not sampled")


class MemoryPeak(unittest.TestCase):
    def test_the_peak_of_the_named_container_over_the_run(self) -> None:
        rows = [{"generator": [{"Name": "k6-run", "MemUsage": "512MiB / 1.5GiB"}],
                 "containers": [{"Name": "k6-run", "MemUsage": "3GiB / 10GiB"}]},
                {"generator": [{"Name": "k6-run", "MemUsage": "1.25GiB / 1.5GiB"}]},
                {"generator": [{"Name": "k6-run", "MemUsage": "--"}]}, {"missing": ["generator_stats"]}]
        self.assertEqual(generator.memory_peak_mib(rows, "k6-run"), 1280.0)
        self.assertIsNone(generator.memory_peak_mib(rows, "other"))

    def test_units(self) -> None:
        self.assertEqual(generator.memory_mib("2048KiB / 1GiB"), 2.0)
        self.assertEqual(generator.memory_mib("1.5GB / 2GB"), 1536.0)
        self.assertIsNone(generator.memory_mib(""))


if __name__ == "__main__":
    unittest.main()
