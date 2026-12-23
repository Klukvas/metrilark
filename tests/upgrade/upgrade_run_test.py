"""Offline tests of the upgrade smoke's fixture: names, labels, files and cleanup (fake docker, no Docker)."""
from __future__ import annotations

import importlib.util
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
SPEC = importlib.util.spec_from_file_location("upgrade_run_under_test", HERE / "run.py")
assert SPEC is not None and SPEC.loader is not None
RUN = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = RUN
SPEC.loader.exec_module(RUN)


class FakeDocker:
    """Records every call; `fail` lists subcommands that exit 1, `left` what a label filter still finds."""

    def __init__(self, fail: tuple[str, ...] = (), left: str = "") -> None:
        self.calls: list[tuple[str, ...]] = []
        self.fail, self.left = fail, left

    def __call__(self, *args: str, check: bool = True, timeout: int = 0) -> SimpleNamespace:
        self.calls.append(args)
        failed = any(args[: len(item.split())] == tuple(item.split()) for item in self.fail)
        if failed and check:
            raise RuntimeError(f"docker {args[0]} failed")
        output = self.left if args[0] == "ps" or args[:2] == ("volume", "ls") else ""
        return SimpleNamespace(returncode=1 if failed else 0, stdout=output, stderr="")


class FixtureTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.run_dir = Path(self.directory.name)

    def fixture(self, fake: FakeDocker) -> object:
        return RUN.Fixture("abcd1234", self.run_dir, fake)

    def test_names_use_the_ci_prefix_and_the_run_id(self) -> None:
        fixture = self.fixture(FakeDocker())
        self.assertEqual(fixture.name("data"), "metrilark-ci-chup-abcd1234-data")

    def test_every_docker_run_never_pulls_and_carries_the_label(self) -> None:
        fake = FakeDocker()
        fixture = self.fixture(fake)
        fixture.write_env_file()
        fixture.copy_volume("img", "src", "dst")
        fixture.volume("data")
        runs = [call for call in fake.calls if call[0] == "run"]
        self.assertTrue(runs)
        for call in runs:
            self.assertIn("--pull=never", call)
            self.assertIn("metrilark.ch-upgrade=abcd1234", call)
        self.assertIn("metrilark.ch-upgrade=abcd1234", [c for c in fake.calls if c[:2] == ("volume", "create")][0])

    def test_the_env_file_is_private_and_holds_one_password_per_login(self) -> None:
        fixture = self.fixture(FakeDocker())
        fixture.write_env_file()
        self.assertEqual(stat.S_IMODE(fixture.env_file.stat().st_mode), 0o600)
        text = fixture.env_file.read_text()
        for kind in RUN.PASSWORD_KINDS:
            self.assertIn(f"METRILARK_DEV_CLICKHOUSE_{kind}_PASSWORD=", text)
        self.assertIn(f"CLICKHOUSE_PASSWORD={fixture.password}", text)

    def test_the_env_file_is_never_overwritten(self) -> None:
        fixture = self.fixture(FakeDocker())
        fixture.write_env_file()
        with self.assertRaises(FileExistsError):
            fixture.write_env_file()

    def test_cleanup_removes_exactly_what_was_created_and_checks_the_label(self) -> None:
        fake = FakeDocker()
        fixture = self.fixture(fake)
        fixture.volume("data")
        fixture.containers.append("metrilark-ci-chup-abcd1234-current")
        self.assertEqual(fixture.cleanup(), [])
        removed = [call for call in fake.calls if call[0] == "rm" or call[:2] == ("volume", "rm")]
        self.assertEqual(removed, [("rm", "-f", "-v", "metrilark-ci-chup-abcd1234-current"),
                                   ("volume", "rm", "-f", "metrilark-ci-chup-abcd1234-data")])
        self.assertTrue(any("label=metrilark.ch-upgrade=abcd1234" in call for call in fake.calls if call[0] == "ps"))

    def test_cleanup_reports_a_container_that_could_not_be_removed(self) -> None:
        fake = FakeDocker(fail=("rm",))
        fixture = self.fixture(fake)
        fixture.containers.append("c1")
        problems = fixture.cleanup()
        self.assertIn("cleanup: container c1 was not removed", problems)

    def test_cleanup_reports_labelled_leftovers(self) -> None:
        fixture = self.fixture(FakeDocker(left="deadbeef"))
        problems = fixture.cleanup()
        self.assertTrue(any("labelled object(s) left" in problem for problem in problems))

    def test_cleanup_continues_after_the_first_failure(self) -> None:
        fake = FakeDocker(fail=("rm",))
        fixture = self.fixture(fake)
        fixture.containers.extend(["c1", "c2"])
        fixture.cleanup()
        self.assertEqual([call[3] for call in fake.calls if call[0] == "rm"], ["c1", "c2"])


class LeftoverTests(unittest.TestCase):
    def test_nothing_left_by_any_run_lets_the_step_start(self) -> None:
        self.assertEqual(RUN.foreign_leftovers(FakeDocker()), [])

    def test_objects_of_any_label_value_are_reported_with_the_exact_cleanup_command(self) -> None:
        fake = FakeDocker(left="metrilark-ci-chup-deadbeef-current")
        problems = RUN.foreign_leftovers(fake)
        self.assertEqual(len(problems), 1)
        self.assertIn("refusing to start", problems[0])
        self.assertIn("docker rm -f -v metrilark-ci-chup-deadbeef-current", problems[0])
        self.assertIn("docker volume rm metrilark-ci-chup-deadbeef-current", problems[0])
        self.assertTrue(all(call[0] in ("ps", "volume") for call in fake.calls), "nothing is deleted by the check")
        self.assertIn("label=metrilark.ch-upgrade", fake.calls[0])
        self.assertNotIn("label=metrilark.ch-upgrade=", " ".join(fake.calls[0]))


class StopTests(unittest.TestCase):
    def test_a_failed_stop_does_not_raise_and_the_logs_are_still_saved(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fake = FakeDocker(fail=("stop",))
            fixture = RUN.Fixture("abcd1234", Path(directory), fake)
            server = RUN.Server("downgrade-in-place", "c1", "img", None)
            fixture.stop_quietly(server)
            self.assertEqual([call[0] for call in fake.calls], ["stop", "logs"])
            self.assertTrue((Path(directory) / "logs/downgrade-in-place.log").exists())


class DefinitionTests(unittest.TestCase):
    def test_report_queries_are_named_once_and_use_only_server_side_literals(self) -> None:
        names = [name for name, _ in RUN.REPORT_QUERIES]
        self.assertEqual(len(names), len(set(names)))
        for _, sql in RUN.REPORT_QUERIES:
            self.assertNotIn("{", sql)

    def test_the_report_queries_reach_every_table_family(self) -> None:
        text = " ".join(sql for _, sql in RUN.REPORT_QUERIES)
        for table in ("events_raw", "events_raw_staging", "visits", "agg_day", "quarantine"):
            self.assertIn(f"{RUN.DATABASE}.{table} ", text + " ")

    def test_the_schema_query_takes_the_database_as_a_parameter(self) -> None:
        self.assertEqual(RUN.SCHEMA_SQL.count("{db:String}"), 2)

    def test_the_ttl_config_the_containers_mount_exists(self) -> None:
        self.assertTrue(RUN.TTL_CONFIG.is_file())


if __name__ == "__main__":
    unittest.main()
