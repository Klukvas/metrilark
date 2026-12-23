"""Offline tests: the raw/quarantine canary proves arrival before it trusts an absence."""
import contextlib
import importlib.util
import io
import json
import re
import sys
import time
import unittest
import urllib.parse
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

CI = Path(__file__).resolve().parents[1]


def load(name):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, CI / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


raw = load("privacy_canary_raw")
canary = load("privacy_canary")

CONTROL = "control.0123456789abcdef"
MARKER = "node/111.222.333"
NEEDLES = {"sdk": MARKER[::-1], "email": "canary.0123@example.test"[::-1]}
LANES = raw.Lanes(events_raw=("privacy-aaaaaaaaaaaaaaaa", "privacy-bbbbbbbbbbbbbbbb"),
                  events_raw_staging=("privacy-cccccccccccccccc",),
                  quarantine=("privacy-quarantine-dddddddddddddddd",))


class FakeWarehouse:
    """ClickHouse as the canary queries it: rows as text, searched literally and percent-decoded."""

    def __init__(self, tables=None):
        self.tables = tables if tables is not None else {table: [] for table in LANES.expected()}
        self.sent = []

    @classmethod
    def clean(cls, lanes=LANES, control=CONTROL):
        return cls({table: [cls.row(event_id, control) for event_id in sorted(ids)]
                    for table, ids in lanes.expected().items()})

    @staticmethod
    def row(event_id, control=CONTROL, **extra):
        return {"event_id": event_id, "text": json.dumps({"event_id": event_id, "properties": {"plan": control}, **extra})}

    def __call__(self, query, params=None, settings=None):
        params = params or {}
        self.sent.append((query, dict(params)))
        table = re.search(r"FROM (\w+)", query)[1]
        rows = self.tables[table]
        if "ids" in params:
            ids = set(re.findall(r"'([^']*)'", params["ids"]))
            rows = [row for row in rows if row["event_id"] in ids]
        if query.startswith("SELECT DISTINCT event_id"):
            return "\n".join(sorted({row["event_id"] for row in rows}))
        needle = params["r"][::-1]
        return str(len({row["event_id"] for row in rows
                        if needle in row["text"] or needle in urllib.parse.unquote(row["text"])}))


def run(warehouse, *, alive=lambda: True, seconds=0):
    results = canary.Results()
    with contextlib.redirect_stdout(io.StringIO()):
        raw.check_raw_and_quarantine(results, warehouse, LANES, NEEDLES, CONTROL, alive=alive, seconds=seconds)
    return results.failures


class PositiveControlTests(unittest.TestCase):
    def test_clean_cycle_passes(self):
        self.assertEqual(run(FakeWarehouse.clean()), [])

    def test_nothing_arrived_fails_every_table_instead_of_passing_vacuously(self):
        failures = run(FakeWarehouse())
        for table in LANES.expected():
            self.assertIn(f"{table}: exactly its canary rows arrived (positive control)", failures)
            self.assertIn(f"{table}: retained control found in every canary row, the search works", failures)

    def test_a_missing_lane_fails_only_that_table(self):
        warehouse = FakeWarehouse.clean()
        warehouse.tables["quarantine"] = []
        self.assertEqual(run(warehouse), [
            "quarantine: exactly its canary rows arrived (positive control)",
            "quarantine: retained control found in every canary row, the search works"])

    def test_quarantine_twin_mapped_into_raw_fails_both_lanes(self):
        warehouse = FakeWarehouse.clean()
        twin = LANES.quarantine[0]
        warehouse.tables["events_raw"].append(FakeWarehouse.row(twin))
        warehouse.tables["quarantine"] = []
        failures = run(warehouse)
        self.assertIn("events_raw: exactly its canary rows arrived (positive control)", failures)
        self.assertIn("quarantine: exactly its canary rows arrived (positive control)", failures)

    def test_a_search_that_cannot_find_the_retained_control_fails(self):
        warehouse = FakeWarehouse.clean(control="something-else")
        failures = run(warehouse)
        for table in LANES.expected():
            self.assertIn(f"{table}: retained control found in every canary row, the search works", failures)

    def test_a_dead_worker_fails_without_waiting_out_the_deadline(self):
        started = time.monotonic()
        failures = run(FakeWarehouse(), alive=lambda: False, seconds=60)
        self.assertLess(time.monotonic() - started, 5)
        self.assertIn("worker: still running after the canary cycle", failures)


class LeakTests(unittest.TestCase):
    def test_marker_in_any_table_fails_that_table(self):
        for table in LANES.expected():
            with self.subTest(table=table):
                warehouse = FakeWarehouse.clean()
                event_id = sorted(LANES.expected()[table])[0]
                warehouse.tables[table][0] = FakeWarehouse.row(event_id, path=f"/p?sdk={MARKER}")
                self.assertEqual(run(warehouse), [f"{table}: raw classes absent (sdk)"])

    def test_percent_encoded_marker_and_rows_of_other_events_are_searched(self):
        warehouse = FakeWarehouse.clean()
        warehouse.tables["quarantine"].append(
            FakeWarehouse.row("unrelated-event-0001", payload=urllib.parse.quote(MARKER, safe="")))
        self.assertEqual(run(warehouse), ["quarantine: raw classes absent (sdk)"])

    def test_searches_send_only_reversed_needles(self):
        warehouse = FakeWarehouse.clean()
        run(warehouse)
        sent = json.dumps(warehouse.sent)
        for needle in NEEDLES.values():
            self.assertNotIn(needle[::-1], sent)
        self.assertNotIn(CONTROL, sent)
        self.assertTrue(all(raw.ROW_MATCHES in query for query, params in warehouse.sent if "r" in params))


