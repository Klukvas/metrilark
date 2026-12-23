"""Offline contracts for the shared real-ingest fixture (no Docker)."""
import importlib.util
import io
import json
import sys
import unittest
from contextlib import ExitStack, nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

SPEC = importlib.util.spec_from_file_location("ingest_fixture", Path(__file__).resolve().parents[1] / "ingest_fixture.py")
fixture = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = fixture
SPEC.loader.exec_module(fixture)


class FixtureTests(unittest.TestCase):
    def test_browser_event_hash_matches_the_pinned_rust_vector(self):
        self.assertEqual(fixture.event_lock_hash("90000000-0000-4000-8000-000000000001", "0123456789abcdef"),
                         -3_300_971_146_400_961_340)

    def test_browser_tenant_uses_seed_database_and_quotes_public_id(self):
        environment = "90000000-0000-4000-8000-000000000001"
        organization = "90000000-0000-4000-8000-000000000002"
        cluster = SimpleNamespace(command=MagicMock(return_value=["psql"]))
        instance = fixture.IngestFixture(object(), {"normal": {"public_id": "synthetic'public"}}, (), object(), cluster, {})
        with patch.object(fixture, "sibling", return_value=SimpleNamespace(DATABASE="owned_cp")), \
                patch.object(fixture.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=f"{environment}\t{organization}\n")) as run:
            self.assertEqual(instance.browser_tenant(), (environment, organization))
        cluster.command.assert_called_once_with(database="owned_cp")
        self.assertIn("--set=public_id=synthetic'public", run.call_args.args[0])
        self.assertIn("k.value=:'public_id'", run.call_args.kwargs["input"])

    def test_browser_lock_confirms_ownership_before_yield_and_releases_on_error(self):
        process = SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO("123\n"), stderr=io.StringIO(),
                                  poll=lambda: None, wait=MagicMock(), kill=MagicMock())
        nodes = SimpleNamespace(primary="owned-primary", psql=MagicMock(return_value="t"))
        instance = fixture.IngestFixture(object(), {}, (), nodes, object(), {})
        with patch.object(fixture.IngestFixture, "browser_tenant", return_value=("90000000-0000-4000-8000-000000000001", "unused")), \
                patch.object(fixture, "sibling", return_value=SimpleNamespace(DATABASE="owned_journal")), \
                patch.object(fixture.subprocess, "Popen", return_value=process) as popen, \
                patch.object(fixture.select, "select", return_value=([process.stdout], [], [])):
            with self.assertRaisesRegex(RuntimeError, "browser failed"):
                with instance.browser_event_lock("90000000-0000-4000-8000-000000000003"):
                    self.assertIn("pid=123", nodes.psql.call_args.args[0])
                    self.assertIn("PERFORM pg_advisory_xact_lock", process.stdin.getvalue())
                    self.assertIn("idle_in_transaction_session_timeout='165000ms'", process.stdin.getvalue())
                    self.assertIn("owned-primary", popen.call_args.args[0])
                    raise RuntimeError("browser failed")
        self.assertTrue(process.stdin.closed)
        process.wait.assert_called_once_with(timeout=10)

    def test_browser_lock_never_yields_without_ownership(self):
        process = SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO("123\n"), stderr=io.StringIO(),
                                  poll=lambda: None, wait=MagicMock(), kill=MagicMock())
        instance = fixture.IngestFixture(object(), {}, (), SimpleNamespace(primary="owned", psql=lambda _: "f"), object(), {})
        with patch.object(fixture.IngestFixture, "browser_tenant", return_value=("90000000-0000-4000-8000-000000000001", "unused")), \
                patch.object(fixture, "sibling", return_value=SimpleNamespace(DATABASE="owned_journal")), \
                patch.object(fixture.subprocess, "Popen", return_value=process), \
                patch.object(fixture.select, "select", return_value=([process.stdout], [], [])):
            with self.assertRaisesRegex(RuntimeError, "ownership"):
                with instance.browser_event_lock("90000000-0000-4000-8000-000000000003"):
                    self.fail("unconfirmed lock yielded")
        self.assertTrue(process.stdin.closed)

    def key_share(self, *, second_limited=True, failed_browser=False, failed_insert=False, sql=None):
        sql = [] if sql is None else sql
        def query(statement):
            sql.append(statement)
            if failed_insert and statement.startswith("INSERT"):
                raise RuntimeError("INSERT outcome unknown")
            if "min(hour_utc)" in statement:
                return "2026-12-01 05:00:00+00"
            return "f" if "SELECT EXISTS" in statement else ""
        ports = SimpleNamespace(ingest=1, ingest_b=2)
        instance = fixture.IngestFixture(ports, {"normal": {"public_id": "synthetic"}}, (),
                                         SimpleNamespace(psql=query), object(), {})
        def answer(port, *_args, **_kwargs):
            limited = port == 1 or second_limited
            return SimpleNamespace(status=429 if limited else 202, headers={"retry-after": "60"},
                                   json=lambda: {"code": "rate_limited", "scope": "organization"})
        with patch.object(fixture.IngestFixture, "browser_tenant", return_value=("unused", "90000000-0000-4000-8000-000000000002")), \
                patch.object(fixture, "request", side_effect=answer) as request, \
                patch.object(fixture, "wait_for", side_effect=lambda predicate, _: predicate()):
            with instance.browser_key_share():
                self.assertEqual([call.args[0] for call in request.call_args_list], [1, 2])
                if failed_browser:
                    raise RuntimeError("browser failed")
        return sql

    def test_browser_key_share_uses_normal_budget_and_removes_only_its_row(self):
        sql = self.key_share()
        keys = (1_288_490_188 + 224) // 225
        self.assertGreaterEqual(225 * keys * 1000 // 1_288_490_188, 1000)
        self.assertLess(225 * (keys - 1), 1_288_490_188)
        self.assertIn(str(keys), sql[-2])
        self.assertIn("DELETE FROM journal.key_usage", sql[-1])
        self.assertIn(f"AND keys={keys}", sql[-1])

    def test_browser_key_share_requires_both_upstreams(self):
        sql = []
        with self.assertRaisesRegex(RuntimeError, "both upstreams"):
            self.key_share(second_limited=False, sql=sql)
        self.assert_key_share_deleted(sql)

    def test_browser_key_share_releases_on_browser_failure(self):
        sql = []
        with self.assertRaisesRegex(RuntimeError, "browser failed"):
            self.key_share(failed_browser=True, sql=sql)
        self.assert_key_share_deleted(sql)

    def test_browser_key_share_cleans_unknown_insert_outcome(self):
        sql = []
        with self.assertRaisesRegex(RuntimeError, "INSERT outcome unknown"):
            self.key_share(failed_insert=True, sql=sql)
        self.assert_key_share_deleted(sql)

    def assert_key_share_deleted(self, sql):
        self.assertEqual(sql[-1], "DELETE FROM journal.key_usage WHERE "
                         "organization_id='90000000-0000-4000-8000-000000000002' "
                         "AND hour='2026-12-01T05:00:00+00:00'::timestamptz AND kind=1 AND keys=5726624")

    def test_event_race_count_keeps_specific_503_reason_separate_per_upstream(self):
        ports = SimpleNamespace(ingest_ops=11, ingest_ops_b=12)
        instance = fixture.IngestFixture(ports, {}, (), object(), object(), {})
        def metrics(port, *_args, **kwargs):
            self.assertFalse(kwargs["tls"])
            body = ('# TYPE ingest_responses_total counter\n'
                    'ingest_responses_total{reason="lsn_barrier",status="503"} 91\n'
                    'ingest_responses_total{reason="event_id_race",status="202"} 92\n'
                    f'ingest_responses_total{{status="503",reason="event_id_race"}} {port - 10}\n')
            return SimpleNamespace(status=200, body=body.encode())
        with patch.object(fixture, "request", side_effect=metrics) as request:
            self.assertEqual(instance.browser_event_race_count(11), 1)
            self.assertEqual(instance.browser_event_race_count(12), 2)
        self.assertEqual([call.args[0] for call in request.call_args_list], [11, 12])

    def test_event_race_count_allows_lazy_series_but_requires_response_metrics(self):
        instance = fixture.IngestFixture(SimpleNamespace(ingest_ops=11, ingest_ops_b=12),
                                         {}, (), object(), object(), {})
        with patch.object(fixture, "request", return_value=SimpleNamespace(
                status=200, body=b'# TYPE ingest_responses_total counter\n'
                                 b'ingest_responses_total{status="202",reason="ok"} 3\n')):
            self.assertEqual(instance.browser_event_race_count(11), 0)
        with patch.object(fixture, "request", return_value=SimpleNamespace(status=200, body=b"")):
            with self.assertRaisesRegex(RuntimeError, "missing real ingest"):
                instance.browser_event_race_count(11)

    def test_event_race_count_rejects_invalid_values(self):
        instance = fixture.IngestFixture(SimpleNamespace(ingest_ops=11, ingest_ops_b=12),
                                         {}, (), object(), object(), {})
        for value in ("NaN", "-1", "1.5"):
            with self.subTest(value=value), patch.object(fixture, "request", return_value=SimpleNamespace(
                    status=200, body=('# TYPE ingest_responses_total counter\n'
                                      f'ingest_responses_total{{status="503",reason="event_id_race"}} {value}\n').encode())):
                with self.assertRaisesRegex(RuntimeError, "invalid event_id_race"):
                    instance.browser_event_race_count(11)

    def test_seed_opt_in_overrides_inherited_environment_in_both_modes(self):
        nodes = SimpleNamespace(psql=lambda _query: "epoch")
        e3 = SimpleNamespace(TwoNode=lambda: nullcontext(nodes), migrate=lambda _nodes: None)
        real_path = SimpleNamespace(
            DATABASE="owned_cp",
            control_plane=lambda: SimpleNamespace(
                port=1, close=lambda: None, command=lambda **_kwargs: ["psql"]),
            parse_summary=lambda _stdout: (1, 0, 0, 0))
        ports = SimpleNamespace(ingest=1, ingest_ops=2, ingest_b=3, ingest_ops_b=4)

        def seed(command, **kwargs):
            # sdk_release INSERT uses cluster.command (no cargo env).
            if kwargs.get("env") is None or "METRILARK_EDGE_TENANTS_FILE" not in kwargs.get("env", {}):
                self.assertEqual(command, ["psql"])
                self.assertIn("sdk_release", kwargs.get("input", ""))
                return SimpleNamespace(returncode=0, stdout="", stderr="")
            env = kwargs["env"]
            names = ["normal", "paused", "deleting"]
            if env.get("METRILARK_EDGE_BODY_TENANTS") == "1":
                names += [f"body_{index}" for index in range(10)]
            path = Path(env["METRILARK_EDGE_TENANTS_FILE"])
            with path.open("x") as output:
                path.chmod(0o600)
                json.dump({name: {"public_id": f"public-{name}", "backend_secret": f"fixture-{name}"}
                           for name in names}, output)
            return SimpleNamespace(returncode=0, stdout="seed passed")

        for opted_in in (False, True):
            with self.subTest(body_budget=opted_in), \
                    patch.dict(fixture.os.environ, {"METRILARK_EDGE_BODY_TENANTS": "1", "CI_BIN_DIR": "target/debug"}), \
                    patch.object(fixture, "sibling", side_effect=lambda name: e3 if name == "journal_e3" else real_path), \
                    patch.object(fixture.os, "link"), \
                    patch.object(fixture, "ingest_environment", return_value={"METRILARK_EDGE_BODY_TENANTS": "1"}), \
                    patch.object(fixture.subprocess, "run", side_effect=seed) as seeded, \
                    patch.object(fixture, "RealProcess", side_effect=lambda *_args: SimpleNamespace(stop=lambda: None)), \
                    ExitStack() as resources:
                actual = fixture._setup(resources, ports, "127.0.0.1", body_budget=opted_in)
                self.assertEqual(len(actual.tenants), 13 if opted_in else 3)
                self.assertEqual(len(actual.body_tenants), 10 if opted_in else 0)
                tenant_seed = next(
                    call for call in seeded.call_args_list
                    if call.kwargs.get("env") and "METRILARK_EDGE_TENANTS_FILE" in call.kwargs["env"])
                self.assertEqual(tenant_seed.kwargs["env"]["METRILARK_EDGE_BODY_TENANTS"],
                                 "1" if opted_in else "0")
                self.assertTrue(any(
                    "sdk_release" in (call.kwargs.get("input") or "")
                    for call in seeded.call_args_list))

    def test_stack_cleans_resources_when_consumer_raises(self):
        stopped = []

        def setup(resources, ports, bind, *, body_budget=False):
            self.assertFalse(body_budget)
            resources.callback(stopped.append, "databases")
            resources.callback(stopped.append, "ingest")
            return SimpleNamespace()

        with patch.object(fixture, "preflight"), patch.object(fixture, "_setup", side_effect=setup):
            with self.assertRaisesRegex(RuntimeError, "consumer"):
                with fixture.stack(ports=object(), ready=False):
                    raise RuntimeError("consumer")
        self.assertEqual(stopped, ["ingest", "databases"])

    def test_preflight_failure_never_starts_resources(self):
        with patch.object(fixture, "preflight", side_effect=RuntimeError("Caddy absent")), patch.object(fixture, "_setup") as setup:
            with self.assertRaisesRegex(RuntimeError, "Caddy absent"):
                with fixture.stack(ports=object()):
                    pass
        setup.assert_not_called()

    def test_setup_failure_cleans_already_registered_resources(self):
        stopped = []

        def setup(resources, ports, bind, *, body_budget=False):
            self.assertFalse(body_budget)
            resources.callback(stopped.append, "database")
            raise RuntimeError("seed failed")

        with patch.object(fixture, "preflight"), patch.object(fixture, "_setup", side_effect=setup):
            with self.assertRaisesRegex(RuntimeError, "seed failed"):
                with fixture.stack(ports=object()):
                    pass
        self.assertEqual(stopped, ["database"])

    def test_journal_readback_scans_all_columns_and_decodes_payload(self):
        nodes = SimpleNamespace(psql=lambda sql: json.dumps([{"event_id": "control", "payload": "\\x6162", "future_column": "needle"}]))
        instance = fixture.IngestFixture(object(), {}, (), nodes, object(), {})
        self.assertEqual(instance.journal_rows(("control",))[0]["future_column"], "needle")
        self.assertEqual(instance.journal_rows(("control",))[0]["decoded_payload"], "ab")

    def test_journal_filter_is_reversed_and_sql_quoted(self):
        sql = []
        nodes = SimpleNamespace(psql=lambda query: sql.append(query) or "[]")
        instance = fixture.IngestFixture(object(), {}, (), nodes, object(), {})
        instance.journal_rows(("quote'event",))
        self.assertNotIn("quote'event", sql[0])
        self.assertIn("reverse(", sql[0])
        self.assertIn("tneve''etouq", sql[0])

    def test_business_key_readback_scans_all_columns_by_original_event_id(self):
        sql = []
        row = {"original_event_id": "control", "bk_tag": "\\x" + "00" * 16, "future_column": "needle"}
        nodes = SimpleNamespace(psql=lambda query: sql.append(query) or json.dumps([row]))
        instance = fixture.IngestFixture(object(), {}, (), nodes, object(), {})
        self.assertEqual(instance.business_key_rows(("quote'event",)), [row])
        self.assertIn("journal.dedup_business_key", sql[0])
        self.assertIn("original_event_id IN (reverse('tneve''etouq'))", sql[0])
        self.assertNotIn("quote'event", sql[0])

    def test_concurrent_quota_burst_bounds_accepted_by_trial_tolerance_for_n_live_2(self):
        # ADR-0004 §2: trial overshoot ≤ 4000; n_live=2 derivation ≈ 2420 < 4000.
        control = []
        journal = []
        answers = []
        for index in range(40):
            status = 202 if index < 18 else 429
            body = {"results": [{"status": "accepted"}]} if status == 202 else {"code": "quota_exceeded"}
            answers.append(SimpleNamespace(status=status, json=lambda body=body: body,
                                           headers={"retry-after": "300"}))
        ports = SimpleNamespace(ingest=11, ingest_b=12)
        processes = (SimpleNamespace(stop=MagicMock()), SimpleNamespace(stop=MagicMock()))
        usage = {"value": 0}

        def nodes_psql(query):
            journal.append(query)
            if "quota_usage" in query:
                return str(usage["value"])
            return "0"

        def control_sql(sql, *, role="postgres"):
            control.append(sql)
            if "organization_id" in sql and "SELECT" in sql:
                return "90000000-0000-4000-8000-000000000099"
            return ""

        instance = fixture.IngestFixture(
            ports,
            {"paused": {"public_id": "paused-public", "backend_secret": "paused-secret"},
             "normal": {"public_id": "n", "backend_secret": "n"},
             "deleting": {"public_id": "d", "backend_secret": "d"}},
            processes, SimpleNamespace(psql=nodes_psql), object(), {})
        probe = {"n": 0}

        def post_upstream(port, body, *, key=None):
            probe["n"] += 1
            if probe["n"] <= 2:
                return SimpleNamespace(status=202, json=lambda: {"results": [{"status": "accepted"}]},
                                       headers={})
            answer = answers.pop(0) if answers else SimpleNamespace(
                status=429, json=lambda: {"code": "quota_exceeded"}, headers={"retry-after": "300"})
            if answer.status == 202:
                usage["value"] += 1
            return answer

        with patch.object(fixture.IngestFixture, "control_sql", side_effect=control_sql), \
                patch.object(fixture.IngestFixture, "organization_id",
                             return_value="90000000-0000-4000-8000-000000000099"), \
                patch.object(fixture.IngestFixture, "unpause_public",
                             side_effect=lambda _public_id: control.append("unpause")), \
                patch.object(fixture.IngestFixture, "set_included_events",
                             side_effect=lambda organization_id, included: control.append(f"included={included}")), \
                patch.object(fixture.IngestFixture, "post_upstream", side_effect=post_upstream), \
                patch.object(fixture.time, "sleep"), \
                patch.object(fixture, "wait_for", side_effect=lambda predicate, _: predicate()):
            result = instance.concurrent_quota_burst(stop_events=20, burst_per_port=20, plan_cache_seconds=0)
        self.assertEqual(result["trial_tolerance"], 4_000)
        self.assertLessEqual(result["accepted"], 20 + 4_000)
        self.assertGreater(result["quota_exceeded"], 0)
        processes[1].stop.assert_called_once()
        self.assertIn("included=20", control)


if __name__ == "__main__":
    unittest.main()
