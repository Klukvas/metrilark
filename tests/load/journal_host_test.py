"""The bounded journal check and the host-load evidence of the 5-02 verdict, offline."""
from __future__ import annotations

import importlib.util
import sys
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
host_load = sys.modules["metrilark_load_host_load"]
run = load("metrilark_load_run", HERE / "run.py")

PROFILE = {"scenarios": {"events": {"kind": "events", "rate": 10, "duration_s": 600}},
           "runner": {"journal_check": True}}
DOCUMENT = {"rss_budget_mib": {}, "global_ceiling_eps": 660}


def facts(**changes) -> dict:
    summary = {"metrics": {"accepted_events": {"values": {"count": 865134}},
                           "http_req_duration": {"thresholds": {"p(95)<200": {"ok": True}}},
                           "http_reqs{scenario:events}": {"values": {"count": 6000}}}}
    return {"k6_exit": 0, "summary": summary, "rows": [], "journal_rows": 865134, "journal_distinct_keys": 865134,
            "unavailable_reasons": {"lsn_barrier": 4.0, "body_budget": 33462.0}, **changes}


class JournalBound(unittest.TestCase):
    def test_equal_passes(self) -> None:
        check = guard.journal_check(100, 100, {})
        self.assertTrue(check.passed)
        self.assertIn("journal 100, k6 accepted 100, possibly committed without ACK 0 (none;", check.detail)

    def test_extra_rows_within_the_503s_after_a_possible_commit_pass(self) -> None:
        """The steady_500 run of 2026-12-22 14:06Z: 4 rows answered 503 lsn_barrier after COMMIT."""
        check = guard.journal_check(865138, 865134, {"lsn_barrier": 4.0, "body_budget": 33462.0})
        self.assertTrue(check.passed)
        self.assertIn("journal 865138, k6 accepted 865134, possibly committed without ACK 4 (lsn_barrier 4;",
                      check.detail)
        every = {"lsn_barrier": 1.0, "replica_wait": 2.0, "ack_deadline": 3.0, "commit_unknown": 4.0}
        self.assertTrue(guard.journal_check(110, 100, every).passed)

    def test_more_rows_than_the_bound_fail(self) -> None:
        self.assertFalse(guard.journal_check(865139, 865134, {"lsn_barrier": 4.0}).passed)
        # 503s that cannot follow a COMMIT give no allowance.
        self.assertFalse(guard.journal_check(101, 100, {"body_budget": 50.0, "pool_exhausted": 7.0}).passed)

    def test_fewer_rows_than_accepted_events_fail_whatever_the_allowance(self) -> None:
        check = guard.journal_check(99, 100, {"lsn_barrier": 50.0})
        self.assertFalse(check.passed)
        self.assertIn("1 accepted event(s) missing from the journal", check.detail)
        self.assertFalse(guard.journal_check(None, 100, {"lsn_barrier": 50.0}).passed)

    def test_the_verdict_uses_the_bounded_check(self) -> None:
        names = {check.name: check.passed for check in guard.evaluate(PROFILE, DOCUMENT, facts())}
        self.assertTrue(names["journal rows in [k6 accepted, k6 accepted + 503s after a possible commit]"])
        failed = {check.name: check.passed for check in guard.evaluate(PROFILE, DOCUMENT, facts(journal_rows=865133))}
        self.assertFalse(failed["journal rows in [k6 accepted, k6 accepted + 503s after a possible commit]"])

    def test_duplicate_keys_fail_on_their_own_line_whatever_the_allowance(self) -> None:
        self.assertTrue(guard.journal_duplicates_check(100, 100).passed)
        check = guard.journal_duplicates_check(865138, 865137)
        self.assertFalse(check.passed)
        self.assertIn("rows 865138, distinct keys 865137, duplicates 1", check.detail)
        self.assertFalse(guard.journal_duplicates_check(100, None).passed)
        # Within the lsn_barrier allowance, but one key written twice: the bound passes, duplicates fail.
        checks = {check.name: check.passed for check in guard.evaluate(
            PROFILE, DOCUMENT, facts(journal_rows=865138, journal_distinct_keys=865137))}
        self.assertTrue(checks["journal rows in [k6 accepted, k6 accepted + 503s after a possible commit]"])
        self.assertFalse(checks["journal has no duplicate event keys (environment, source class, event id)"])

    def test_one_query_reads_rows_and_distinct_keys(self) -> None:
        queries: list[str] = []

        def sql(services, query):
            queries.append(query)
            return "10|9"

        portfolio = mock.Mock(typeid_uuid=lambda organization: "00000000-0000-0000-0000-000000000001")
        with mock.patch.object(run, "journal_sql", sql), \
                mock.patch.object(run, "stand_modules", lambda: (None, None, None, portfolio)):
            self.assertEqual(run.journal_rows({}, ["org_a"], 1.5), (10, 9))
        (query,) = queries
        self.assertIn("count(DISTINCT (environment_id, source_class, event_id))", query)
        self.assertTrue(query.startswith("SELECT count(*), "))

    def test_counted_reasons_are_the_ones_the_engine_may_answer_after_commit(self) -> None:
        self.assertEqual(set(guard.COMMITTED_WITHOUT_ACK_REASONS),
                         {"lsn_barrier", "replica_wait", "ack_deadline", "commit_unknown"})


