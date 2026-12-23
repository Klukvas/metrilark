"""Offline tests of the runner's cold key and store readings: a fresh key per run, sent only while the fault holds."""
from __future__ import annotations

import importlib.util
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


runner = load("metrilark_chaos_run", HERE / "run.py")
TARGET = {"organization": "org_1", "project": "prj_1", "public_id": "pub_1", "domain": "chaos.example",
          "backend_key": "warm-secret"}
COLD = {"traffic": {"direct_eps": 4, "backend_cold_eps": 1},
        "fault": {"action": "pause_container", "target": "control-pg", "duration_s": 90}}


class FakeApi:
    def __init__(self) -> None:
        self.calls: list[tuple] = []

    def call(self, method: str, path: str, status: int, payload: dict | None = None) -> dict:
        self.calls.append((method, path, status, payload))
        return {"key": {}, "secret": "mlk_prod_sk_fresh"} if path.endswith("/keys") else {}


class FakeTraffic:
    def __init__(self, log: list) -> None:
        self.log = log

    def release(self, path: str, cold_key: str | None = None) -> None:
        self.log.append(("release", path, cold_key))

    def halt(self, path: str) -> None:
        self.log.append(("halt", path))


class FakeSession:
    def __init__(self, log: list, fail: bool = False) -> None:
        self.log, self.fail = log, fail

    def midway(self) -> None:
        self.log.append(("midway",))
        if self.fail:
            raise RuntimeError("cold start failed")


class FreshColdKey(unittest.TestCase):
    def test_each_run_issues_its_own_key_after_a_step_up(self) -> None:
        api, timeline = FakeApi(), {}
        secret = runner.fresh_cold_key(COLD, None, TARGET, timeline, sign_in=lambda: (api, "pw"))
        self.assertEqual(secret, "mlk_prod_sk_fresh")
        self.assertEqual(api.calls[0], ("POST", "/api/auth/reauth", 200, {"password": "pw"}))
        method, path, status, payload = api.calls[1]
        self.assertEqual((method, path, status), ("POST", "/api/v1/orgs/org_1/projects/prj_1/keys", 201))
        self.assertEqual(payload["environment"], "production")
        self.assertRegex(payload["name"], r"^chaos cold [0-9a-f]{6}$")
        self.assertEqual(len(api.calls), 2)
        self.assertIn("cold_key_issued", timeline)

    def test_two_runs_never_share_a_key_name(self) -> None:
        names = set()
        for _ in range(2):
            api = FakeApi()
            runner.fresh_cold_key(COLD, None, TARGET, {}, sign_in=lambda: (api, "pw"))
            names.add(api.calls[1][3]["name"])
        self.assertEqual(len(names), 2)

    def test_no_cold_path_issues_nothing(self) -> None:
        def refuse() -> tuple:
            raise AssertionError("must not sign in")

        scenario = {"traffic": {"direct_eps": 4}, "fault": COLD["fault"]}
        self.assertIsNone(runner.fresh_cold_key(scenario, None, TARGET, {}, sign_in=refuse))

    def test_setup_no_longer_needs_a_cold_key(self) -> None:
        self.assertNotIn("cold_key", runner.setup_target.TARGET_FIELDS)


class ColdPathInsideTheFault(unittest.TestCase):
    def test_the_key_is_released_inside_the_fault_and_halted_before_the_undo(self) -> None:
        log: list = []
        runner.hold_fault(FakeSession(log), COLD, FakeTraffic(log), "mlk_prod_sk_fresh",
                          wait=lambda seconds: log.append(("wait", seconds)))
        self.assertEqual(log, [("release", "backend_cold", "mlk_prod_sk_fresh"), ("wait", 90),
                               ("halt", "backend_cold")])

    def test_the_cold_path_halts_even_when_the_middle_step_fails(self) -> None:
        log: list = []
        scenario = {"traffic": COLD["traffic"], "fault": {**COLD["fault"], "restart_after_s": 20}}
        with self.assertRaises(RuntimeError):
            runner.hold_fault(FakeSession(log, fail=True), scenario, FakeTraffic(log), "k",
                              wait=lambda seconds: log.append(("wait", seconds)))
        self.assertEqual(log[-1], ("halt", "backend_cold"))
        self.assertEqual(log[:3], [("release", "backend_cold", "k"), ("wait", 20), ("midway",)])


class Readings(unittest.TestCase):
    def test_only_the_last_reading_of_a_name_is_kept(self) -> None:
        missing: list[str] = ["journal: OSError"]

        def fail() -> None:
            raise RuntimeError("down")

        for _ in range(3):
            runner.reading("clickhouse drain", fail, missing)
        self.assertEqual(missing, ["journal: OSError", "clickhouse drain: RuntimeError"])
        self.assertEqual(runner.reading("clickhouse drain", lambda: 7, missing), 7)
        self.assertEqual(missing, ["journal: OSError"])


class BuildFacts(unittest.TestCase):
    def test_the_harness_commit_is_recorded_and_the_stand_commit_stays_empty(self) -> None:
        answers = {"rev-parse": "a" * 40, "status": " M tests/chaos/run.py"}
        facts = runner.build_facts(lambda argv: answers[argv[0]])
        self.assertEqual(facts, {"harness_commit": "a" * 40, "harness_dirty": True, "stand_commit": None})

    def test_a_failing_git_leaves_the_fact_empty(self) -> None:
        self.assertEqual(runner.build_facts(lambda argv: ""),
                         {"harness_commit": None, "harness_dirty": False, "stand_commit": None})

    def test_the_real_checkout_gives_a_full_commit(self) -> None:
        self.assertRegex(runner.build_facts()["harness_commit"] or "", r"^[0-9a-f]{40}$")


if __name__ == "__main__":
    unittest.main()
