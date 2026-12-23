"""Offline tests of the refusals: wrong stand, foreign containers, a held CI lock, a leftover fault."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import time
import unittest
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


stand = load("metrilark_chaos_stand", HERE / "stand.py")
faults = stand.faults
stores = stand.stores
setup_target = load("metrilark_chaos_setup_target", HERE / "setup_target.py")
guard = stand.load_run().guard
STAND_ID = "0123456789ab"
PROJECT = f"metrilark-stand-{STAND_ID}"


class StandDir(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.state_dir = Path(self.folder.name).resolve()
        self.lock = self.state_dir / "stand.lock"
        self.lock.mkdir()
        (self.lock / "state").write_text(f"{self.state_dir}\n")
        self.services = {"STAND_ID": STAND_ID, "STAND_PROJECT": PROJECT, "STAND_STATE_DIR": str(self.state_dir),
                         "STAND_JOURNAL": "light"}
        (self.state_dir / ".metrilark-stand-owned").write_text(f"{STAND_ID}\n")
        self.write_services()
        self.previous_lock = stand.STAND_LOCK
        stand.STAND_LOCK = self.lock

    def tearDown(self) -> None:
        stand.STAND_LOCK = self.previous_lock
        self.folder.cleanup()

    def write_services(self) -> None:
        (self.state_dir / "services.env").write_text("".join(f"{k}={v}\n" for k, v in self.services.items()))


class Identity(StandDir):
    def test_the_stand_of_this_directory_is_identified(self) -> None:
        identified = stand.Stand(self.state_dir)
        self.assertEqual((identified.stand_id, identified.project), (STAND_ID, PROJECT))

    def test_stand_lock_naming_another_directory(self) -> None:
        (self.lock / "state").write_text("/elsewhere\n")
        with self.assertRaisesRegex(faults.Refused, "names /elsewhere"):
            stand.Stand(self.state_dir)

    def test_no_stand_lock(self) -> None:
        (self.lock / "state").unlink()
        with self.assertRaisesRegex(faults.Refused, "no stand"):
            stand.Stand(self.state_dir)

    def test_a_ci_or_dev_project_is_not_the_stand(self) -> None:
        for project in ("metrilark-ci-0123456789ab", "metrilark-dev", "metrilark-stand-ffffffffffff"):
            with self.subTest(project=project):
                self.services["STAND_PROJECT"] = project
                self.write_services()
                with self.assertRaisesRegex(faults.Refused, "compose project"):
                    stand.Stand(self.state_dir)

    def test_bad_stand_id(self) -> None:
        self.services.update(STAND_ID="0123456789AB", STAND_PROJECT="metrilark-stand-0123456789AB")
        self.write_services()
        with self.assertRaisesRegex(faults.Refused, "no stand id"):
            stand.Stand(self.state_dir)

    def test_ownership_file_of_another_stand(self) -> None:
        (self.state_dir / ".metrilark-stand-owned").write_text("ffffffffffff\n")
        with self.assertRaisesRegex(faults.Refused, "does not name stand"):
            stand.Stand(self.state_dir)

    def test_services_of_another_directory(self) -> None:
        self.services["STAND_STATE_DIR"] = "/elsewhere"
        self.write_services()
        with self.assertRaisesRegex(faults.Refused, "belongs to /elsewhere"):
            stand.Stand(self.state_dir)

    def test_stopped_stand_prints_how_to_start_it(self) -> None:
        (self.state_dir / ".stopped").write_text("")
        with self.assertRaisesRegex(faults.Refused, "staging-up.sh start --state-dir"):
            stand.Stand(self.state_dir)


class RunnerExitCodes(StandDir):
    """The runner's own answer to a refusal: exit 3 with the reason, before anything is touched."""

    def main(self, *args: str) -> int:
        runner = load("metrilark_chaos_run", HERE / "run.py")
        return runner.main(["run", *args, "--state-dir", str(self.state_dir), "--out-root",
                            str(self.state_dir / "out")])

    def test_wrong_stand_exits_3(self) -> None:
        (self.lock / "state").write_text("/elsewhere\n")
        self.assertEqual(self.main("--scenario", "worker_kill"), 3)
        self.assertFalse((self.state_dir / "out").exists())

    def test_unknown_scenario_exits_3(self) -> None:
        self.assertEqual(self.main("--scenario", "everything"), 3)

    def test_leftover_marker_exits_3(self) -> None:
        marker = faults.marker_path(self.state_dir)
        marker.parent.mkdir()
        marker.write_text(json.dumps({"restore": "docker unpause x"}))
        self.assertEqual(self.main("--scenario", "worker_kill"), 3)
        self.assertTrue(marker.exists())

    def test_target_without_backend_keys_exits_3(self) -> None:
        self.assertEqual(self.main("--scenario", "control_pg_pause"), 3)

    def test_standby_drill_on_a_light_journal_exits_3(self) -> None:
        self.assertEqual(self.main("--scenario", "journal_standby_pause"), 3)

    def test_a_stand_on_raised_journal_resources_exits_3(self) -> None:
        self.services["STAND_JOURNAL_RESOURCES"] = "cpus=2,mem=2g"
        self.write_services()
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            self.assertEqual(self.main("--scenario", "worker_kill"), 3)
        self.assertIn("non-default journal resources (cpus=2,mem=2g)", stderr.getvalue())
        self.assertFalse((self.state_dir / "out").exists())