PS = "\n".join([
    "  101  95,5 /Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper (Renderer)",
    "  102 180.0 /System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/"
    "com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine",
    "  103  60.0 /home/someone/stand/target/debug/metrilark-server",
    "  104  50.0 cargo",
    "  105  20.0 /Applications/Docker.app/Contents/MacOS/com.docker.backend",
    "  106  10.0 rustc",
    "  107   4.5 kernel_task",
    "garbage line",
    "  108 notanumber x",
    ""])


class HostLoad(unittest.TestCase):
    def test_ps_parsing_keeps_basenames_with_spaces_and_skips_broken_lines(self) -> None:
        rows = host_load.parse_ps(PS)
        self.assertEqual(rows[0], (101, 95.5, "Google Chrome Helper (Renderer)"))
        self.assertEqual(rows[1][2], "com.apple.Virtualization.VirtualMachine")
        self.assertEqual(len(rows), 7)
        self.assertEqual(host_load.basename("/usr/bin/"), "bin")
        self.assertEqual(host_load.basename("launchd"), "launchd")

    def test_other_work_leaves_out_the_vm_the_stand_and_the_harness(self) -> None:
        reading = host_load.process_reading(PS, own_pids={103})
        # 95.5 + 50 + 10 + 4.5: the VM (102), com.docker.backend (105) and the stand (103) excluded.
        self.assertEqual(reading["other_cores"], 1.6)
        self.assertEqual([entry["command"] for entry in reading["top"]],
                         ["com.apple.Virtualization.VirtualMachine", "Google Chrome Helper (Renderer)",
                          "metrilark-server", "cargo", "com.docker.backend"])
        self.assertNotIn("/", "".join(entry["command"] for entry in reading["top"]))

    def test_a_failed_or_empty_listing_is_missing_not_quiet(self) -> None:
        with self.assertRaises(ValueError):
            host_load.process_reading("", own_pids=())
        with mock.patch.object(run, "command", lambda argv, timeout=60: ""), \
                mock.patch.object(run, "role_pids", lambda state: {}):
            with self.assertRaises(ValueError):
                run.host_processes({}, system="Darwin")
            missing: list[str] = []
            self.assertIsNone(run.reading("host_processes", lambda: run.host_processes({}, system="Darwin"), missing))
            self.assertEqual(missing, ["host_processes"])

    def test_the_process_sample_is_taken_on_macos_only(self) -> None:
        self.assertIsNone(host_load.process_support("Darwin"))
        self.assertIn("lifetime average", host_load.process_support("Linux"))
        with mock.patch.object(run, "command", lambda argv, timeout=60: PS), \
                mock.patch.object(run, "role_pids", lambda state: {}):
            self.assertEqual(run.host_processes({}, system="Darwin")["top"][0]["cpu_percent"], 180.0)
            with self.assertRaisesRegex(RuntimeError, "not supported on Linux"):
                run.host_processes({}, system="Linux")
        recorded = {"start": {"load_avg": [1.0, 1.0, 1.0], "cpus": 8},
                    "process_sample": host_load.process_support("Linux")}
        busy, detail = host_load.summary([{"at": 1.0, "load_avg": [2.0, 1.0, 1.0], "host": None}], recorded)
        self.assertFalse(busy)
        self.assertIn("8 logical CPUs; load average 1 min at start 1.0, peak 2.0", detail)
        self.assertIn("host load unknown: process sample not supported on Linux", detail)

    def test_too_few_readings_say_unknown_never_quiet(self) -> None:
        rows = self.rows([0.3] * 10)
        for row in rows[:3]:
            row["host"] = None
        busy, detail = host_load.summary(rows, None)
        self.assertFalse(busy)
        self.assertIn("3 of 10 host process readings missing", detail)
        self.assertIn("host load unknown: too few process readings", detail)
        self.assertEqual(guard.host_check(facts(rows=rows)).name, "host load (informational)")
        rows[0]["host"] = rows[1]["host"] = {"other_cores": 0.3, "top": []}
        busy, detail = host_load.summary(rows, None)
        self.assertIn("1 of 10 host process readings missing", detail)
        self.assertNotIn("unknown", detail)

    def test_a_busy_window_is_shown_even_with_readings_missing(self) -> None:
        rows = self.rows([3.0] * 6 + [0.0] * 10)
        for row in rows[6:]:
            row["host"] = None
        busy, detail = host_load.summary(rows, None)
        self.assertTrue(busy)
        self.assertIn("10 of 16 host process readings missing", detail)

    def rows(self, cores: list[float], every: float = 60.0) -> list[dict]:
        return [{"at": 1000.0 + index * every, "load_avg": [4.0 + index, 3.0, 2.0], "cpus": 10,
                 "host": {"other_cores": value, "top": [{"command": "cargo", "cpu_percent": value * 100}]}}
                for index, value in enumerate(cores)]

    def test_a_five_minute_window_above_two_cores_is_busy(self) -> None:
        cores = [0.5] * 5 + [3.0] * 6 + [0.5] * 5
        windows = host_load.busy_windows(host_load.readings_of(self.rows(cores)))
        self.assertTrue(windows)
        self.assertTrue(all(mean > host_load.BUSY_CORES for _, mean in windows))

    def test_a_short_burst_or_exactly_two_cores_is_not_busy(self) -> None:
        self.assertEqual(host_load.busy_windows(host_load.readings_of(self.rows([0.5] * 5 + [8.0] + [0.5] * 9))), [])
        self.assertEqual(host_load.busy_windows(host_load.readings_of(self.rows([2.0] * 10))), [])
        # Readings spanning less than four minutes form no window.
        self.assertEqual(host_load.busy_windows(host_load.readings_of(self.rows([9.0] * 4))), [])

    def test_host_busy_is_informational_and_marks_the_verdict(self) -> None:
        recorded = {"start": {"load_avg": [3.1, 2.0, 1.0], "cpus": 10}, "end": {"load_avg": [9.5, 5.0, 2.0]}}
        busy = facts(rows=self.rows([3.0] * 10), host_load=recorded)
        checks = guard.evaluate(PROFILE, DOCUMENT, busy)
        (host,) = [check for check in checks if check.name.startswith("host")]
        self.assertTrue(host.passed)
        self.assertTrue(host.name.startswith("host busy: other work above 2 cores over 300 s (informational)"))
        self.assertIn("10 logical CPUs; load average 1 min at start 3.1, peak 13.0, at end 9.5", host.detail)
        self.assertIn("busiest listing: cargo 300 %", host.detail)
        text = guard.render_verdict("steady_500", checks)
        self.assertTrue(text.startswith("# steady_500: PASS"))
        self.assertIn("not clean capacity evidence", text)

    def test_a_failure_stays_a_failure_on_a_busy_host(self) -> None:
        checks = guard.evaluate(PROFILE, DOCUMENT, facts(rows=self.rows([3.0] * 10), journal_rows=1))
        self.assertTrue(guard.render_verdict("steady_500", checks).startswith("# steady_500: FAIL"))

    def test_a_quiet_host_and_a_run_without_readings(self) -> None:
        quiet = guard.host_check(facts(rows=self.rows([0.4] * 10)))
        self.assertEqual(quiet.name, "host load (informational)")
        self.assertNotIn("not clean", guard.render_verdict("x", [quiet]))
        unmeasured = guard.host_check(facts(rows=[]))
        self.assertIn("host load unknown: too few process readings", unmeasured.detail)

    def test_busy_windows_are_listed_with_their_times(self) -> None:
        rows = self.rows([0.5] * 5 + [3.0] * 30 + [0.5] * 30, every=15.0)
        busy, detail = host_load.summary(rows, None)
        self.assertTrue(busy)
        spans = host_load.busy_spans(host_load.busy_windows(host_load.readings_of(rows)))
        self.assertEqual(len(spans), 1, "overlapping windows are one span")
        start, end, worst = spans[0]
        self.assertIn(f"{host_load.clock(start)}–{host_load.clock(end)} (up to {worst:.2f})", detail)
        self.assertEqual(host_load.busy_spans([(0.0, 2.5), (100.0, 3.0), (900.0, 2.1)]),
                         [(0.0, 400.0, 3.0), (900.0, 1200.0, 2.1)])

    def test_a_process_reading_every_15_s(self) -> None:
        self.assertTrue(host_load.reading_due(None, 5.0))
        self.assertFalse(host_load.reading_due(100.0, 114.9))
        self.assertTrue(host_load.reading_due(100.0, 115.0))

    def test_each_stall_window_gets_the_nearest_process_reading(self) -> None:
        rows = self.rows([0.4, 2.6, 0.4], every=15.0)
        rows.insert(1, {"at": 1010.0, "load_avg": [1.0, 1.0, 1.0], "cpus": 10})  # no process reading
        windows = [{"start": 1017.0, "duration_s": 1.5, "kind": "commit path"},
                   {"start": 2000.0, "duration_s": 0.6, "kind": "database idle"}]
        first, last = host_load.stall_readings(windows, rows)
        self.assertEqual(first["reading"], {"at": 1015.0, "offset_s": -2.0, "other_cores": 2.6, "load_avg_1m": 5.0,
                                            "top": [{"command": "cargo", "cpu_percent": 260.0}]})
        self.assertEqual((first["kind"], last["kind"], last["reading"]["at"]), ("commit path", "database idle", 1030.0))
        self.assertEqual(host_load.stall_readings(windows[:1], [])[0]["reading"], None)


if __name__ == "__main__":
    unittest.main()