class HarnessTests(unittest.TestCase):
    fixture = SimpleNamespace(nodes=SimpleNamespace(port=15433, standby="standby"), cluster=SimpleNamespace(port=15432))

    def test_worker_runs_under_deployment_roles_on_the_fixture_and_its_own_stream(self):
        with mock.patch.dict(raw.os.environ, {"METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD": "fixture-only"}):
            env = raw.worker_environment(self.fixture, "privacy-canary-1", 15434)
        expected = {"JOURNAL_WORKER_DB": ("15433", "worker_reader"), "JOURNAL_LEDGER_DB": ("15433", "ledger_journal"),
                    "JOURNAL_MAINT_DB": ("15433", "journal_maint"), "JOURNAL_MAINT_STANDBY_DB": ("15434", "journal_maint"),
                    "CONTROL_DB": ("15432", "cp_janitor"), "COLLECTOR_DB": ("15432", "cp_collector"),
                    "LEDGER_DB": ("15432", "ledger_writer"), "DELETION_RUNNER_DB": ("15432", "cp_deletion_runner")}
        for section, (port, user) in expected.items():
            with self.subTest(section=section):
                self.assertEqual((env[f"METRILARK__{section}__PORT"], env[f"METRILARK__{section}__USER"]), (port, user))
        self.assertEqual((env["METRILARK__CLICKHOUSE__USER"], env["METRILARK__CLICKHOUSE__PASSWORD"]), ("worker", "fixture-only"))
        self.assertEqual(env["METRILARK__PROCESSING__STREAM"], "privacy-canary-1")

    def test_worker_gets_every_bucket_it_builds_at_start_in_an_explicit_test_environment(self):
        """The worker refuses an http bucket unless ENV is development or test,
        and a missing exports or lifecycle_copy section stops it at start."""
        with mock.patch.dict(raw.os.environ, {"METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD": "fixture-only"}):
            env = raw.worker_environment(self.fixture, "privacy-canary-1", 15434)
        self.assertEqual(env["METRILARK__ENV"], "test")
        for section in ("EXPORTS", "LIFECYCLE_COPY"):
            for key in ("ENDPOINT", "BUCKET", "REGION", "ACCESS_KEY_ID__VALUE", "SECRET_ACCESS_KEY__VALUE"):
                with self.subTest(section=section, key=key):
                    self.assertTrue(env[f"METRILARK__{section}__{key}"])

    def test_early_exit_shows_the_code_and_a_clean_tail_only(self):
        lines = [f"line {index}\n" for index in range(raw.EXIT_TAIL_LINES + 5)]
        self.assertEqual(raw.early_exit_report(None, lines, output_is_clean=True), [])
        report = raw.early_exit_report(78, lines, output_is_clean=True)
        self.assertEqual(report[0], "worker exited with code 78 before the canary cycle ended")
        self.assertEqual(report[1:], [f"  worker| line {index}" for index in range(5, raw.EXIT_TAIL_LINES + 5)])
        withheld = raw.early_exit_report(78, lines, output_is_clean=False)
        self.assertEqual(len(withheld), 2)
        self.assertFalse(any("line" in entry for entry in withheld))

    def test_worker_without_its_clickhouse_password_refuses_to_start(self):
        with mock.patch.dict(raw.os.environ, {"METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD": ""}), \
                self.assertRaises(RuntimeError):
            raw.worker_environment(self.fixture, "privacy-canary-1", 15434)

    def test_quarantine_twin_copies_one_real_row_with_unmappable_config_version(self):
        source = "privacy-0123456789abcdef"
        seen = []

        def psql(sql):
            seen.append(sql)
            return re.search(r"'(privacy-quarantine-[0-9a-f]+)'", sql)[1]

        twin = raw.plant_quarantine_twin(SimpleNamespace(psql=psql), source)
        self.assertRegex(twin, r"^privacy-quarantine-[0-9a-f]{32}$")
        self.assertIn(f"reverse('{source[::-1]}')", seen[0])
        self.assertNotIn(source, seen[0])
        self.assertIn("'{config_version}', '4294967296'::jsonb", seen[0])
        with self.assertRaises(RuntimeError):
            raw.plant_quarantine_twin(SimpleNamespace(psql=lambda sql: ""), source)

    def test_event_ids_reaching_sql_are_generated_shapes_only(self):
        for bad in ("short", "privacy-'); DROP TABLE x; --", "x" * 65):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                raw.id_array((bad,))


if __name__ == "__main__":
    unittest.main()