class Containers(unittest.TestCase):
    NAME = f"{PROJECT}-clickhouse-1"

    def pick(self, lines: list[str]) -> str:
        return stand.pick_container(lines, PROJECT, STAND_ID, "clickhouse")

    def test_exactly_one_labelled_running_container(self) -> None:
        self.assertEqual(self.pick([f"{self.NAME}|{STAND_ID}|running"]), self.NAME)

    def test_none_or_several(self) -> None:
        for lines in ([], [f"{self.NAME}|{STAND_ID}|running", f"{PROJECT}-clickhouse-2|{STAND_ID}|running"]):
            with self.assertRaisesRegex(faults.Refused, "exactly one"):
                self.pick(lines)

    def test_container_without_the_stand_label(self) -> None:
        with self.assertRaisesRegex(faults.Refused, "does not carry"):
            self.pick([f"{self.NAME}||running"])

    def test_container_of_another_project(self) -> None:
        with self.assertRaisesRegex(faults.Refused, "does not carry"):
            self.pick([f"metrilark-ci-1-clickhouse-1|{STAND_ID}|running"])

    def test_container_not_running(self) -> None:
        with self.assertRaisesRegex(faults.Refused, "is exited"):
            self.pick([f"{self.NAME}|{STAND_ID}|exited"])

    def test_paused_containers_print_the_unpause_command(self) -> None:
        stand.check_not_paused([])
        with self.assertRaisesRegex(faults.Refused, f"docker unpause {self.NAME}"):
            stand.check_not_paused([self.NAME])

    def test_journal_mode(self) -> None:
        stand.check_journal_mode({"STAND_JOURNAL": "full"}, "full")
        stand.check_journal_mode({}, None)
        with self.assertRaisesRegex(faults.Refused, "--journal full"):
            stand.check_journal_mode({}, "full")

    def test_a_stand_on_raised_journal_resources_is_refused_for_every_drill(self) -> None:
        raised = {"STAND_JOURNAL": "full", "STAND_JOURNAL_RESOURCES": "cpus=2,mem=4g"}
        for required in (None, "full"):
            with self.subTest(required=required), self.assertRaisesRegex(
                    faults.Refused, r"non-default journal resources \(cpus=2,mem=4g\).*without --journal-resources"):
                stand.check_journal_mode(raised, required)


