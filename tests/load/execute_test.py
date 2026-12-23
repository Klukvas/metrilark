"""`run --profile` and `setup` end to end without Docker: everything in `execute` and `setup` runs for real
except the seams that touch the machine (stand processes, docker/ps/sysctl/git output, /metrics, journal-pg,
ClickHouse, the environment probes, the k6 child, the stand's API). A NameError, a renamed argument or a moved
helper anywhere on the path fails here, not in a live run; each case asserts its exact exit code."""
from __future__ import annotations

import contextlib
import dataclasses
import importlib.util
import subprocess
import types
import io
import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


run = load("metrilark_load_run", HERE / "run.py")
guard = sys.modules["metrilark_load_guard"]
traffic = sys.modules["metrilark_load_traffic"]

SERVICES = {"STAND_INGEST_PORT": "18080", "STAND_INGEST_OPS_PORT": "18081", "STAND_WORKER_OPS_PORT": "18082",
            "STAND_API_PORT": "18083", "STAND_APP_HOST": "app.stand.test", "STAND_HTTPS_PORT": "18443",
            "STAND_PROJECT": "metrilark-test", "STAND_INGEST_REPLICAS": "1", "STAND_JOURNAL": "light"}
IMAGE = f"{guard.EXPECTED_K6}@sha256:{'0' * 64}"
stand_health = sys.modules["metrilark_load_stand_health"]
HEALTHY = stand_health.Probe(0.0, ())
DOCKER_GONE = ("docker engine refused: `docker version` failed (connection refused)",)
JOURNAL_OOM = stand_health.Probe(0.0, (), died=("journal_db: ingest /readyz says 'failed' and the host gets no "
                                                "answer; container journal-pg: running, OOMKilled True",),
                                 containers={"journal-pg": {"status": "running", "oom_killed": True,
                                                            "restart_count": 0, "restart_count_at_start": 0}})
# The fake k6 summary counts 10 requests and three samples span no 5-minute window: these criteria
# fail, every other one passes.
UNMET_WITH_THE_FAKE_SUMMARY = {"events: requests ≥ 99 % of offered", 'SLO latency per 5-min window (le="0.2")',
                               "SLO freshness per 5-min window"}


def metrics_text() -> str:
    return "\n".join([
        'ingest_events_total{result="accepted"} 100', "ingest_input_events_total 100",
        'ingest_ack_duration_seconds_bucket{le="0.2"} 100', "ingest_ack_duration_seconds_count 100",
        'ingest_responses_total{status="202",reason=""} 100',
        f"processing_processed_until_timestamp_seconds {time.time():.3f}", ""])


def command(argv: list[str], timeout: float = 60) -> str:
    """What the machine would print: ps, docker stats/ps/info/inspect, sysctl, git."""
    if argv[0] == "ps":
        return "102400 5.0"
    if argv[:2] == ["docker", "stats"]:
        return json.dumps({"Name": "metrilark-test-ingest-1", "MemUsage": "100MiB / 1GiB"})
    if argv[:2] == ["docker", "ps"]:
        return "metrilark-test-ingest-1"
    if argv[0] == "git" and "rev-parse" in argv:
        return "0" * 40
    return "1" if argv[0] != "git" else ""


def journal_sql(services: dict[str, str], query: str) -> str:
    if "clock_timestamp" in query:
        return f"{time.time():.6f}"
    if "count(DISTINCT" in query:
        return "0|0"
    return "1" if "n_live" in query else "0"


def targets() -> dict:
    organizations = [f"org_{index:026d}" for index in range(traffic.DEFAULT_ORGANIZATIONS)]
    weights = traffic.site_weights(traffic.DEFAULT_SITES, traffic.DEFAULT_ORGANIZATIONS, traffic.DEFAULT_TOP_RATE_EPS)
    owners = traffic.snake_owners(weights, traffic.DEFAULT_ORGANIZATIONS)
    sites = [{"index": index, "organization": organizations[owner], "domain": traffic.site_domain(index),
              "public_id": f"pub_{index}"} for index, owner in enumerate(owners)]
    return {"run": "abc", "organizations": organizations, "sites": sites, "abuse_organization": "org_abuse",
            "abuse_domain": "abuse.load.example", "abuse_public_id": "pub_abuse", "paid_at": 1.0, "admitted": True}


