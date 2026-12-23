"""Offline tests of the load runner: target refusal, the CI lock, metrics and the verdict."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import types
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


guard = load("metrilark_load_guard", HERE / "guard.py")
run = load("metrilark_load_run", HERE / "run.py")


class SetupTargets(unittest.TestCase):
    """targets.json is written before the admission wait; `run` uses only an admitted one."""

    TARGETS = {"run": "abc", "organizations": ["org_1"], "abuse_organization": "org_2",
               "abuse_domain": "abuse.load.example", "abuse_public_id": "pub_abuse",
               "sites": [{"index": 0, "organization": "org_1", "domain": "d", "public_id": "pub_0"}],
               "paid_at": 1.0}

    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.state_dir = Path(self.folder.name)
        run.targets_path(self.state_dir).parent.mkdir()

    def test_no_targets_tells_to_run_setup(self) -> None:
        with self.assertRaisesRegex(guard.Refused, "run python3 -I tests/load/run.py setup"):
            run.read_targets(self.state_dir)

    def test_an_unadmitted_target_refuses_and_says_to_rerun_setup(self) -> None:
        run.admission.save_private(run.targets_path(self.state_dir), {**self.TARGETS, "admitted": False})
        with self.assertRaisesRegex(guard.Refused, "setup --state-dir .* again"):
            run.read_targets(self.state_dir)

    def test_an_admitted_target_and_one_of_the_older_setup_are_used(self) -> None:
        path = run.targets_path(self.state_dir)
        run.admission.save_private(path, {**self.TARGETS, "admitted": True})
        self.assertEqual(run.read_targets(self.state_dir)["run"], "abc")
        path.write_text(json.dumps({key: value for key, value in self.TARGETS.items() if key != "paid_at"}))
        self.assertEqual(run.read_targets(self.state_dir)["run"], "abc")

    def test_an_unfinished_setup_is_continued_with_the_same_sites(self) -> None:
        path = run.targets_path(self.state_dir)
        run.admission.save_private(path, {**self.TARGETS, "admitted": False})
        pending = run.admission.pending(path, run.TARGET_FIELDS, guard.Refused)
        self.assertEqual(run.target_public_ids(pending), ["pub_0", "pub_abuse"])

    def test_a_damaged_target_refuses_a_run_with_its_path(self) -> None:
        run.targets_path(self.state_dir).write_text("not json")
        with self.assertRaisesRegex(guard.Refused, "targets.json is not valid JSON"):
            run.read_targets(self.state_dir)


class UnavailableCounts(unittest.TestCase):
    SERVICES = {"STAND_INGEST_OPS_PORT": "1", "STAND_WORKER_OPS_PORT": "2", "STAND_INGEST_REPLICAS": "2",
                "STAND_INGEST_B_OPS_PORT": "3"}

    def test_503_reasons_are_kept_per_ingest_replica(self) -> None:
        pages = {1: 'ingest_responses_total{status="503",reason="cp_snapshot_inconsistent"} 4\n'
                    'ingest_responses_total{status="202",reason="ok"} 9\n',
                 2: 'ingest_responses_total{status="503",reason="journal_unavailable"} 7\n',
                 3: 'ingest_responses_total{reason="cp_snapshot_inconsistent",status="503"} 1\n'}
        counts = run.unavailable_counts(self.SERVICES, lambda port: guard.parse_metrics(pages[port]))
        self.assertEqual(counts(), {"INGEST": {"cp_snapshot_inconsistent": 4.0},
                                    "INGEST_B": {"cp_snapshot_inconsistent": 1.0}})

    def test_a_replica_that_does_not_answer_is_left_out(self) -> None:
        page = guard.parse_metrics('ingest_responses_total{status="503",reason="x"} 2\n')
        counts = run.unavailable_counts(self.SERVICES, lambda port: page if port == 3 else {})
        self.assertEqual(counts(), {"INGEST_B": {"x": 2.0}})
        self.assertEqual(run.unavailable_counts(self.SERVICES, lambda port: {})(), {})


class Targets(unittest.TestCase):
    def test_loopback_targets_pass_without_flags(self) -> None:
        guard.check_targets(["http://127.0.0.1:8081", "https://app.metrilark.localhost:8443/api/auth/login",
                             "http://localhost:1", "http://[::1]:2"], False, None)

    def test_remote_target_is_refused_by_default(self) -> None:
        with self.assertRaisesRegex(guard.Refused, "non-local"):
            guard.check_targets(["https://ingest.example.com"], False, None)

    def test_allow_flag_alone_is_not_enough(self) -> None:
        with self.assertRaises(guard.Refused):
            guard.check_targets(["https://ingest.example.com"], True, None)

    def test_target_file_alone_is_not_enough(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            listed = Path(folder) / "targets.txt"
            listed.write_text("https://ingest.example.com\n")
            with self.assertRaises(guard.Refused):
                guard.check_targets(["https://ingest.example.com"], False, listed)

    def test_remote_target_must_be_listed_in_the_file(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            listed = Path(folder) / "targets.txt"
            listed.write_text("# staging\nhttps://ingest.example.com\n")
            guard.check_targets(["https://ingest.example.com"], True, listed)
            with self.assertRaisesRegex(guard.Refused, "not listed"):
                guard.check_targets(["https://other.example.com"], True, listed)

    def test_missing_target_file_is_refused(self) -> None:
        with self.assertRaises(guard.Refused):
            guard.check_targets(["https://ingest.example.com"], True, Path("/nonexistent/targets.txt"))

    def test_lookalike_hosts_and_userinfo_are_not_loopback(self) -> None:
        for url in ("http://127.0.0.1.example.com", "http://localhost.example.com", "http://user@127.0.0.1",
                    "ftp://127.0.0.1", "http://evil-localhost"):
            self.assertFalse(guard.is_loopback(url), url)

    def test_run_refuses_a_remote_target_before_touching_the_stand(self) -> None:
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = run.main(["run", "--profile", "steady_500", "--state-dir", "/nonexistent",
                             "--ingest-url", "https://ingest.example.com", "--login-url", "https://app.example.com"])
        self.assertEqual(code, 3)
        self.assertIn("non-local", stderr.getvalue())

    def test_run_refuses_the_allow_flag_without_a_target_file(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            code = run.main(["run", "--profile", "steady_500", "--state-dir", "/nonexistent", "--allow-non-local"])
        self.assertEqual(code, 3)

    def test_run_refuses_an_unknown_profile(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(run.main(["run", "--profile", "nope", "--state-dir", "/nonexistent"]), 3)

    def test_shape_and_setup_assign_sites_to_the_same_organizations(self) -> None:
        traffic = sys.modules["metrilark_load_traffic"]
        weights = traffic.site_weights(traffic.DEFAULT_SITES, traffic.DEFAULT_ORGANIZATIONS, traffic.DEFAULT_TOP_RATE_EPS)
        owners = traffic.snake_owners(weights, traffic.DEFAULT_ORGANIZATIONS)
        organizations = [f"org_{index}" for index in range(traffic.DEFAULT_ORGANIZATIONS)]
        targets = {"organizations": organizations,
                   "sites": [{"index": index, "organization": organizations[owner]} for index, owner in enumerate(owners)]}
        for seed in (1, 502):
            shape = traffic.generate(seed, traffic.DEFAULT_SITES, traffic.DEFAULT_ORGANIZATIONS, 10,
                                     traffic.DEFAULT_TOP_RATE_EPS)
            run.run_files.check_owners(shape, targets)
        targets["sites"][0]["organization"], targets["sites"][1]["organization"] = (
            targets["sites"][1]["organization"], targets["sites"][0]["organization"])
        if owners[0] != owners[1]:
            with self.assertRaises(guard.Refused):
                run.run_files.check_owners(shape, targets)

    def test_loopback_maps_to_the_docker_host_and_remote_stays(self) -> None:
        self.assertEqual(run.in_container("http://127.0.0.1:8081"), "http://host.docker.internal:8081")
        self.assertEqual(run.in_container("https://app.metrilark.localhost:8443/x"),
                         "https://app.metrilark.localhost:8443/x")


class Preconditions(unittest.TestCase):
    def test_image_must_be_pinned_by_digest(self) -> None:
        digest = "a" * 64
        for value in (None, "", "<digest>", "grafana/k6@sha256:<digest>", "grafana/k6 2.3.0",
                      "grafana/k6:2.3.0", "grafana/k6:latest", f"grafana/k6:2.3.0@sha256:{digest[:-1]}"):
            with self.assertRaises(guard.Refused):
                guard.check_image(value)
        for value in (f"grafana/k6:2.3.0@sha256:{digest}", f"grafana/k6@sha256:{digest}"):
            self.assertEqual(guard.check_image(value), value)

    def test_vm_clock_skew_above_the_ci_limit_is_refused(self) -> None:
        self.assertEqual(guard.check_skew(1000.0, 1004.0), 4.0)
        with self.assertRaisesRegex(guard.Refused, "Docker VM clock"):
            guard.check_skew(1000.0, 1005.5)
        with self.assertRaises(guard.Refused):
            guard.check_skew(1010.0, 1000.0)

    def test_a_stopped_worker_is_refused_with_the_resume_command(self) -> None:
        guard.check_worker_running("S", 77)
        guard.check_worker_running("Ss+", 77)
        for stat in ("T", "T+", " TN"):
            with self.assertRaisesRegex(guard.Refused, "kill -CONT 77"):
                guard.check_worker_running(stat, 77)

    def test_a_lagging_worker_is_refused(self) -> None:
        guard.check_fresh(12.0)
        for lag in (None, 60.0, 400.0):
            with self.assertRaises(guard.Refused):
                guard.check_fresh(lag)

    def test_low_disk_is_refused(self) -> None:
        low = lambda _: types.SimpleNamespace(free=5 * guard.GIB)
        with self.assertRaises(guard.Refused):
            guard.check_disk(Path("/"), usage=low)
        self.assertGreater(guard.check_disk(Path("/"), usage=lambda _: types.SimpleNamespace(free=50 * guard.GIB)), 10)

    def test_stand_lock_must_name_this_state_dir(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            lock, state = Path(folder) / "lock", Path(folder) / "stand"
            state.mkdir()
            with self.assertRaises(guard.Refused):
                guard.check_stand_owner(lock, state)
            lock.mkdir()
            (lock / "state").write_text(f"{Path(folder) / 'other'}\n")
            with self.assertRaises(guard.Refused):
                guard.check_stand_owner(lock, state)
            (lock / "state").write_text(f"{state}\n")
            guard.check_stand_owner(lock, state)


class CiLockTest(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.path = Path(self.folder.name) / "ci.lock"

    def tearDown(self) -> None:
        self.folder.cleanup()

    def held_by(self, pid: str) -> None:
        self.path.mkdir()
        (self.path / "pid").write_text(f"{pid}\n")

    def test_acquire_publishes_the_pid_and_release_removes_only_its_own_lock(self) -> None:
        with guard.CiLock(self.path):
            self.assertEqual((self.path / "pid").read_text().strip(), str(os.getpid()))
        self.assertFalse(self.path.exists())

    def test_live_owner_refuses(self) -> None:
        self.held_by("4242")
        with self.assertRaisesRegex(guard.Refused, "concurrently with CI"):
            guard.CiLock(self.path, alive=lambda pid: True).acquire()
        self.assertEqual((self.path / "pid").read_text().strip(), "4242")

    def test_unknown_owner_state_refuses(self) -> None:
        self.held_by("4242")
        with self.assertRaises(guard.Refused):
            guard.CiLock(self.path, alive=lambda pid: None).acquire()

    def test_unpublished_owner_refuses(self) -> None:
        self.path.mkdir()
        with self.assertRaisesRegex(guard.Refused, "missing or invalid"):
            guard.CiLock(self.path, alive=lambda pid: False).acquire()

    def test_dead_owner_is_reclaimed(self) -> None:
        self.held_by("4242")
        lock = guard.CiLock(self.path, alive=lambda pid: False)
        lock.acquire()
        self.assertEqual((self.path / "pid").read_text().strip(), str(os.getpid()))
        lock.release()
        self.assertFalse(self.path.exists())

    def test_release_keeps_a_lock_someone_else_now_owns(self) -> None:
        lock = guard.CiLock(self.path)
        lock.acquire()
        (self.path / "pid").write_text("4242\n")
        lock.release()
        self.assertTrue(self.path.exists())


METRICS_BEFORE = '''# TYPE ingest_responses_total counter
ingest_responses_total{status="202",reason="accepted"} 10
ingest_responses_total{status="503",reason="global_ceiling"} 1
'''
METRICS_AFTER = '''ingest_responses_total{status="202",reason="accepted"} 90
ingest_responses_total{status="503",reason="global_ceiling"} 6
ingest_responses_total{status="503",reason="journal_unavailable"} 2
ingest_ack_duration_seconds_bucket{le="0.2"} 80
'''


class Metrics(unittest.TestCase):
    def test_parse_and_total(self) -> None:
        after = guard.parse_metrics(METRICS_AFTER)
        self.assertEqual(guard.total(after, "ingest_responses_total", status="503"), 8)
        self.assertEqual(guard.total(after, "ingest_ack_duration_seconds_bucket", le="0.2"), 80)

    def test_unavailable_reasons_are_deltas(self) -> None:
        reasons = guard.unavailable_reasons(guard.parse_metrics(METRICS_BEFORE), guard.parse_metrics(METRICS_AFTER))
        self.assertEqual(reasons, {"global_ceiling": 5, "journal_unavailable": 2})

    def test_grown_counters_name_their_labels(self) -> None:
        before = guard.parse_metrics('budget_sampler_quota_mirror_failures_total{reason="timeout"} 2\n')
        after = guard.parse_metrics('budget_sampler_quota_mirror_failures_total{reason="timeout"} 5\n'
                                    'budget_sampler_quota_anomaly_failures_total{reason="plan"} 0\n')
        self.assertEqual(guard.grown_counters(before, after, "budget_sampler_", "_failures_total"),
                         {'budget_sampler_quota_mirror_failures_total{reason="timeout"}': 3})

    def test_percentile(self) -> None:
        self.assertIsNone(guard.percentile([], 0.95))
        self.assertEqual(guard.percentile([float(n) for n in range(1, 101)], 0.95), 95.0)


def summary(ok: bool, accepted: float = 100, requests: float = 6000, dropped: float | None = None) -> dict:
    metrics = {"http_req_duration{scenario:events,expected_response:true}": {"thresholds": {"p(95)<200": {"ok": ok}}},
               "accepted_events": {"values": {"count": accepted}},
               "http_reqs{scenario:events}": {"values": {"count": requests}}}
    if dropped is not None:
        metrics["dropped_iterations"] = {"values": {"count": dropped}}
    return {"metrics": metrics}


def samples(seconds: int, eps: float = 10.0, fast: float = 1.0, lag: float | None = 5.0,
            accepted_eps: float | None = None) -> list[dict]:
    """Counter snapshots every 5 s: `eps` ACKs/s of which `fast` within 200 ms."""
    accepted_eps = eps if accepted_eps is None else accepted_eps
    return [{"at": 1000.0 + at, "ingest_input_events": eps * at, "ingest_ack_count": eps * at,
             "ingest_ack_le_200ms": eps * fast * at, "ingest_accepted_events": accepted_eps * at,
             "freshness_lag_s": lag} for at in range(0, seconds + 1, 5)]


PROFILE = {"scenarios": {"events": {"kind": "events", "rate": 10, "duration_s": 600}},
           "runner": {"rss_roles": ["INGEST", "INGEST_B"], "freshness": True, "journal_check": True,
                      "slo_windows": True, "unavailable_reasons_allowed": ["global_ceiling"],
                      "unavailable_reasons_required": ["global_ceiling"]}}
DOCUMENT = {"rss_budget_mib": {"INGEST": 256, "INGEST_B": 256}, "global_ceiling_eps": 660}
GOOD = {"k6_exit": 0, "summary": summary(True), "rss_peak_mib": {"INGEST": 120.0}, "has_ingest_b": False,
        "rows": samples(600), "journal_rows": 100, "journal_distinct_keys": 100,
        "unavailable_reasons": {"global_ceiling": 3}}


MEMORY_INGEST = "memory INGEST ≤ 256 MiB (RSS samples; lifetime peak: macOS footprint)"


class Verdict(unittest.TestCase):
    def failed(self, **changes) -> list[str]:
        checks = guard.evaluate(PROFILE, DOCUMENT, {**GOOD, **changes})
        return [check.name for check in checks if not check.passed]

    def test_good_run_passes(self) -> None:
        self.assertEqual(self.failed(), [])

    def test_each_criterion_fails_on_its_own(self) -> None:
        cases = {"k6 exit code": {"k6_exit": "deadline"},
                 "k6 http_req_duration": {"summary": summary(False)},
                 "k6 dropped_iterations": {"summary": summary(True, dropped=1)},
                 "events: requests": {"summary": summary(True, requests=5939)},
                 "memory INGEST": {"rss_peak_mib": {"INGEST": 300.0}},
                 "SLO latency": {"rows": [{**row, "freshness_lag_s": 5.0} for row in samples(600, fast=0.94)]},
                 "SLO freshness": {"rows": samples(600, lag=61.0)},
                 "journal rows": {"journal_rows": 99, "journal_distinct_keys": 99},
                 "journal has no duplicate": {"journal_distinct_keys": 99},
                 "503 only": {"unavailable_reasons": {"global_ceiling": 3, "journal_unavailable": 1}},
                 "503 global_ceiling seen": {"unavailable_reasons": {}}}
        for prefix, change in cases.items():
            failed = self.failed(**change)
            self.assertTrue(failed and all(name.startswith(prefix) for name in failed), (prefix, failed))

    def test_achieved_rate_allows_one_percent_and_no_more(self) -> None:
        self.assertEqual(self.failed(summary=summary(True, requests=5940)), [])
        self.assertEqual(self.failed(summary=summary(True, dropped=0)), [])

    def test_lifetime_peak_counts_only_when_it_grew_during_the_run(self) -> None:
        self.assertIn(MEMORY_INGEST, self.failed(lifetime_peak_mib={"INGEST": (130.0, 300.0)}))
        self.assertEqual(self.failed(lifetime_peak_mib={"INGEST": (300.0, 300.0)}), [])
        self.assertEqual(guard.run_peak(120.0, (100.0, 180.0)), 180.0)
        self.assertEqual(guard.run_peak(120.0, (200.0, 200.0)), 120.0)
        self.assertEqual(guard.run_peak(None, None), None)

    def test_missing_samples_fail_rather_than_pass(self) -> None:
        self.assertIn(MEMORY_INGEST, self.failed(rss_peak_mib={}))
        self.assertIn("k6 summary", self.failed(summary={}))
        self.assertIn("SLO freshness per 5-min window", self.failed(rows=[]))

    def test_unreadable_counters_never_pass_an_slo_window(self) -> None:
        rows = samples(600)
        for row in rows[1:]:
            row.update(ingest_input_events=None, ingest_ack_count=None, ingest_ack_le_200ms=None,
                       missing=["metrics_INGEST"])
        self.assertEqual(self.failed(rows=rows), ["SLO latency per 5-min window (le=\"0.2\")"])

    def test_a_few_missed_readings_only_thin_the_evidence(self) -> None:
        rows = samples(600)
        for row in rows[10:13]:
            row.update(ingest_input_events=None, ingest_ack_count=None, ingest_ack_le_200ms=None,
                       freshness_lag_s=None, missing=["metrics_INGEST", "metrics_WORKER"])
        self.assertEqual(self.failed(rows=rows), [])
        gaps = [check for check in guard.evaluate(PROFILE, DOCUMENT, {**GOOD, "rows": rows})
                if check.name.startswith("sampler readings")]
        self.assertIn('"metrics_INGEST": 3', gaps[0].detail)

    def test_replica_b_is_required_when_the_stand_has_it(self) -> None:
        self.assertIn("memory INGEST_B ≤ 256 MiB (RSS samples; lifetime peak: macOS footprint)",
                      self.failed(has_ingest_b=True))

    def test_render_names_the_status(self) -> None:
        text = guard.render_verdict("steady_500", guard.evaluate(PROFILE, DOCUMENT, GOOD))
        self.assertTrue(text.startswith("# steady_500: PASS"))
        self.assertIn("ok   stand journal: unrecorded, committed limits (informational) — journal mode not recorded",
                      text)
        full = {**GOOD, "environment": {"journal": "full", "journal_resources": ""}}
        self.assertIn("ok   stand journal: full, committed limits (informational) — "
                      "deploy/local-staging.journal-full.yml", guard.render_verdict("steady_500", guard.evaluate(
                          PROFILE, DOCUMENT, full)))
        self.assertIn("send order clustering (informational) — not recorded", text)

    def test_a_pass_on_raised_journal_resources_is_neither_exit_0_nor_a_bare_pass(self) -> None:
        raised = {"journal": "full", "journal_resources": "cpus=2,mem=2g"}
        self.assertEqual(guard.console_status("PASS", raised), "PASS (diagnostic: non-default stand)")
        self.assertEqual(guard.exit_code(0, raised), guard.DIAGNOSTIC_EXIT)
        self.assertEqual(guard.exit_code(1, raised), guard.DIAGNOSTIC_EXIT)
        self.assertEqual(guard.exit_code(4, raised), 4, "an INVALID run says nothing about any stand")
        self.assertEqual(guard.console_status("INVALID", raised), "INVALID (diagnostic: non-default stand)")
        self.assertNotIn(guard.DIAGNOSTIC_EXIT, (0, 1, 2, 3, 4))
        standard = {"journal": "full", "journal_resources": ""}
        self.assertEqual((guard.console_status("PASS", standard), guard.exit_code(0, standard)), ("PASS", 0))
        self.assertEqual(guard.exit_code(4, standard), 4)

    def test_a_raised_journal_marks_the_run_diagnostic_whatever_its_status(self) -> None:
        order = {"order_seed": 7, "order_gap_share": 0.02,
                 "order_clustering": {"60": {"max_same_organization": 24, "share_over_organization_bodies": 0.0},
                                      "130": {"max_same_organization": 43, "share_over_organization_bodies": 0.9}}}
        facts = {**GOOD, "environment": {"journal": "full", "journal_resources": "cpus=2,mem=2g"},
                 "shape_order": order}
        checks = guard.evaluate(PROFILE, DOCUMENT, facts)
        self.assertTrue(all(check.passed for check in checks))
        self.assertTrue(guard.is_diagnostic(checks))
        text = guard.render_verdict("steady_500", checks)
        self.assertTrue(text.startswith("# steady_500 (diagnostic: non-default stand): PASS"))
        self.assertIn("stand journal resources: non-default cpus=2,mem=2g on the full journal (informational)", text)
        self.assertIn("60 requests: ≤ 24 of one organization, 0.00% of windows over 25; "
                      "130 requests: ≤ 43 of one organization, 90.00% of windows over 25", text)
        self.assertFalse(guard.is_diagnostic(guard.evaluate(PROFILE, DOCUMENT, GOOD)))


CEILING = {"scenarios": {"events": {"kind": "events", "stages": [[60, 500], [60, 800], [600, 800]]}},
           "runner": {"rss_roles": [], "ceiling_settle_s": 180, "ceiling_window_s": 60,
                      "ceiling_floor": 0.95, "ceiling_tolerance": 0.01}}
CEILING_REQUESTS = 15000 + 39000 + 480000


class CeilingVerdict(unittest.TestCase):
    def failed(self, accepted_eps: float, n_live: int | None = 1, targets: int = 1) -> list[str]:
        facts = {"k6_exit": 0, "summary": summary(True, requests=CEILING_REQUESTS),
                 "rows": samples(720, eps=800.0, accepted_eps=accepted_eps), "n_live": n_live, "ingest_targets": targets}
        return [check.name for check in guard.evaluate(CEILING, DOCUMENT, facts) if not check.passed]

    def test_the_ceiling_holds_near_660(self) -> None:
        self.assertEqual(self.failed(660.0), [])
        self.assertEqual(self.failed(630.0), [])
        self.assertEqual(self.failed(666.0), [])

    def test_halved_or_missing_ceiling_fails(self) -> None:
        self.assertEqual(self.failed(330.0), ["accepted per 60 s window in [627, 667] EPS"])
        self.assertEqual(self.failed(800.0), ["accepted per 60 s window in [627, 667] EPS"])

    def test_limiter_must_count_the_instances_that_get_traffic(self) -> None:
        self.assertEqual(self.failed(660.0, n_live=2), ["limiter n_live = ingest instances under load"])
        self.assertEqual(self.failed(660.0, n_live=None), ["limiter n_live = ingest instances under load"])
        self.assertEqual(self.failed(660.0, n_live=2, targets=2), [])

    def test_an_unmeasured_window_fails_the_ceiling(self) -> None:
        rows = samples(720, eps=800.0, accepted_eps=660.0)
        for row in rows:
            if 300 < row["at"] - 1000.0 <= 420:
                row["ingest_accepted_events"] = None
        facts = {"k6_exit": 0, "summary": summary(True, requests=CEILING_REQUESTS), "rows": rows,
                 "n_live": 1, "ingest_targets": 1}
        failed = [check for check in guard.evaluate(CEILING, DOCUMENT, facts) if not check.passed]
        self.assertEqual(len(failed), 1)
        self.assertIn("unmeasured", failed[0].detail)


class LeftoverContainers(unittest.TestCase):
    def test_a_container_of_an_earlier_run_is_refused_with_the_command(self) -> None:
        guard.check_no_load_containers([])
        with self.assertRaisesRegex(guard.Refused, "docker rm -f metrilark-load-a metrilark-load-b"):
            guard.check_no_load_containers(["metrilark-load-a", "metrilark-load-b"])


class SamplerTest(unittest.TestCase):
    """A failed reading is recorded; it never ends the run."""

    def ticks(self, sample, limiter, count: int) -> list[dict]:
        sink = io.StringIO()
        sampler = run.Sampler(sink, sample, limiter)
        for _ in range(count):
            sampler.tick()
        return [json.loads(line) for line in sink.getvalue().splitlines()]

    def test_failing_sample_and_limiter_are_recorded_as_missing(self) -> None:
        def sample():
            raise subprocess.TimeoutExpired(["docker", "stats"], 30)

        def limiter():
            raise subprocess.CalledProcessError(1, ["psql"])

        rows = self.ticks(sample, limiter, run.LIMITER_SAMPLE_EVERY)
        self.assertEqual(len(rows), run.LIMITER_SAMPLE_EVERY)
        self.assertEqual(rows[0]["missing"], ["sample"])
        self.assertEqual(rows[-1]["missing"], ["sample", "limiter_instances"])
        self.assertIsNone(rows[-1]["limiter_instances"])
        self.assertEqual(run.run_files.summarize_samples(rows)["n_live"], None)

    def test_good_readings_pass_through(self) -> None:
        rows = self.ticks(lambda: {"at": 1.0, "processes": {}, "missing": ["ps_API"]}, lambda: 1,
                          run.LIMITER_SAMPLE_EVERY)
        self.assertEqual(rows[0]["missing"], ["ps_API"])
        self.assertEqual(rows[-1]["limiter_instances"], 1)

    def test_host_load_every_tick_and_host_processes_every_15_s(self) -> None:
        def ps():
            raise subprocess.TimeoutExpired(["ps"], 10)

        sink = io.StringIO()
        readings = iter([{"top": [], "other_cores": 0.5}])
        sampler = run.Sampler(sink, lambda: {"at": 1.0, "processes": {}, "missing": []}, lambda: 1,
                              host=lambda: next(readings) if sampler.ticks == 0 else ps())
        clock = iter([100.0, 100.0, 109.6, 119.2, 119.2, 128.8, 138.4, 138.4])  # ticks 9.6 s apart
        fake_time = types.SimpleNamespace(monotonic=lambda: next(clock), time=run.time.time)
        with mock.patch.object(run, "time", fake_time):
            for _ in range(5):
                sampler.tick()
        rows = [json.loads(line) for line in sink.getvalue().splitlines()]
        self.assertTrue(all(len(row["load_avg"]) == 3 and row["cpus"] for row in rows))
        self.assertEqual(rows[0]["host"], {"top": [], "other_cores": 0.5})
        self.assertEqual(["host" in row for row in rows], [True, False, True, False, True])
        self.assertIsNone(rows[2]["host"])
        self.assertIn("host_processes", rows[2]["missing"])

    def test_a_failed_reading_is_named(self) -> None:
        def stats():
            raise subprocess.TimeoutExpired(["docker", "stats"], 30)

        missing: list[str] = []
        self.assertIsNone(run.reading("docker_stats", stats, missing))
        self.assertEqual(missing, ["docker_stats"])
        self.assertEqual(run.reading("x", lambda: 5, missing), 5)

    def test_a_missing_generator_container_leaves_the_stand_stats(self) -> None:
        def stats(names: list[str]) -> list[dict[str, str]]:
            if names == ["k6-run"]:
                raise RuntimeError("No such container: k6-run")
            return [{"Name": name, "MemUsage": "1MiB / 1GiB"} for name in names]

        saved = run.stats, run.container_names, run.metric_ports, run.process_sample
        self.addCleanup(lambda: setattr(run, "stats", saved[0]) or setattr(run, "container_names", saved[1])
                        or setattr(run, "metric_ports", saved[2]) or setattr(run, "process_sample", saved[3]))
        run.stats, run.container_names = stats, lambda services: ["db"]
        run.metric_ports, run.process_sample = lambda services: {}, lambda state, missing: {}
        row = run.sample_once({}, {}, False, "k6-run")
        self.assertEqual([entry["Name"] for entry in row["containers"]], ["db"])
        self.assertEqual(row["generator"], [])
        self.assertEqual(row["missing"], ["generator_stats"])
        self.assertNotIn("generator", run.sample_once({}, {}, False))

    def test_partial_ingest_counters_are_not_summed(self) -> None:
        metrics = {"INGEST": guard.parse_metrics('ingest_input_events_total 10\n')}
        self.assertEqual(run.ingest_counters(metrics, True)["ingest_input_events"], 10)
        self.assertIsNone(run.ingest_counters(metrics, False)["ingest_input_events"])


if __name__ == "__main__":
    unittest.main()
