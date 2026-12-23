"""The journal wait-event probe of the load harness, offline: parsing, the session, failures, the SQL it sends.

What the samples mean is wait_analysis_test.py."""
from __future__ import annotations

import importlib.util
import io
import json
import re
import subprocess
import sys
import tempfile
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


probe = load("metrilark_load_wait_probe", HERE / "wait_probe.py")
run = load("metrilark_load_run", HERE / "run.py")


def sample(at: float, *entries: list) -> str:
    return json.dumps({"at": at, "a": [list(entry) for entry in entries],
                       "r": [["journal_standby", "streaming", "sync", 0.001, 0.002, 0.003]],
                       "w": [10, 1000, 0], "io": [5, 1.5, 5, 2.5]})


class Sql(unittest.TestCase):
    def test_no_statement_text_pids_addresses_or_user_names_are_selected(self) -> None:
        sql = probe.SAMPLE_SQL
        for forbidden in ("query", "client_addr", "client_hostname", "client_port", "usename", "backend_xid",
                          "backend_xmin", "datname"):
            self.assertNotIn(forbidden, sql)
        # pid only filters the probe's own session out; it is never in a select list.
        self.assertEqual(re.findall(r"\bpid\b", sql), ["pid"])
        self.assertIn("WHERE s.pid <> pg_backend_pid()", sql)
        self.assertIn("GROUP BY 1, 2, 3, 4", sql)

    def test_one_session_runs_the_query_under_watch_with_a_bounded_count(self) -> None:
        script = probe.watch_script(2100.0)
        self.assertTrue(script.startswith(probe.SAMPLE_SQL))
        self.assertTrue(script.endswith(" \\watch i=0.1 c=21000\n"))
        command = probe.psql_command(["docker", "compose"], "journal", "metrilark-load-waits-x")
        self.assertEqual(command[:6], ["docker", "compose", "exec", "-T", "-e", "PGAPPNAME=metrilark-load-waits-x"])
        self.assertNotIn("-c", command)

    def test_the_application_name_is_checked_before_it_reaches_sql(self) -> None:
        name = probe.application_name("steady_500--20261222T143843Z-dfc1")
        self.assertEqual(name, "metrilark-load-waits-steady_500--20261222t143843z-dfc1")
        self.assertLessEqual(len(name), 63)
        self.assertIn(f"application_name = '{name}'", probe.terminate_sql(name))
        with self.assertRaises(ValueError):
            probe.application_name("x'; DROP TABLE y; --")


class Parsing(unittest.TestCase):
    def test_lines_and_aggregation(self) -> None:
        line = sample(1.0, ["writer", "active", "IPC", "SyncRep", 6], ["writer", "active", "LWLock", "WALWrite", 2],
                      ["writer", "idle", "Client", "ClientRead", 2], ["other", "active", "IPC", "SyncRep", 3],
                      ["checkpointer", None, "Activity", "CheckpointerMain", 1],
                      ["writer", "idle in transaction", None, None, 1])
        parsed = probe.analysis.sample_of(probe.parse_line(line))
        self.assertEqual(parsed.waits, {"commit path": {"IPC:SyncRep": 6, "LWLock:WALWrite": 2}})
        self.assertEqual((parsed.writers, parsed.working), (11, 8))
        for noise in ("", "   ", "(10 rows)", "{not json", json.dumps({"a": []}), "[1, 2]"):
            self.assertIsNone(probe.parse_line(noise), noise)


class FakeProcess:
    def __init__(self, lines: list[str], exit_code: int | None = None) -> None:
        self.stdin, self.stdout = io.StringIO(), io.StringIO("".join(f"{line}\n" for line in lines))
        self.exit_code, self.terminated = exit_code, False

    def poll(self) -> int | None:
        return self.exit_code

    def terminate(self) -> None:
        self.terminated = True

    def wait(self, timeout: float) -> int:
        return 0


class Session(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.run_dir = Path(folder.name)

    def run_probe(self, process, sql=None) -> tuple[dict, list[str]]:
        started = probe.Probe(lambda: (["psql"], "metrilark-load-waits-x"), self.run_dir, 10.0,
                              popen=lambda *args, **kwargs: process).start()
        if started.reader is not None:
            started.reader.join(timeout=5)
        sent: list[str] = []
        summary = started.stop(sql if sql is not None else sent.append)
        return summary, sent

    def test_samples_are_kept_thinned_and_summarised_and_the_session_is_ended(self) -> None:
        lines = [sample(100.0 + index / 10, ["writer", "active", "IPC", "SyncRep", 9]) for index in range(40)]
        process = FakeProcess(["", *lines])
        summary, sent = self.run_probe(process)
        self.assertTrue(process.terminated)
        self.assertEqual(sent, [probe.terminate_sql("metrilark-load-waits-x")])
        self.assertTrue(process.stdin.closed)
        self.assertEqual(summary["samples"], 40)
        self.assertEqual(summary["missing"], [])
        self.assertEqual(summary["stalls"][0]["dominant"], "IPC:SyncRep")
        self.assertEqual(summary["wal_fsync"], {"intervals": 0}, "the WAL rows are kept with each snapshot")
        self.assertEqual(summary["replication"], {"flush_lag_max_s": 0.002, "sync_states": ["sync"]})
        rows = [json.loads(line) for line in (self.run_dir / probe.WAITS_FILE).read_text().splitlines()]
        self.assertEqual(len(rows), 40)
        self.assertEqual(sum(1 for row in rows if "r" in row), 2, "replication kept every 3 s")

    def test_a_failure_is_missing_never_an_exception(self) -> None:
        def refuse(*args, **kwargs):
            raise OSError("no docker")

        started = probe.Probe(lambda: (["psql"], "metrilark-load-waits-x"), self.run_dir, 10.0,
                              popen=refuse).start()
        self.assertEqual(started.stop(lambda sql: None)["missing"], ["probe did not start (OSError)"])
        summary, _ = self.run_probe(FakeProcess([], exit_code=2))
        self.assertEqual(summary["missing"], ["probe session ended before the run did (exit 2)", "no samples"])

        def gone(sql: str) -> None:
            raise subprocess.CalledProcessError(1, ["docker"])

        summary, _ = self.run_probe(FakeProcess([sample(1.0)]), sql=gone)
        self.assertEqual(summary["missing"], ["leftover session check failed (CalledProcessError)"])

    def test_a_set_up_failure_in_the_runner_is_missing_not_a_harness_error(self) -> None:
        def broken():
            raise RuntimeError("stand modules unavailable")

        with mock.patch.object(run, "stand_modules", broken):
            waits = run.start_wait_probe({}, self.run_dir, 10.0)
        self.assertEqual(waits.stop(lambda sql: self.fail(sql))["missing"], ["probe did not start (RuntimeError)"])
        stand = mock.Mock(compose_command=lambda services: ["docker", "compose"], JOURNAL_DATABASE="journal")
        with mock.patch.object(run, "stand_modules", lambda: (stand, None, None, None)):
            waits = run.start_wait_probe({}, self.run_dir / ("x" * 60), 10.0)
        self.assertEqual(waits.stop(lambda sql: self.fail(sql))["missing"], ["probe did not start (ValueError)"])

if __name__ == "__main__":
    unittest.main()