class Execute(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.state_dir = self.root / "state"
        run.targets_path(self.state_dir).parent.mkdir(parents=True)
        run.admission.save_private(run.targets_path(self.state_dir), targets())
        (self.state_dir / "services.env").write_text("".join(f"{key}={value}\n" for key, value in SERVICES.items()))
        self.launched: list[list[str]] = []
        self.signals: list[bool] = []
        self.ticks = 0
        self.k6_ticks = 2
        self.probes: list[tuple[str, ...]] = []  # one entry per probe, in order; empty → healthy
        self.journal_fails = False
        self.k6_exit, self.k6_summary = 0, True
        self.k6_state: dict | None = {"status": "exited", "oom_killed": False, "restart_count": 0}
        self.services = dict(SERVICES)
        self.wait_probes: list[tuple[str, float]] = []

    def k6(self, argv: list[str], log: Path, deadline_s: float, tick, tick_s: float) -> int:
        """The k6 child: writes its log and summary where the container would, and lets the sampler tick."""
        self.launched.append(argv)
        out = Path(next(value for value in argv if value.endswith(":/out")).rsplit(":", 1)[0])
        log.write_text("k6 ran\n")
        if self.k6_summary:
            (out / "summary.json").write_text(json.dumps({"metrics": {"accepted_requests": {
                "values": {"count": 10}, "thresholds": {"rate>=0.999": {"ok": True}}}}}))
        for _ in range(self.k6_ticks):
            self.ticks += 1
            tick()
        return self.k6_exit

    def probe(self, services: dict[str, str], baseline: dict):
        def once():
            entry = self.probes.pop(0) if self.probes else ()
            if isinstance(entry, stand_health.Probe):
                return dataclasses.replace(entry, at=time.time())
            return stand_health.Probe(time.time(), entry)
        return once

    def wait_probe(self, services: dict[str, str], run_dir: Path, seconds: float):
        probe = mock.Mock()
        probe.stop.side_effect = lambda sql=None: (
            sql and sql(run.wait_probe.terminate_sql("app")),
            run.wait_probe.analysis.summarize([], ["no samples"]))[1]
        self.wait_probes.append((run_dir.name, seconds))
        return probe

    def journal_sql(self, services: dict[str, str], query: str) -> str:
        if self.journal_fails and "count(*)" in query:
            raise subprocess.CalledProcessError(1, ["docker", "compose"], stderr="request returned Internal Server "
                                                                                 "Error for API route")
        return journal_sql(services, query)

    def execute(self, profile: str, keep_disk: bool = False) -> tuple[int, str]:
        seams = [
            mock.patch.object(run, "environment_probe", self.probe),
            mock.patch.object(run, "start_wait_probe", self.wait_probe),
            mock.patch.object(stand_health, "restart_baseline", lambda services: {"journal-pg": 0, "control-pg": None}),
            mock.patch.object(stand_health, "CONFIRM_EVERY_S", 0.0),
            mock.patch.object(run, "check_stand", lambda state_dir: (self.services, {"WORKER_PID": "1"})),
            mock.patch.object(run, "load_containers", lambda: []),
            mock.patch.object(run, "command", command),
            mock.patch.object(run, "role_pids", lambda state: {"INGEST": 11, "WORKER": 12, "API": 13}),
            mock.patch.object(run.peak, "lifetime_peak_mib", lambda pid: 100.0),
            mock.patch.object(run, "scrape", lambda port: guard.parse_metrics(metrics_text())),
            mock.patch.object(run, "journal_sql", self.journal_sql),
            mock.patch.object(run, "clickhouse_rows", lambda state_dir, organizations: 10**9),
            mock.patch.object(run, "hold_worker", lambda state, stop: self.signals.append(stop)),
            mock.patch.object(run.child, "run_with_deadline", self.k6),
            mock.patch.object(run, "k6_container", lambda name: self.k6_state),
            mock.patch.object(run, "CI_LOCK", self.root / "ci.lock"),
            *([] if keep_disk else [mock.patch.object(guard, "check_disk", lambda path: 100.0)]),
            mock.patch.dict(os.environ, {"METRILARK_K6_IMAGE": IMAGE}),
        ]
        output = io.StringIO()
        with contextlib.ExitStack() as stack, contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            for seam in seams:
                stack.enter_context(seam)
            code = run.main(["run", "--profile", profile, "--state-dir", str(self.state_dir),
                             "--out-root", str(self.root / "out")])
        return code, output.getvalue()

    def run_dir(self) -> Path:
        (directory,) = (self.root / "out").iterdir()
        return directory

    def verdict(self) -> dict:
        return json.loads((self.run_dir() / "verdict.json").read_text())

    def test_a_profile_runs_through_k6_launch_sampling_and_the_verdict(self) -> None:
        code, output = self.execute("baseline_40")
        self.assertEqual(code, 1, output)
        run_dir = self.run_dir()
        self.assertRegex(run_dir.name, r"^baseline_40--\d{8}T\d{6}Z-[0-9a-f]{4}$")
        for name in ("shape.json", "targets.json", "k6.log", "samples.jsonl", "summary.json",
                     "facts.json", "verdict.json", "verdict.md"):
            self.assertTrue((run_dir / name).exists(), name)
        (argv,) = self.launched
        container = argv[argv.index("--name") + 1]
        self.assertEqual(container, f"metrilark-load-{run_dir.name.split('--')[1].lower()}")
        self.assertIn(f"{run.CONTAINER_LABEL}={container}", argv)
        self.assertIn(IMAGE, argv)
        self.assertNotIn("--rm", argv, "the container must outlive k6 for docker inspect")
        self.assertEqual(argv[argv.index("--memory") + 1], run.K6_MEMORY)
        self.assertEqual(argv[argv.index("--memory-swap") + 1], run.K6_MEMORY)
        self.assertIn("INGEST_URLS=http://host.docker.internal:18080", argv)
        self.assertIn("LOGIN_URL=http://host.docker.internal:18083/api/auth/login", argv)
        facts = json.loads((run_dir / "facts.json").read_text())
        self.assertEqual((facts["k6_exit"], facts["samples"]), (0, 3))
        self.assertEqual(facts["rss_peak_mib"]["INGEST"], 100.0)
        self.assertIn("journal_rows", facts)
        self.assertEqual((facts["environment"]["commit"], facts["environment"]["stand_commit"]), ("0" * 40, None))
        self.assertIn("not visible", facts["environment"]["docker_vm_memory_note"])
        self.assertEqual(facts["database_restart_baseline"], {"journal-pg": 0, "control-pg": "unavailable"})
        self.assertEqual(self.wait_probes, [(run_dir.name, 600 + run.DEADLINE_MARGIN_SECONDS)])
        self.assertEqual(facts["journal_waits"]["missing"], ["no samples"])
        self.assertEqual(facts["host_load"]["stall_readings"], [], "no stall windows, nothing to pair")
        self.assertEqual(facts["environment"]["journal_resources"], "")
        shape = json.loads((run_dir / "shape.json").read_text())
        self.assertEqual(facts["shape_order"], {key: shape[key] for key in
                                                ("order_seed", "order_gap_share", "order_clustering")})
        verdict = self.verdict()
        self.assertEqual(verdict["status"], "FAIL")
        self.assertFalse(verdict["diagnostic"])
        self.assertEqual({check["name"] for check in verdict["checks"] if not check["passed"]},
                         UNMET_WITH_THE_FAKE_SUMMARY)
        self.assertFalse((self.root / "ci.lock").exists(), "the CI lock is released")
        self.assertIn(f"load baseline_40: FAIL → {run_dir}", output)

    def test_worker_replay_holds_and_resumes_the_worker_and_measures_the_drain(self) -> None:
        code, output = self.execute("worker_replay")
        self.assertEqual(code, 1, output)
        self.assertEqual(self.signals, [True, False])
        facts = json.loads((self.run_dir() / "facts.json").read_text())
        self.assertIn("drain_eps", facts)
        self.assertEqual(self.verdict()["status"], "FAIL")

    def test_docker_gone_during_k6_stops_it_and_the_run_is_invalid(self) -> None:
        self.k6_ticks = 50
        self.probes = [(), DOCKER_GONE, DOCKER_GONE, DOCKER_GONE]
        code, output = self.execute("baseline_40")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        self.assertEqual(self.ticks, 4, "k6 stopped at the third failed probe in a row, not at its end")
        verdict = self.verdict()
        self.assertEqual(verdict["status"], "INVALID")
        self.assertIn("docker version", verdict["reason"])
        self.assertEqual(verdict["measured_before"]["samples"], 1)
        self.assertEqual(len(verdict["evidence"]), 3)
        self.assertIn("INVALID", (self.run_dir() / "verdict.md").read_text())
        self.assertFalse((self.root / "ci.lock").exists(), "the CI lock is released")
        self.assertIn("load baseline_40: INVALID", output)

    def test_worker_replay_resumes_the_worker_when_the_environment_goes(self) -> None:
        self.k6_ticks = 50
        self.probes = [DOCKER_GONE] * 3
        code, output = self.execute("worker_replay")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        self.assertEqual(self.signals, [True, False])

    def test_a_failed_docker_step_after_k6_is_invalid_when_docker_is_confirmed_gone(self) -> None:
        self.journal_fails = True
        # Healthy through k6 (2 ticks + the closing one), then gone when the journal step fails.
        self.probes = [(), (), (), DOCKER_GONE, DOCKER_GONE, DOCKER_GONE]
        code, output = self.execute("baseline_40")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        verdict = self.verdict()
        self.assertIn("journal rows failed (CalledProcessError", verdict["reason"])
        self.assertEqual(verdict["measured_before"]["samples"], 3)
        self.assertNotIn("Traceback", output)

    def test_a_failed_docker_step_with_docker_answering_is_a_harness_error(self) -> None:
        self.journal_fails = True
        code, output = self.execute("baseline_40")
        self.assertEqual(code, 2, output)
        self.assertFalse((self.run_dir() / "verdict.json").exists(), "no verdict for a harness error")

    def test_a_database_that_died_under_load_stops_the_run_as_fail(self) -> None:
        self.k6_ticks = 50
        self.probes = [(), JOURNAL_OOM, JOURNAL_OOM, JOURNAL_OOM]
        code, output = self.execute("steady_500")
        self.assertEqual(code, 1, output)
        self.assertEqual(self.ticks, 4)
        verdict = self.verdict()
        self.assertEqual(verdict["status"], "FAIL")
        self.assertTrue(verdict["reason"].startswith("database died under load"))
        self.assertTrue(verdict["database_containers"]["journal-pg"]["oom_killed"])
        self.assertIn("load steady_500: FAIL, stopped early", output)

    def test_a_product_refusing_while_the_environment_answers_stays_fail(self) -> None:
        self.probes = [()] * 10
        code, _ = self.execute("baseline_40")
        self.assertEqual(code, 1)
        self.assertEqual(self.verdict()["status"], "FAIL")

    def test_an_oom_killed_generator_makes_the_run_invalid_not_fail(self) -> None:
        self.k6_exit, self.k6_summary = 137, False
        self.k6_state = {"status": "exited", "oom_killed": True, "restart_count": 0}
        code, output = self.execute("steady_500")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        verdict = self.verdict()
        self.assertEqual(verdict["status"], "INVALID")
        self.assertIn("load generator ran out of memory (docker inspect: OOMKilled)", verdict["reason"])
        self.assertIn("load generator died", verdict["meaning"])
        self.assertNotIn("checks", verdict, "no product verdict from a dead generator")
        facts = json.loads((self.run_dir() / "facts.json").read_text())
        self.assertIn("journal_rows", facts, "what reached the stand is still recorded")
        self.assertIn("load steady_500: INVALID", output)

    def test_a_sigkilled_generator_without_a_summary_is_invalid_even_when_inspect_saw_nothing(self) -> None:
        self.k6_exit, self.k6_summary, self.k6_state = 137, False, None
        code, output = self.execute("baseline_40")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        self.assertIn("exit 137 (SIGKILL) without a k6 summary", self.verdict()["reason"])

    def test_a_generator_failing_its_thresholds_stays_fail(self) -> None:
        self.k6_exit = 99
        code, output = self.execute("baseline_40")
        self.assertEqual(code, 1, output)
        self.assertEqual(self.verdict()["status"], "FAIL")

    def test_a_run_on_raised_journal_resources_exits_diagnostic_and_says_so(self) -> None:
        """No wrapper may take a diagnostic run for a result of the standard profile, pass or fail."""
        self.services = {**SERVICES, "STAND_JOURNAL_RESOURCES": "cpus=2,mem=2g"}
        code, output = self.execute("baseline_40")
        self.assertEqual(code, guard.DIAGNOSTIC_EXIT, output)
        self.assertNotIn(code, (0, 1, 2, 3, stand_health.EXIT_INVALID))
        verdict = self.verdict()
        self.assertEqual(verdict["status"], "FAIL")
        self.assertTrue(verdict["diagnostic"])
        self.assertIn(f"load baseline_40: FAIL (diagnostic: non-default stand) → {self.run_dir()}", output)

    def test_a_database_that_died_on_a_diagnostic_stand_exits_diagnostic(self) -> None:
        self.services = {**SERVICES, "STAND_JOURNAL_RESOURCES": "cpus=2,mem=2g"}
        self.k6_ticks = 50
        self.probes = [(), JOURNAL_OOM, JOURNAL_OOM, JOURNAL_OOM]
        code, output = self.execute("steady_500")
        self.assertEqual(code, guard.DIAGNOSTIC_EXIT, output)
        self.assertEqual(self.verdict()["status"], "FAIL")
        self.assertIn("load steady_500: FAIL (diagnostic: non-default stand), stopped early", output)

    def test_an_invalid_run_on_a_diagnostic_stand_stays_invalid(self) -> None:
        self.services = {**SERVICES, "STAND_JOURNAL_RESOURCES": "cpus=2,mem=2g"}
        self.k6_ticks = 50
        self.probes = [(), DOCKER_GONE, DOCKER_GONE, DOCKER_GONE]
        code, output = self.execute("baseline_40")
        self.assertEqual(code, stand_health.EXIT_INVALID, output)
        self.assertEqual(self.verdict()["status"], "INVALID")
        self.assertIn("load baseline_40: INVALID (diagnostic: non-default stand), stopped early", output)

    def test_a_refusal_before_the_start_exits_3_without_a_run_directory(self) -> None:
        def refuse(path: Path) -> float:
            raise guard.Refused("only 1.0 GiB free")

        with mock.patch.object(guard, "check_disk", refuse):
            code, output = self.execute("baseline_40", keep_disk=True)
        self.assertEqual(code, 3, output)
        self.assertIn("refused: only 1.0 GiB free", output)
        self.assertEqual(list((self.root / "out").iterdir()), [], "no run directory")
        self.assertEqual(self.launched, [])


class FakeStandApi:
    """The stand's API as setup meets it: registration by letter, organizations, projects, the fake checkout."""
    server: dict = {}

    def __init__(self, processes, host: str, port: int) -> None:
        self.status, self.retry_after, self.cookie, self.user = 0, None, "", None

    def call(self, method: str, path: str, expected: int, body=None, extra=None):
        status, payload = self.answer(method, path, body or {})
        self.status = status
        if status != expected:
            raise RuntimeError(f"{method} {path}: HTTP {status}, expected {expected}")
        return payload

    def answer(self, method: str, path: str, body: dict):
        server, parts = self.server, path.split("/")
        if path == "/api/auth/register":
            server["letters"][body["email"]] = f"token-{body['email']}"
            return 202, None
        if path == "/api/auth/register/confirm":
            self.user, self.cookie = body["token"].removeprefix("token-"), "session"
            return 200, {}
        if path == "/api/v1/orgs" and method == "GET":
            return 200, {"items": [{"id": org, "name": entry["name"]} for org, entry in server["orgs"].items()
                                   if entry["owner"] == self.user]}
        if path == "/api/v1/orgs":
            organization = f"org_{len(server['orgs'])}"
            server["orgs"][organization] = {"owner": self.user, "name": body["name"]}
            return 201, {"id": organization}
        if path.endswith("/projects"):
            server["events"].append(("project", parts[4]))
            return 201, {"id": f"prj_{len(server['events'])}"}
        if path.endswith("/environments"):
            return 200, {"public_id": f"pub_{parts[6]}"}
        if path.endswith("/subscription/checkout"):
            server["checkouts"].append(parts[4])
            return 201, {"url": f"https://127.0.0.1/checkout/{parts[4]}"}
        if path.endswith("/subscription"):
            if parts[4] in server["checkouts"] and ("pay", parts[4]) not in server["events"]:
                server["events"].append(("pay", parts[4]))
            active = parts[4] in server["checkouts"]
            return 200, {"state": "active" if active else "none", "plan_id": run.PAID_PLAN}
        raise AssertionError(path)


class Setup(unittest.TestCase):
    """`setup` through create_targets, setup_orgs and the admission wait, with the stand's API faked."""

    def test_setup_creates_every_target_on_the_customer_path_and_waits_for_admission(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        state_dir = Path(folder.name)
        FakeStandApi.server = {"letters": {}, "orgs": {}, "events": [], "checkouts": []}
        posted: list[str] = []
        bootstrap = types.SimpleNamespace(
            StandApi=FakeStandApi, wait_for_token=lambda mailpit, email: FakeStandApi.server["letters"][email],
            type_id=lambda payload, prefix: payload["id"],
            production_public_id=lambda environments: environments["public_id"])
        billing = types.SimpleNamespace(
            checkout_page_path=lambda url, origin: url,
            Stand=lambda services, stand, processes: types.SimpleNamespace(
                press_pay=lambda path: 200, post_event=lambda public_id: posted.append(public_id) or (202, b"")))
        stand = types.SimpleNamespace(fake_page_origin=lambda services: "https://127.0.0.1")
        portfolio = types.SimpleNamespace(stand_values=lambda state: {"METRILARK_LIVE_BASE_URL": "https://127.0.0.1:18443"})
        services = {**SERVICES, "STAND_MAILPIT_PORT": "18025"}
        output = io.StringIO()
        with mock.patch.object(run, "check_stand", lambda path: (services, {})), \
                mock.patch.object(run, "stand_modules", lambda: (stand, object(), bootstrap, portfolio)), \
                mock.patch.object(run, "billing_module", lambda: billing), \
                mock.patch.object(run, "scrape", lambda port: guard.parse_metrics(metrics_text())), \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            code = run.main(["setup", "--state-dir", str(state_dir)])
        self.assertEqual(code, 0, output.getvalue())
        targets = json.loads(run.targets_path(state_dir).read_text())
        self.assertTrue(targets["admitted"])
        self.assertEqual(len(targets["organizations"]), traffic.DEFAULT_ORGANIZATIONS)
        self.assertEqual(len(targets["sites"]), traffic.DEFAULT_SITES)
        self.assertEqual(posted, run.target_public_ids(targets), "every site and the abuse one admitted")
        events = FakeStandApi.server["events"]
        for organization in targets["organizations"]:
            mine = [kind for kind, target in events if target == organization]
            self.assertEqual(mine[-1], "pay", organization)
            self.assertNotIn("pay", mine[:-1], f"{organization}: its projects before the payment")
        self.assertNotIn(targets["abuse_organization"], FakeStandApi.server["checkouts"], "the abuse one stays trial")
        self.assertEqual(run.progress_path(state_dir).stat().st_mode & 0o777, 0o600)
        self.assertNotIn("password", run.targets_path(state_dir).read_text())


if __name__ == "__main__":
    unittest.main()
