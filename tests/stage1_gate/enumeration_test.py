"""Offline numerical/protocol regressions; synthetic timings, no product claims."""
from __future__ import annotations

import json
import io
import math
import random
import re
import runpy
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
E = runpy.run_path(str(HERE / "enumeration.py"))
L, S = E["LIMITS"], E["STATS"]


class Estimators(unittest.TestCase):
    def test_beta_analytic_identities_and_noninteger_shapes(self) -> None:
        beta = S["regularized_beta"]
        for x in (0, 1e-12, .01, .25, .5, .9, 1 - 1e-12, 1):
            for shape in (.5, 2, 19, 1001):
                self.assertAlmostEqual(beta(x, shape, 1), x ** shape, places=11)
                self.assertAlmostEqual(beta(x, 1, shape), 1 - (1 - x) ** shape, places=11)
            self.assertAlmostEqual(beta(x, 2, 2), 3 * x * x - 2 * x ** 3, places=12)
        self.assertAlmostEqual(beta(.25, .5, .5), 1 / 3, places=12)
        self.assertAlmostEqual(beta(.5, .5, 1.5), .5 + 1 / math.pi, places=12)
        for args in ((-.1, 1, 1), (.5, 0, 1), (.5, 1, float("nan"))):
            with self.assertRaises(ValueError):
                beta(*args)

    def test_hd_published_scipy_example_and_analytic_references(self) -> None:
        # Published SciPy mstats.hdquantiles example; no SciPy runtime dependency:
        # https://docs.scipy.org/doc/scipy/reference/generated/scipy.stats.mstats.hdquantiles.html
        values = [1.2, 2.5, 3.7, 4, 5.1, 6.3, 7, 8.2, 9.4]
        for quantile, expected in ((.25, 3.1505820231763066), (.5, 5.194344084883956), (.75, 7.430626414674935)):
            self.assertAlmostEqual(S["harrell_davis"](values, quantile), expected, places=11)
        self.assertAlmostEqual(S["harrell_davis"]([1, 2, 100], .5), 733 / 27, places=12)
        self.assertAlmostEqual(S["harrell_davis"]([0, 1], 1 / 6), .5 - 4 / (3 * math.pi), places=12)
        # n=19,q=.95 => Beta(19,1); n=99,q=.99 => Beta(99,1).
        for size, quantile in ((19, .95), (99, .99)):
            expected = math.fsum(index * (((index + 1) / size) ** size - (index / size) ** size)
                                 for index in range(size))
            self.assertAlmostEqual(S["harrell_davis"](list(range(size)), quantile), expected, places=10)

    def test_high_n_extreme_quantiles_symmetry_bounds_and_cache(self) -> None:
        weights = S["hd_weights"]
        estimates = []
        for quantile in (.001, .01, .1, .5, .9, .95, .99, .999):
            current = weights(1000, quantile)
            self.assertAlmostEqual(math.fsum(weight for _, weight in current), 1, places=12)
            self.assertTrue(all(weight >= 0 for _, weight in current))
            self.assertIs(current, weights(1000, quantile))
            result = S["harrell_davis"](list(range(1000)), quantile)
            reflected = S["harrell_davis"](list(range(1000)), 1 - quantile)
            self.assertAlmostEqual(result + reflected, 999, places=9)
            estimates.append(result)
        self.assertEqual(estimates, sorted(estimates))
        for values, quantile in (([], .5), ([math.nan], .5), ([-1], .5), ([1], 1)):
            with self.assertRaises(ValueError):
                S["harrell_davis"](values, quantile)


def intervals(median: tuple[float, float], tail: tuple[float, float]) -> dict:
    return {"p50": {"absolute_ci95_ms": list(median)}, "p95": {"absolute_ci95_ms": list(tail)}}


