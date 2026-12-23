"""What the journal wait samples say, offline: stalls by wait class, the pool, idle windows, WAL fsync.

The fixture is four stretches of the steady_500 run of 2026-12-22 16:21Z (waits.jsonl, writer counts
and the WAL rows of pg_stat_io only), the ones its analysis named: 16:43:48–16:44:02 (writers spread
over WALWrite and SyncRep, with dips below the threshold inside one stall), 16:46:44 (all writers idle for 1.6 s while refusals rose), 16:47:42
(SyncRep 6 + WALWrite 3) and 16:49:08 (8 writers on WALWrite with 11 writer backends connected).
"""
from __future__ import annotations

import importlib.util
import json
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "fixtures/waits-steady_500-20261222.jsonl"


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


analysis = load("metrilark_load_wait_analysis", HERE / "wait_analysis.py")
guard = load("metrilark_load_guard", HERE / "guard.py")
RAW = [json.loads(line) for line in FIXTURE.read_text().splitlines()]
REAL = [analysis.sample_of(raw) for raw in RAW]
SYNC_REP_16_47_42 = 1797958062.873343
AT_16_43_53 = 1797957833.0


def waits(at: float, working: int | None = None, **per_class: int):
    """A sample with `count` writers on the event "Event" of each class."""
    counts = {name: {f"{name}:Event": count} for name, count in per_class.items()}
    busy = sum(per_class.values()) if working is None else working
    return analysis.Sample(at, counts, 10, busy)


def run_of(at: float, count: int, **per_class: int) -> list:
    return [waits(round(at + index / 10, 6), **per_class) for index in range(count)]