class Locks(unittest.TestCase):
    def test_a_held_ci_lock_refuses(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "ci.lock"
            path.mkdir()
            (path / "pid").write_text("4242\n")
            with self.assertRaisesRegex(guard.Refused, "held by pid 4242"):
                guard.CiLock(path, alive=lambda pid: True).acquire()
            self.assertEqual((path / "pid").read_text(), "4242\n")

    def test_leftover_marker_refuses_with_the_restore_command(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            state_dir = Path(folder)
            marker = faults.marker_path(state_dir)
            marker.parent.mkdir()
            marker.write_text(json.dumps({"restore": "docker unpause x-clickhouse-1"}))
            with self.assertRaisesRegex(faults.Refused, "docker unpause x-clickhouse-1"):
                faults.check_no_marker(state_dir)


class EventIds(unittest.TestCase):
    def test_only_canonical_ids_reach_sql(self) -> None:
        good = "0190abcd-0000-7000-8000-00000000beef"
        self.assertEqual(stores.checked_ids([good]), [good])
        for bad in ("x'); DROP TABLE journal.event; --", good.upper(), "{" + good + "}"):
            with self.assertRaises(ValueError):
                stores.checked_ids([bad])

    def test_journal_ids_are_read_in_chunks_and_counted_per_id(self) -> None:
        ids = [str(uuid.UUID(int=index)) for index in range(1, 1_201)]
        queries: list[str] = []

        def sql(query: str) -> str:
            queries.append(query)
            listed = [value for value in ids if value in query]
            return "\n".join(f"{value}|{2 if value == ids[0] else 1}" for value in listed)

        result = stores.journal_ids(sql, uuid.UUID(int=10**9), 1_800_000_000.0, ids)
        self.assertEqual(len(queries), 3)
        self.assertEqual(result["found_ids"], sorted(ids))
        self.assertEqual(result["rows"], 1_201)


class Durability(unittest.TestCase):
    def test_synchronous_or_empty_log_passes(self) -> None:
        stores.check_not_degraded(None)
        stores.check_not_degraded(("synchronous", 100.0, 200.0))

    def test_degraded_refuses_and_says_when_it_clears(self) -> None:
        with self.assertRaisesRegex(stores.Degraded, "not before 1970-01-01 00:06:40Z"):
            stores.check_not_degraded(("degraded", 100.0, 160.0))  # entry + 300 s
        with self.assertRaisesRegex(stores.Degraded, "not before 1970-01-01 00:11:40Z"):
            stores.check_not_degraded(("degraded", 100.0, 640.0))  # now + 60 s of streaming

    def test_last_row_is_parsed(self) -> None:
        self.assertEqual(stores.last_durability(lambda _: "degraded|100.5|160.25"), ("degraded", 100.5, 160.25))
        self.assertIsNone(stores.last_durability(lambda _: ""))


class Binaries(unittest.TestCase):
    STARTED = "Mon Dec 21 10:00:00 2026"

    def test_a_build_older_than_the_process_passes(self) -> None:
        started = time.mktime(time.strptime(self.STARTED, "%a %b %d %H:%M:%S %Y"))
        stand.check_binary_not_newer("INGEST", started - 60, self.STARTED)
        stand.check_binary_not_newer("INGEST", started + 1, self.STARTED)

    def test_a_build_newer_than_the_process_refuses(self) -> None:
        started = time.mktime(time.strptime(self.STARTED, "%a %b %d %H:%M:%S %Y"))
        with self.assertRaisesRegex(faults.Refused, "changed after the process started"):
            stand.check_binary_not_newer("WORKER", started + 5, self.STARTED)
        with self.assertRaisesRegex(faults.Refused, "cannot read"):
            stand.check_binary_not_newer("WORKER", started, "")

    def test_restart_refuses_a_binary_changed_during_the_drill(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "ingest"
            path.write_bytes(b"build one")
            before = stand.binary_identity(path)
            stand.check_binary_unchanged("INGEST", before, stand.binary_identity(path))
            path.write_bytes(b"build two")
            with self.assertRaisesRegex(RuntimeError, "changed during the drill"):
                stand.check_binary_unchanged("INGEST", before, stand.binary_identity(path))


class Target(unittest.TestCase):
    def test_a_target_without_backend_keys_refuses(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            state_dir = Path(folder)
            with self.assertRaisesRegex(faults.Refused, "run python3 -I tests/chaos/run.py setup"):
                setup_target.read_target(state_dir, faults.Refused)
            path = setup_target.target_path(state_dir)
            path.parent.mkdir()
            path.write_text(json.dumps({"organization": "org_x", "public_id": "pub_x", "domain": "d"}))
            with self.assertRaisesRegex(faults.Refused, "backend_key"):
                setup_target.read_target(state_dir, faults.Refused)


class Drain(unittest.TestCase):
    def test_waits_until_every_id_is_there(self) -> None:
        now = [100.0]
        readings = iter([None, {"found_ids": ["a"]}, {"found_ids": ["a", "b", "c"]}])
        elapsed = stores.wait_for_ids(lambda: next(readings), ["a", "b"], 100.0, 60,
                                      clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s))
        self.assertEqual(elapsed, 4.0)

    def test_gives_up_after_the_budget(self) -> None:
        now = [100.0]
        elapsed = stores.wait_for_ids(lambda: {"found_ids": ["a"]}, ["a", "b"], 100.0, 10,
                                      clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s))
        self.assertIsNone(elapsed)
        self.assertGreaterEqual(now[0], 110.0)


if __name__ == "__main__":
    unittest.main()
