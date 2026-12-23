"""Offline tests of the drill setup: a run refuses an unadmitted target, and a setup continues an
interrupted one instead of creating another organization (the wait itself: tests/load/admission_test.py)."""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import types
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


setup_target = load("metrilark_chaos_setup_target", HERE / "setup_target.py")
SETUP_ORGS = load("metrilark_load_setup_orgs", HERE.parent / "load/setup_orgs.py")
admission = setup_target.admission


class Refused(RuntimeError):
    pass


PENDING = {"organization": "org_1", "project": "prj_1", "public_id": "pub_1", "domain": "chaos.example",
           "backend_key": "warm", "paid_at": 1_797_825_165.0, "admitted": False}


class Rerun(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.state_dir = Path(self.folder.name)
        self.path = setup_target.target_path(self.state_dir)
        self.path.parent.mkdir()

    def pending(self):
        return admission.pending(self.path, setup_target.TARGET_FIELDS, Refused)

    def test_no_file_means_a_new_organization(self) -> None:
        self.assertIsNone(self.pending())

    def test_an_unfinished_target_is_reused(self) -> None:
        admission.save_private(self.path, PENDING)
        self.assertEqual(self.pending(), PENDING)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)

    def test_a_finished_target_refuses(self) -> None:
        admission.save_private(self.path, {**PENDING, "admitted": True})
        with self.assertRaisesRegex(Refused, "already has its target"):
            self.pending()

    def test_an_unfinished_target_without_its_key_refuses(self) -> None:
        admission.save_private(self.path, {**PENDING, "backend_key": ""})
        with self.assertRaisesRegex(Refused, "remove it and run setup again"):
            self.pending()

    def test_a_run_refuses_an_unadmitted_target_and_says_to_rerun_setup(self) -> None:
        admission.save_private(self.path, PENDING)
        with self.assertRaisesRegex(Refused, "run python3 -I tests/chaos/run.py setup .* again"):
            setup_target.read_target(self.state_dir, Refused)

    def test_a_target_of_the_older_setup_counts_as_admitted(self) -> None:
        older = {key: value for key, value in PENDING.items() if key not in ("paid_at", "admitted")}
        self.path.write_text(json.dumps(older))
        self.assertEqual(setup_target.read_target(self.state_dir, Refused)["public_id"], "pub_1")

    def test_a_json_non_object_refuses_a_run_with_its_path(self) -> None:
        self.path.write_text('"pub_1"\n')
        with self.assertRaisesRegex(Refused, "target.json holds a JSON str, not an object"):
            setup_target.read_target(self.state_dir, Refused)


class CustomerOrder(unittest.TestCase):
    """The drills' organization gets its project before the payment, as a customer's does, and every
    creation goes through the load setup's pacer (its Retry-After waits, its budget)."""

    def create(self, refusals: dict[str, list[int]]) -> tuple[list[str], list[float], dict]:
        calls: list[str] = []
        slept: list[float] = []

        class Api:
            def __init__(self, *args) -> None:
                self.status, self.retry_after = 0, None

            def call(self, method, path, expected, body=None, extra=None):
                calls.append(f"{method} {path}")
                if refusals.get(path):
                    self.status, self.retry_after = 429, str(refusals[path].pop(0))
                    raise RuntimeError(f"{method} {path}: HTTP 429")
                self.status, self.retry_after = expected, None
                if path == "/api/v1/orgs":
                    return {"id": "org_1"}
                if path.endswith("/projects"):
                    return {"id": "prj_1"}
                if path.endswith("/keys"):
                    return {"secret": "warm"}
                return {}

        class LoadRun:
            setup_orgs = types.SimpleNamespace(
                Pacer=lambda say: SETUP_ORGS.Pacer(say=say, clock=lambda: 1_000.0, sleep=slept.append))

            @staticmethod
            def paid_upgrade(api, pacer, services, stand, processes, organization):
                calls.append(f"pay {organization} with {type(pacer).__name__}")

        with tempfile.TemporaryDirectory() as folder:
            password = Path(folder) / "password"
            password.write_text("test-password")
            values = {"METRILARK_LIVE_DEMO_PASSWORD_FILE": str(password), "METRILARK_LIVE_DEMO_EMAIL": "demo@example.test"}
            modules = {
                "bootstrap": types.SimpleNamespace(StandApi=Api, type_id=lambda payload, prefix: payload["id"],
                                                   production_public_id=lambda environments: "pub_1"),
                "portfolio": types.SimpleNamespace(stand_values=lambda state_dir: values),
                "processes": object(), "services": object()}
            stand_module = types.SimpleNamespace(dev=modules.__getitem__, load_run=lambda: LoadRun)
            stand = types.SimpleNamespace(services={"STAND_APP_HOST": "app", "STAND_HTTPS_PORT": "1"},
                                          state_dir=Path(folder))
            target = setup_target.create_target(stand, stand_module)
        return calls, slept, target

    def test_project_comes_before_the_payment_and_the_key_after(self) -> None:
        calls, slept, target = self.create({})
        self.assertEqual(calls, ["POST /api/auth/login", "POST /api/v1/orgs", "POST /api/v1/orgs/org_1/projects",
                                 "GET /api/v1/orgs/org_1/projects/prj_1/environments", "pay org_1 with Pacer",
                                 "POST /api/auth/reauth", "POST /api/v1/orgs/org_1/projects/prj_1/keys"])
        self.assertEqual(slept, [])
        self.assertEqual((target["public_id"], target["admitted"]), ("pub_1", False))

    def test_a_429_on_the_organization_or_project_is_waited_out_for_its_retry_after(self) -> None:
        calls, slept, _ = self.create({"/api/v1/orgs": [30], "/api/v1/orgs/org_1/projects": [5]})
        self.assertEqual(calls.count("POST /api/v1/orgs"), 2)
        self.assertEqual(calls.count("POST /api/v1/orgs/org_1/projects"), 2)
        self.assertEqual(slept, [30, 5])

    def test_the_daily_organization_limit_stops_with_when_to_rerun(self) -> None:
        with self.assertRaisesRegex(RuntimeError, r"drill organization: HTTP 429, Retry-After 86400 s .* again after"):
            self.create({"/api/v1/orgs": [86_400]})


if __name__ == "__main__":
    unittest.main()