class RealRun(unittest.TestCase):
    def test_the_commit_path_is_one_class_so_a_split_pool_is_a_stall(self) -> None:
        summary = analysis.summarize(REAL, [])
        self.assertEqual((summary["pool"], summary["threshold"]), (10, 8))
        found = [(analysis.clock(stall["start"]), stall["class"], stall["duration_s"]) for stall in summary["stalls"]]
        self.assertEqual(found, [("16:43:49Z", "commit path", 1.2), ("16:43:52Z", "commit path", 2.901),
                                 ("16:43:57Z", "commit path", 4.3), ("16:47:42Z", "commit path", 0.5),
                                 ("16:49:08Z", "commit path", 2.1)])
        covering = [stall for stall in summary["stalls"]
                    if stall["start"] <= AT_16_43_53 <= stall["start"] + stall["duration_s"]]
        self.assertEqual(len(covering), 1, "one physical stall is one entry, its dips included")
        (mixed,) = [stall for stall in summary["stalls"] if stall["start"] == SYNC_REP_16_47_42]
        self.assertEqual(mixed["composition"], {"IPC:SyncRep": 6, "LWLock:WALWrite": 3, "IO:WalSync": 1})
        self.assertTrue(all(count < 8 for count in mixed["composition"].values()), "no single event holds 8")

    def test_the_pool_is_the_writers_working_at_once_not_the_backends_connected(self) -> None:
        self.assertEqual(max(sample.writers for sample in REAL), 11)
        self.assertEqual(analysis.pool_size(REAL), 10)
        self.assertEqual(analysis.stall_threshold(11), 9, "80 % of the connected backends would miss 8 of 10")
        one_off = [*REAL, analysis.Sample(1.0, {}, 12, 12), analysis.Sample(1.1, {}, 12, 12)]
        self.assertEqual(analysis.pool_size(one_off), 10, "two samples of 12 working do not raise the bar")
        ranked = [analysis.Sample(index / 10, {}, 11, working) for index, working in enumerate([10, 10, 9, 9, 8, 8, 8])]
        self.assertEqual(analysis.pool_size(ranked), 9, "the third-largest working count")
        self.assertEqual(analysis.pool_size(ranked[:2]), 0)
        self.assertEqual([analysis.stall_threshold(pool) for pool in (0, 5, 10, 11, 20, 30)], [8, 8, 8, 9, 16, 24])

    def test_all_writers_idle_under_load_is_its_own_window(self) -> None:
        self.assertEqual(analysis.idle_windows(REAL), [{"start": 1797958004.372748, "duration_s": 1.6}])
        quiet_start = [waits(0.0 + index / 10, working=0) for index in range(10)]
        later = [*quiet_start, *run_of(1.0, 3, IPC=1), *(waits(1.3 + index / 10, working=0) for index in range(4))]
        self.assertEqual(analysis.idle_windows(later), [], "idle before the load starts or under 0.5 s is no window")

    def test_wal_fsync_latency_per_snapshot_interval(self) -> None:
        io = [(raw["at"], raw["io"]) for raw in RAW if "io" in raw]
        fsync = analysis.wal_fsync(io)
        self.assertEqual(fsync["intervals"], 4, "intervals across a gap in the samples are skipped")
        self.assertEqual((analysis.clock(fsync["worst"][0]["end"]), fsync["max_ms"]), ("16:44:02Z", 22.856))
        means = [20.0 if index == 50 else 1.0 for index in range(100)]
        synthetic = [(0.0, [0, 0, 0, 0.0])]
        for index, mean in enumerate(means, start=1):
            synthetic.append((index * 3.0, [0, 0, index * 100, synthetic[-1][1][3] + 100 * mean]))
        synthetic[60] = (180.0, [0, 0, 6000, None])  # an unusable snapshot: its neighbours span 6 s
        spread = analysis.wal_fsync(synthetic)
        self.assertEqual((spread["intervals"], spread["p50_ms"], spread["p99_ms"], spread["max_ms"]),
                         (99, 1.0, 20.0, 20.0))
        self.assertEqual((spread["worst"][0]["end"], len(spread["worst"])), (153.0, 5))
        self.assertEqual(analysis.wal_fsync([(0.0, [0, 0, 5, 1.0]), (3.0, [0, 0, 5, 1.0])]), {"intervals": 0})

    def test_the_verdict_line_names_the_rules_and_the_composition(self) -> None:
        io = [(raw["at"], raw["io"]) for raw in RAW if "io" in raw]
        text = analysis.detail(analysis.summarize(REAL, [], (), io))
        self.assertIn("5 stall(s) of ≥ 8 writers (max(8, 80% of 10, writers working at once in the sample ranked "
                      "3 by that count)) on one wait class for ≥ 0.2 s, dips up to 0.5 s joined; commit path = "
                      "LWLock:WALWrite + IO:WalWrite + IO:WalSync + IPC:SyncRep", text)
        self.assertIn("16:47:42Z 0.50 s commit path: SyncRep 6, WALWrite 3, WalSync 1 (10 writers)", text)
        self.assertIn("database idle ≥ 0.5 s under load (the stall is upstream of the database: ingest process, "
                      "network or host): 1 window(s), 1.6 s in all; ≥ 1 s: 16:46:44Z 1.6 s", text)
        self.assertIn("WAL fsync mean per 4 intervals of ~3 s: p50 2.77 ms, p99 22.86 ms", text)
        self.assertEqual([row["kind"] for row in analysis.stall_windows(analysis.summarize(REAL, []))],
                         [*["commit path"] * 3, "database idle", *["commit path"] * 2])
        short = {"idle_windows": [{"start": 0.0, "duration_s": 0.6}, {"start": 9.0, "duration_s": 0.7}]}
        self.assertIn("2 window(s), 1.3 s in all; ≥ 1 s: none", analysis.detail(short))