class Decisions(unittest.TestCase):
    def test_strict_bounds_p50_gate_and_wide_fail_precedence(self) -> None:
        cases = [((0, 4.999), (0, 9.999), "pass"), ((0, 5), (0, 9), "inconclusive"),
                 ((0, 4), (0, 10), "inconclusive"), ((5, 5), (0, 0), "inconclusive"),
                 ((5.001, 6), (0, 0), "fail"), ((0, 0), (10.001, 40), "fail"),
                 ((0, 6), (0, 9), "inconclusive"), ((0, 0), (0, 11), "inconclusive")]
        for median, tail, expected in cases:
            with self.subTest(median=median, tail=tail):
                self.assertEqual(S["classify"](intervals(median, tail)), expected)

    def test_absolute_ci_is_signed_interval_image(self) -> None:
        for signed, expected in (([-4, 4], [0, 4]), ([-12, -11], [11, 12]), ([11, 12], [11, 12])):
            self.assertEqual(S["absolute_interval"](signed), expected)
        self.assertEqual(S["classify"](intervals((0, 4), (0, 9))), "pass")

    def test_aa_bias_at_equality_overrides_even_ab_failure(self) -> None:
        for median, tail in (((5, 5), (0, 1)), ((0, 1), (10, 10)), ((6, 7), (0, 1))):
            row = {"run": "aa1", "shifts": intervals(median, tail)}
            row["classification"] = S["classify"](row["shifts"])
            diagnostic = S["aa_diagnostics"]([row])
            self.assertEqual(diagnostic["aa_calibration_status"], "biased")
            for e2e in ("pass", "inconclusive", "fail"):
                self.assertEqual(S["combine_classification"](e2e, bool(diagnostic["aa_bias_runs"])), "inconclusive")

    def test_uncertain_aa_warns_without_changing_any_e2e_decision(self) -> None:
        for median in ((0, 7), (2, 6)):
            diagnostic = S["aa_diagnostics"]([{
                "run": "aa1", "classification": "inconclusive", "shifts": intervals(median, (0, 1))}])
            self.assertEqual(diagnostic["aa_calibration_status"], "inconclusive")
            self.assertTrue(diagnostic["aa_warnings"])
            self.assertFalse(diagnostic["aa_bias_runs"])
            for e2e in ("pass", "inconclusive", "fail"):
                self.assertEqual(S["combine_classification"](e2e, False), e2e)


class Bootstrap(unittest.TestCase):
    def test_reproducible_paired_whole_block_resampling_and_cached_beta(self) -> None:
        # Every block has its own level. Joint multiplicities must retain a
        # constant translation even when different blocks are selected.
        left = [200 + 3 * (index // 10) + index % 10 for index in range(200)]
        right = [value + 12 for value in left]
        for quantile in S["QUANTILES"]:
            S["hd_weights"](200, quantile / 100)
        with mock.patch.dict(S["hd_weights"].__wrapped__.__globals__, regularized_beta=mock.Mock(side_effect=AssertionError("uncached beta"))):
            first = S["statistics"](left, right, minimum=200)
        self.assertEqual(first["classification"], "fail")
        for shift in first["shifts"].values():
            self.assertAlmostEqual(shift["absolute_ci95_ms"][0], 12, places=10)
            self.assertAlmostEqual(shift["absolute_ci95_ms"][1], 12, places=10)
        self.assertEqual(first["bootstrap"]["blocks"], 20)

    def test_synthetic_pass_and_seed_reproducibility_on_independent_noise(self) -> None:
        rng = random.Random(241)
        levels = [rng.gauss(0, 1) for _ in range(20)]
        left = [200 + levels[index // 10] + rng.gauss(0, 2) for index in range(200)]
        right = [200 + levels[index // 10] + rng.gauss(0, 2) for index in range(200)]
        first = S["statistics"](left, right, minimum=200, bootstrap_seed=341)
        repeated = S["statistics"](left, right, minimum=200, bootstrap_seed=341)
        changed = S["statistics"](left, right, minimum=200, bootstrap_seed=342)
        self.assertEqual(first["classification"], "pass")
        self.assertEqual(first, repeated)
        self.assertNotEqual(first["shifts"], changed["shifts"])

    def test_realistic_independent_residual_plus_12ms_positive_control(self) -> None:
        rng = random.Random(120120)
        levels = [rng.gauss(0, 2) for _ in range(100)]
        left = [212 + levels[index // 10] + rng.gauss(0, 2.5) for index in range(1000)]
        right = [200 + levels[index // 10] + rng.gauss(0, 2.5) for index in range(1000)]
        result = S["statistics"](left, right)
        self.assertEqual(result["classification"], "fail")
        self.assertGreater(result["shifts"]["p95"]["absolute_ci95_ms"][0], 10)
        self.assertGreater(result["shifts"]["p50"]["absolute_ci95_ms"][0], 5)

    def test_zero_point_shift_but_noisy_aa_is_inconclusive(self) -> None:
        left = [100.0 if index // 10 < 10 else 200.0 for index in range(200)]
        right = [300 - value for value in left]
        result = S["statistics"](left, right, minimum=200)
        self.assertEqual(result["shifts"]["p50"]["signed_delta_ms"], 0)
        self.assertEqual(result["classification"], "inconclusive")
        self.assertGreater(result["shifts"]["p50"]["absolute_ci95_ms"][1], 5)

    def test_zero_effect_with_realistic_noise_aa_uncertainty_does_not_block_e2e(self) -> None:
        def timings(size: int, seed: int) -> tuple[list[float], list[float]]:
            rng = random.Random(seed)
            levels = [rng.gauss(0, 2) for _ in range(size // 10)]
            return tuple([200 + levels[index // 10] + rng.gauss(0, 20) for index in range(size)]
                         for _ in range(2))
        aa = [{**S["statistics"](*timings(200, seed), minimum=200), "run": f"aa{index + 1}"}
              for index, seed in enumerate((241, 242, 243))]
        ab = S["statistics"](*timings(1000, 241))
        self.assertTrue(any(row["classification"] == "inconclusive" for row in aa))
        self.assertEqual(ab["classification"], "pass")
        diagnostics = S["aa_diagnostics"](aa)
        self.assertFalse(diagnostics["aa_bias_runs"])
        self.assertTrue(diagnostics["aa_warnings"])
        self.assertEqual(S["combine_classification"](ab["classification"], bool(diagnostics["aa_bias_runs"])), "pass")

    def test_incomplete_invalid_or_underpowered_run_rejected(self) -> None:
        for left, right, options in (([0] * 990, [0] * 990, {}), ([0] * 1000, [0] * 1010, {}),
                                     ([math.nan] * 1000, [0] * 1000, {}),
                                     ([0] * 1000, [0] * 1000, {"replicates": 1999}),
                                     ([0] * 1001, [0] * 1001, {})):
            with self.assertRaises(ValueError):
                S["statistics"](left, right, **options)


class Calibration(unittest.TestCase):
    def test_login_only_budget_and_scaled_runtime(self) -> None:
        plan = L["budget_plan"](1000, 10, operations=("login",))
        self.assertEqual(plan["selected_operations"], ["login"])
        self.assertEqual(plan["total_requests"], 3280)
        self.assertEqual(plan["aa_requests"], 1260)
        self.assertEqual(plan["e2e_requests"], 2020)
        self.assertEqual(plan["existing_users"], 1010)
        self.assertEqual(plan["source_users"], 1)
        self.assertEqual(plan["outbox_drains"], 4)
        self.assertEqual(plan["expected_mail_rows"], {"source": 1, "aa_registration": 0,
            "e2e_registration": 0, "e2e_recovery": 0, "e2e_registration_recovery": 0, "total": 1})
        runtime = plan["runtime_estimate_seconds"]
        self.assertEqual(runtime["bootstrap_planning_allowance"], [10, 60])
        self.assertEqual(runtime["other_http"], [0, 0])
        self.assertEqual(runtime["total"], [3280 * .27 + 11, 3280 * .53 + 61])
        self.assertEqual(plan["required_idle_window"], "about 15-30 minutes; longer if retries or slow infrastructure")

    def test_mail_only_selection_omits_login_cost(self) -> None:
        for operation, expected_mail in (("register", 3281), ("recovery", 1011)):
            plan = L["budget_plan"](1000, 10, operations=(operation,))
            self.assertEqual(plan["login_requests"], 0)
            self.assertEqual(plan["failures_per_existing_user"], 0)
            self.assertEqual(plan["runtime_estimate_seconds"]["login_with_spacing"], [0, 0])
            self.assertEqual(plan["expected_mail_rows"]["total"], expected_mail)

    def test_operation_paths_and_actual_source_budgets(self) -> None:
        mounted = dict(re.findall(r'name: "([^\"]+)",\s+path: "([^\"]+)"', (L["ROOT"] / "crates/api/src/http.rs").read_text()))
        for operation, name in (("login", "login"), ("register", "register"), ("recovery", "requestRecovery")):
            self.assertEqual(E["OPERATIONS"][operation][0], mounted[name])
        calibration = L["calibrate"]()
        plan = L["budget_plan"](1000, 10)
        self.assertEqual(calibration["argon2id"], {"m": 19456, "t": 2, "p": 1})
        self.assertEqual(plan["total_requests"], 9840)
        self.assertEqual(plan["aa_requests"], 3780)
        self.assertEqual(plan["e2e_requests"], 6060)
        self.assertEqual(plan["expected_mail_rows"]["total"], 4291)
        self.assertEqual(plan["existing_users"], 3030)
        self.assertEqual(plan["source_users"], 1)
        self.assertEqual(plan["runtime_estimate_seconds"]["login_with_spacing"], [3280 * .27, 3280 * .53])
        self.assertTrue(plan["over_30_minutes"])
        self.assertLess(plan["requests_per_prefix"], calibration["prefix_mail_hour"])
        self.assertLess(plan["failures_per_existing_user"], calibration["backoff_starts_at_failure"])
        self.assertGreaterEqual(plan["login_completion_spacing_seconds"], 1 / calibration["global_login_failures_per_second"])
        for options in ((999, 10), (1000, 0), (1001, 10), (1000, 10, 2, 200), (1000, 10, 3, 190), (11000, 10)):
            with self.assertRaises(ValueError):
                L["budget_plan"](*options)

    def test_changed_source_requires_recalibration(self) -> None:
        sources = {name: (L["ROOT"] / name).read_text() for name in L["ANCHORS"]}
        for name, before, after in (
            ("crates/identity/src/rate.rs", "NonZeroU32::new(15)", "NonZeroU32::new(16)"),
            ("crates/storage/src/auth/requests.rs", "hour.len() >= 3", "hour.len() >= 2"),
            ("crates/identity/src/password.rs", "Params::new(19456, 2, 1", "Params::new(19456, 3, 1"),
            ("crates/api/src/main.rs", "interval(Duration::from_secs(1))", "interval(Duration::from_secs(2))"),
        ):
            self.assertIn(before, sources[name])
            with self.assertRaisesRegex(ValueError, "calibration drift"):
                L["calibrate"](sources={**sources, name: sources[name].replace(before, after)})


class Cli(unittest.TestCase):
    def test_default_and_selected_offline_list(self) -> None:
        for arguments, selected in (([], ["login", "register", "recovery"]),
                                    (["--operations", "login"], ["login"]),
                                    (["--operations", "recovery,register"], ["recovery", "register"])):
            output = io.StringIO()
            with mock.patch("sys.argv", ["enumeration.py", "--list", *arguments]), \
                 mock.patch("sys.stdout", output):
                self.assertEqual(E["main"](), 0)
            result = json.loads(output.getvalue())
            self.assertEqual(list(result["operations"]), selected)
            self.assertEqual(result["budget_plan"]["selected_operations"], selected)

    def test_bad_operation_lists_fail_argparse_before_execution(self) -> None:
        for value in ("", ",", "login,", ",login", "login,,register", "unknown", "login,login"):
            with self.subTest(value=value), mock.patch("sys.argv", ["enumeration.py", "--list", "--operations", value]), \
                 mock.patch("sys.stderr", new_callable=io.StringIO) as stderr:
                with self.assertRaises(SystemExit) as caught:
                    E["main"]()
                self.assertEqual(caught.exception.code, 2)
                self.assertIn("--operations", stderr.getvalue())
        for selected in ((), ("unknown",), ("login", "login")):
            with self.assertRaises(ValueError):
                L["budget_plan"](1000, 10, operations=selected)

    def test_startup_plan_precedes_stack_and_execution_and_survives_invalid_run(self) -> None:
        output = io.StringIO()
        def stack(state: Path) -> object:
            self.assertIn("startup time plan", output.getvalue())
            self.assertIn('"selected_operations": ["login"]', output.getvalue())
            return object()
        def execute(*args: object) -> dict:
            self.assertEqual(args[-1], ("login",))
            self.assertIn("startup time plan", output.getvalue())
            raise E["InvalidRun"]("transport", operation="login")
        saved = {}
        def write(path: Path, content: str) -> int:
            saved[path.name] = content
            return len(content)
        with mock.patch("sys.argv", ["enumeration.py", "--operations", "login",
                                     "--state-dir", "state", "--output-dir", "output"]), \
             mock.patch("sys.stdout", output), mock.patch.object(Path, "mkdir"), \
             mock.patch.object(Path, "write_text", write), \
             mock.patch("runpy.run_path", return_value={"Stack": stack}), \
             mock.patch.dict(E["main"].__globals__, execute=execute):
            self.assertEqual(E["main"](), 1)
        result = json.loads(saved["enumeration-results.json"])
        self.assertIn("--operations login", result["command"])
        self.assertEqual(result["budget_plan"]["total_requests"], 3280)
        self.assertIn("operations: login", saved["enumeration-results.txt"])


class Sampling(unittest.TestCase):
    def test_seeded_balanced_random_order(self) -> None:
        first = E["block_order"](0, 10, random.Random(7))
        self.assertEqual(first, E["block_order"](0, 10, random.Random(7)))
        self.assertNotEqual(first, E["block_order"](0, 10, random.Random(8)))
        self.assertEqual(set(first), {(kind, index) for kind in ("existing", "nonexisting") for index in range(10)})

    def test_full_aa_e2e_protocol_warmup_exclusion_and_sanitized_raw_samples(self) -> None:
        seen = []
        stats_calls = 0
        def sample(conn: object, origin: str, operation: str, email: str, ip: str) -> float:
            seen.append((conn, email, ip))
            return 1000 if "-warmup-" in email else 3
        def stats(left: list, right: list, **options: int) -> dict:
            nonlocal stats_calls
            stats_calls += 1
            self.assertEqual(set(left + right), {3})
            self.assertEqual(len(left), options["minimum"])
            # A/A login is uncertain; E2E register has a p50-only violation.
            return {"existing": {"N": len(left)}, "nonexisting": {"N": len(right)},
                    "classification": "inconclusive" if stats_calls == 1 else "fail" if stats_calls == 11 else "pass",
                    "shifts": intervals((6, 7), (0, 1)) if stats_calls == 11 else intervals((0, 7), (0, 1))
                    if stats_calls == 1 else intervals((0, 1), (0, 1))}
        connection = SimpleNamespace(close=mock.Mock())
        stack = SimpleNamespace(state={"METRILARK_LIVE_API_PORT": "12345"}, origin="https://app.test")
        drain = mock.Mock()
        with mock.patch.dict(E["execute"].__globals__, seed=mock.Mock(), sample=sample, statistics=stats, drain_outbox=drain), \
             mock.patch("http.client.HTTPConnection", return_value=connection), mock.patch("builtins.print"):
            result = E["execute"](stack, {}, 1000, 10)
        self.assertEqual(len(seen), 9840)
        self.assertEqual(len({item[1] for item in seen}), 9840)
        self.assertEqual(len({item[2] for item in seen}), 9840)
        self.assertTrue(all(item[0] is connection for item in seen))
        self.assertTrue(all(len(item[1].split("@")[0]) <= 64 for item in seen))
        self.assertEqual(drain.call_count, 12)
        self.assertEqual(len(result["aa_results"]), 9)
        self.assertEqual(len(result["results"]), 3)
        self.assertNotIn("candidate_finding", result["aa_results"][0])
        self.assertEqual(result["aa_calibration_status"], "inconclusive")
        self.assertEqual(result["results"][0]["ab_classification"], "pass")
        self.assertEqual(result["results"][0]["classification"], "pass")
        self.assertTrue(result["results"][0]["aa_warnings"])
        self.assertEqual(result["results"][1]["classification"], "fail")
        self.assertIn("p50/p95", result["results"][1]["candidate_finding"]["what"])
        self.assertEqual(result["classification"], "fail")
        for row in result["aa_results"]:
            self.assertEqual(set(row["class_mapping"].values()), {"nonexisting"})
        for row in result["aa_results"] + result["results"]:
            self.assertEqual(len(row["samples"]), 2 * row["existing"]["N"])
            blocks = {record["block_id"] for record in row["samples"]}
            for block in blocks:
                self.assertEqual(sum(record["block_id"] == block for record in row["samples"]), 20)
            self.assertEqual(set(row["samples"][0]), {"block_id", "pair_index", "class", "elapsed_ms", "acquisition_order"})
        safe = json.dumps(result)
        self.assertNotIn("@", safe)
        self.assertNotIn("10.0.", safe)
        connection.close.assert_called_once()

    def test_login_only_execution_and_bias_suppresses_candidate(self) -> None:
        connection = SimpleNamespace(close=mock.Mock())
        stack = SimpleNamespace(state={"METRILARK_LIVE_API_PORT": "12345"}, origin="https://app.test")
        seen = []
        def sample(conn: object, origin: str, operation: str, email: str, ip: str) -> float:
            seen.append(operation)
            return 3
        stats = {"existing": {"N": 1000}, "nonexisting": {"N": 1000},
                 "classification": "fail", "shifts": intervals((6, 7), (0, 1))}
        seed = mock.Mock()
        drain = mock.Mock()
        with mock.patch.dict(E["execute"].__globals__, seed=seed, sample=sample,
                             statistics=lambda *args, **kwargs: dict(stats), drain_outbox=drain), \
             mock.patch("http.client.HTTPConnection", return_value=connection), mock.patch("builtins.print"):
            result = E["execute"](stack, {}, 1000, 10, operations=("login",))
        self.assertEqual(seen, ["login"] * 3280)
        self.assertEqual(seed.call_args.args[-1], ("login",))
        self.assertEqual(drain.call_count, 4)
        self.assertEqual(result["operations"], ["login"])
        self.assertEqual(len(result["aa_results"]), 3)
        self.assertEqual(len(result["results"]), 1)
        row = result["results"][0]
        self.assertEqual(row["ab_classification"], "fail")
        self.assertEqual(row["classification"], "inconclusive")
        self.assertEqual(row["classification_reason"], "A/A bias")
        self.assertEqual(result["classification"], "inconclusive")
        self.assertNotIn("candidate_finding", row)

    def test_login_only_seed_has_no_other_operation_rows(self) -> None:
        stack = SimpleNamespace(sql=mock.Mock(side_effect=["0", "", ""]), wait_outbox_quiet=mock.Mock())
        source = SimpleNamespace(user_id="fixture", email="source@example.test")
        person = mock.Mock(return_value=source)
        E["seed"](stack, {"person": person, "fixture_uuid": lambda value: value,
                           "REDACTOR": SimpleNamespace(remember=mock.Mock())}, "tag", 1000, 10, ("login",))
        self.assertEqual(person.call_count, 1)
        statements = " ".join(call.args[0] for call in stack.sql.call_args_list)
        self.assertIn("en-tag-login-warmup-", statements)
        self.assertIn("generate_series(0,9)", statements)
        self.assertIn("generate_series(0,999)", statements)
        self.assertNotIn("register", statements)
        self.assertNotIn("recovery", statements)

    def test_invalid_status_counts_and_exception_redaction(self) -> None:
        calls = 0
        def sample(*args: object) -> float:
            nonlocal calls
            calls += 1
            if calls == 2:
                raise E["InvalidRun"]("http-status", operation="login", status=429)
            return 3
        connection = SimpleNamespace(close=mock.Mock())
        stack = SimpleNamespace(state={"METRILARK_LIVE_API_PORT": "12345"}, origin="https://app.test")
        with mock.patch.dict(E["execute"].__globals__, seed=lambda *args: None, sample=sample), \
             mock.patch("http.client.HTTPConnection", return_value=connection):
            with self.assertRaises(E["InvalidRun"]) as caught:
                E["execute"](stack, {}, 1000, 10)
        result = E["invalid_result"](caught.exception, {})
        self.assertEqual(result["classification"], "invalid-run")
        self.assertEqual(result["invalid"]["http_status"], 429)
        self.assertEqual(sum(result["invalid"]["completed_counts"]["aa1"]["login"]["warmup"].values()), 1)
        self.assertEqual(result["results"], [])
        fallback = E["invalid_result"](RuntimeError("cookie=secret; address@example.test"), {})
        self.assertNotIn("secret", json.dumps(fallback))
        self.assertNotIn("@", json.dumps(fallback))
        connection.close.assert_called_once()

    def test_bounded_outbox_drain(self) -> None:
        self.assertEqual(E["drain_budget"](2000, 1), 2060)
        queue = iter(("3", "2", "0"))
        with mock.patch("time.monotonic", side_effect=(0, 0, 1, 2)), mock.patch("time.sleep") as sleep:
            E["drain_outbox"](SimpleNamespace(sql=lambda query: next(queue)), 1)
        self.assertEqual(sleep.call_count, 2)
        with mock.patch("time.monotonic", side_effect=(0, 0, 62)):
            with self.assertRaises(E["InvalidRun"]):
                E["drain_outbox"](SimpleNamespace(sql=lambda query: "1"), 1)

    def test_login_spacing_is_outside_timer_and_statuses_are_not_retried(self) -> None:
        events = []
        class Connection:
            status = 401
            def request(self, *args: object, **kwargs: object) -> None:
                events.append("request")
            def getresponse(self) -> object:
                return SimpleNamespace(status=self.status, read=lambda: b'{"code":"invalid_credentials"}',
                                       getheader=lambda name: "no-store")
        def timer() -> float:
            events.append("timer")
            return len(events) * .001
        with mock.patch.dict(E["sample"].__globals__, time=SimpleNamespace(perf_counter=timer, sleep=lambda delay: events.append("sleep"))):
            E["sample"](Connection(), "https://app.test", "login", "x@example.test", "10.0.0.1")
            self.assertEqual(events, ["timer", "request", "timer", "sleep"])
            for status in (429, 503):
                connection = Connection()
                connection.status = status
                with self.assertRaisesRegex(E["InvalidRun"], f"HTTP {status}"):
                    E["sample"](connection, "https://app.test", "login", "x@example.test", "10.0.1.1")


if __name__ == "__main__":
    unittest.main()