class Stalls(unittest.TestCase):
    def test_a_stall_needs_the_threshold_for_200_ms(self) -> None:
        samples = [waits(0.0), *run_of(0.1, 3, IPC=9), waits(0.4, IPC=2)]
        (stall,) = analysis.stalls(samples, 8)
        self.assertEqual((stall["start"], stall["duration_s"], stall["dominant"], stall["backends_max"]),
                         (0.1, 0.2, "IPC:Event", 9))

    def test_a_blip_two_samples_or_below_the_threshold_is_not_a_stall(self) -> None:
        self.assertEqual(analysis.stalls([waits(0.0, IPC=10), waits(0.1)], 8), [])
        self.assertEqual(analysis.stalls([*run_of(0.0, 2, IPC=10), waits(0.2)], 8), [])
        self.assertEqual(analysis.stalls(run_of(0.0, 3, IPC=7), 8), [])

    def test_classes_outside_the_commit_path_are_never_added_up(self) -> None:
        self.assertEqual(analysis.stalls(run_of(0.0, 10, IPC=5, Lock=5), 8), [])
        self.assertEqual(analysis.wait_class("IPC", "SyncRep"), "commit path")
        self.assertEqual(analysis.wait_class("IPC", "BufferIO"), "IPC")
        self.assertEqual(analysis.wait_class("LWLock", "BufferContent"), "LWLock")

    def test_a_switch_of_class_is_two_windows_and_a_gap_ends_one(self) -> None:
        samples = [*run_of(0.0, 3, IPC=9), *run_of(0.3, 4, LWLock=9)]
        self.assertEqual([(stall["class"], stall["start"], stall["duration_s"])
                          for stall in analysis.stalls(samples, 8)], [("IPC", 0.0, 0.2), ("LWLock", 0.3, 0.3)])
        gapped = [*run_of(0.0, 2, IPC=9), *run_of(1.0, 2, IPC=9)]
        self.assertEqual(analysis.stalls(gapped, 8), [], "a gap above 0.5 s ends the window")

    def test_a_dip_below_the_threshold_is_the_same_stall(self) -> None:
        dipped = [*run_of(0.0, 2, IPC=9), waits(0.2, IPC=2), waits(0.3, IPC=8), waits(0.7, IPC=9)]
        (stall,) = analysis.stalls(dipped, 8)
        self.assertEqual((stall["start"], stall["duration_s"], stall["backends_max"]), (0.0, 0.7, 9),
                         "fragments each under 0.2 s, joined: each within 0.5 s of the one before")
        self.assertEqual(analysis.stalls([waits(0.0, IPC=9), waits(0.1), waits(0.6, IPC=9)], 8), [],
                         "0.6 s apart: two blips, not one stall")

    def test_active_writers_without_a_wait_event_are_a_cpu_stall(self) -> None:
        raw = {"at": 1.0, "a": [["writer", "active", None, None, 9], ["writer", "idle", "Client", "ClientRead", 1],
                                ["writer", "idle in transaction", None, None, 1],
                                ["other", "active", "IPC", "SyncRep", 3]]}
        sample = analysis.sample_of(raw)
        self.assertEqual((sample.waits, sample.writers, sample.working),
                         ({"CPU": {"CPU:active-not-waiting": 9}}, 11, 9))
        starved = [analysis.Sample(at / 10, sample.waits, 11, 9) for at in range(4)]
        (stall,) = analysis.stalls(starved, 8)
        self.assertEqual((stall["dominant"], stall["duration_s"]), ("CPU:active-not-waiting", 0.3))
        self.assertEqual(analysis.totals(starved), {"CPU:active-not-waiting": 36})

    def test_writers_waiting_for_their_client_are_not_working(self) -> None:
        raw = {"at": 1.0, "a": [["writer", "idle in transaction", "Client", "ClientRead", 4],
                                ["writer", "active", "IO", "WalSync", 1], ["writer", "idle", "Client", "ClientRead", 6]]}
        sample = analysis.sample_of(raw)
        self.assertEqual((sample.writers, sample.working), (11, 1))
        self.assertEqual(sample.waits, {"Client": {"Client:ClientRead": 4}, "commit path": {"IO:WalSync": 1}})

    def test_silence_between_samples_is_counted_as_missing_time(self) -> None:
        self.assertEqual(analysis.missing_time([0.0, 0.1, 5.1, 5.2]), 5.0)


class Verdict(unittest.TestCase):
    PROFILE = {"scenarios": {"events": {"kind": "events", "rate": 10, "duration_s": 600}}, "runner": {}}
    DOCUMENT = {"rss_budget_mib": {}, "global_ceiling_eps": 660}

    def test_the_probe_is_one_informational_line_and_never_decides_the_status(self) -> None:
        summary = analysis.summarize(run_of(1766414400.0, 5, IPC=9), ["no samples"])
        facts = {"k6_exit": 1, "summary": {}, "rows": [], "journal_waits": summary}
        checks = guard.evaluate(self.PROFILE, self.DOCUMENT, facts)
        (line,) = [check for check in checks if check.name == "journal waits (informational)"]
        self.assertTrue(line.passed)
        self.assertIn(": 14:40:00Z 0.40 s IPC:Event (9 writers)", line.detail)
        self.assertIn("missing: no samples", line.detail)
        self.assertIn("writer wait totals (backend-samples): IPC:Event 45", line.detail)
        without = guard.evaluate(self.PROFILE, self.DOCUMENT, {**facts, "journal_waits": analysis.summarize([], [])})
        self.assertEqual([check.passed for check in checks if check.name != "journal waits (informational)"],
                         [check.passed for check in without if check.name != "journal waits (informational)"])


if __name__ == "__main__":
    unittest.main()
