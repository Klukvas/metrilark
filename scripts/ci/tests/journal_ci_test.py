"""Offline tests for split acceptance, scenario coverage and complete summaries."""
from __future__ import annotations

import contextlib
import importlib.util
import inspect
import io
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "scripts/ci"
LOCK_ACQUISITIONS = tuple(
    f"pg_{attempt}advisory{scope}_lock{shared}"
    for attempt in ("", "try_") for scope in ("", "_xact") for shared in ("", "_shared")
)


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT / f"{name}.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


schema = load("journal_schema")
e8 = load("journal_e8")


def binary_consumers(compose: str) -> set[str]:
    """Services that bind-mount a journal binary. Offline tests have no YAML parser,
    so this reads the layout docker-compose.dev.yml keeps: two-space service keys."""
    consumers: set[str] = set()
    section = service = ""
    for raw in compose.splitlines():
        line = raw.split(" #", 1)[0].rstrip()
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if top := re.fullmatch(r"([\w-]+):.*", line):
            section, service = top[1], ""
        elif section != "services":
            continue
        elif key := re.fullmatch(r"""  ["']?([\w.-]+)["']?:""", line):
            service = key[1]
        elif re.search(r"METRILARK_DEV_JOURNAL_(INIT_)?BIN\b", line):
            consumers.add(service)
    return consumers


class JournalCiTests(unittest.TestCase):
    def test_default_only_quick_after_selftests(self) -> None:
        calls: list[str] = []
        with patch.object(sys, "argv", ["journal_schema.py"]), patch.object(schema, "selftests", side_effect=lambda: calls.append("selftests")), patch.object(schema, "quick", side_effect=lambda: calls.append("quick")), patch.object(schema, "live") as live:
            schema.main()
        self.assertEqual(calls, ["selftests", "quick"])
        live.assert_not_called()

    def test_live_only_after_selftests(self) -> None:
        calls: list[str] = []
        with patch.object(sys, "argv", ["journal_schema.py", "--live"]), patch.object(schema, "selftests", side_effect=lambda: calls.append("selftests")), patch.object(schema, "live", side_effect=lambda: calls.append("live")), patch.object(schema, "quick") as quick:
            schema.main()
        self.assertEqual(calls, ["selftests", "live"])
        quick.assert_not_called()

    def test_source_only_has_no_live_or_quick(self) -> None:
        with patch.object(sys, "argv", ["journal_schema.py", "--source-only"]), patch.object(schema, "selftests") as tests, patch.object(schema, "quick") as quick, patch.object(schema, "live") as live:
            schema.main()
        tests.assert_called_once()
        quick.assert_not_called()
        live.assert_not_called()

    def test_operator_audit_names_a_missing_image_instead_of_running(self) -> None:
        missing = schema.subprocess.CompletedProcess([], 1, "", "Error: No such image")
        with patch.object(schema.subprocess, "run", return_value=missing) as run, \
                patch.object(schema, "offline_tests") as tests:
            with self.assertRaises(RuntimeError) as failure:
                schema.journal_operator_acl_audit()
        self.assertIn("image postgres:18.6-bookworm is not local", str(failure.exception))
        self.assertIn("docker pull postgres:18.6-bookworm", str(failure.exception))
        self.assertEqual(run.call_args.args[0][:3], ["docker", "image", "inspect"])
        tests.assert_not_called()
        present = schema.subprocess.CompletedProcess([], 0, "sha256:x\n", "")
        with patch.object(schema.subprocess, "run", return_value=present), \
                patch.object(schema, "offline_tests", return_value=1) as tests:
            self.assertEqual(schema.journal_operator_acl_audit(), 1)
        tests.assert_called_once_with("journal_operator_acl_audit.py", ROOT / "tests")

    def test_live_suite_order_and_one_shared_fixture(self) -> None:
        source = inspect.getsource(schema.live)
        calls = ["e3.run_tests(nodes)", "e4.run_tests(nodes)", "e6.run_tests(nodes)", "e7.run_tests(nodes)", "e5.run_tests(nodes", "runtime.run()", "e8.run()"]
        self.assertEqual(sorted(source.index(call) for call in calls), [source.index(call) for call in calls])
        self.assertEqual(source.count("with e3.TwoNode()"), 1)
        self.assertIn("runtime_count == len(runtime.EXPECTED_TESTS)", source)

    def test_s8_covering_tests_exist_and_are_ignored(self) -> None:
        for suite, registered in e8.S8_SCENARIOS.values():
            module, name = registered.split("::")
            source = (ROOT / f"crates/ingestion/tests/{suite}/{module}.rs").read_text()
            self.assertRegex(source, rf'#\[tokio::test(?:\([^\]]*\))?\]\s*#\[ignore(?:\s*=\s*"[^"]*")?\]\s*async fn {name}\(')
            self.assertIn(registered, load(suite).EXPECTED_TESTS)

    def test_summary_all_five_fields(self) -> None:
        line = "test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s\n"
        self.assertEqual(e8.parse_summary(line), (14, 0, 0, 0, 0))
        self.assertEqual(e8.parse_summary(line.replace("0 measured", "1 measured")), (14, 0, 0, 1, 0))
        self.assertIsNone(e8.parse_summary(line + line))
        self.assertIsNone(e8.parse_summary("test result: ok. 14 passed"))

    def test_registered_control_count(self) -> None:
        self.assertEqual(schema.red_controls(), 150)
        self.assertEqual(set(schema.ADVISORY_LOCKS), {(10601, number) for number in range(1, 6)})

    def test_every_offline_test_file_is_run_by_a_step(self) -> None:
        # A test file nobody runs is a false sense of coverage (2-28 found four).
        runners = "".join((SCRIPT / name).read_text() for name in ("steps.sh", "journal_schema.py"))
        unregistered = [path.name for path in sorted((SCRIPT / "tests").glob("*_test.*")) if path.name not in runners]
        self.assertEqual(unregistered, [])

    def test_ci_environment_carries_only_known_settings(self) -> None:
        # Binaries started by CI inherit ci.env and refuse an unknown METRILARK__ section,
        # so a compose-only variable must use the single-underscore METRILARK_ prefix.
        sections = set(re.findall(r"^\[(\w+)\]", (ROOT / "config/default.toml").read_text(), re.M))
        written = (SCRIPT / "lib.sh").read_text().split("write_ci_env()", 1)[1].split("\nEOF\n", 1)[0]
        names = re.findall(r"^(METRILARK__\w+)=", written, re.M)
        self.assertGreaterEqual(len(names), 10, names)
        unknown = [name for name in names if name.split("__")[1].lower() not in sections or name.count("__") < 2]
        self.assertEqual(unknown, [])

    def test_rust_image_is_pinned_in_one_place(self) -> None:
        literals = [
            (path.name, digest)
            for path in sorted((ROOT / "scripts/ci").glob("*.py"))
            for digest in re.findall(r"rust:[\w.-]+@sha256:[0-9a-f]{64}", path.read_text())
        ]
        self.assertEqual([name for name, _ in literals], ["journal_e5.py"], literals)
        self.assertEqual(e8.RUST_IMAGE, literals[0][1])

    def test_services_recreates_every_consumer_of_the_binaries(self) -> None:
        # A service that keeps its container keeps the binary it started with.
        compose = (ROOT / "docker-compose.dev.yml").read_text()
        self.assertEqual(binary_consumers(compose), set(e8.BINARY_CONSUMERS))
        calls: list[str] = []
        with patch.object(e8, "compose_ok", side_effect=lambda *args, **_: calls.append(" ".join(args))), \
                patch.object(e8, "build_binaries", side_effect=lambda: calls.append("build")), \
                patch.object(e8, "start", side_effect=lambda: calls.append("start")), \
                contextlib.redirect_stdout(io.StringIO()):
            e8.services()
        self.assertEqual(calls, ["rm --stop --force " + " ".join(e8.BINARY_CONSUMERS), "build", "start"])

    def test_e8_takes_the_project_down_before_it_rebuilds(self) -> None:
        calls: list[str] = []
        with patch.object(e8, "down", side_effect=lambda: calls.append("down")), \
                patch.object(e8, "build_binaries", side_effect=lambda: calls.append("build")), \
                patch.object(e8, "up", side_effect=lambda: calls.append("up")), \
                patch.object(e8, "run_tests", side_effect=lambda: calls.append("tests") or len(e8.EXPECTED_TESTS)), \
                patch.object(e8, "e5_volume_exists", return_value=True), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(e8.run(), len(e8.EXPECTED_TESTS))
        self.assertEqual(calls, ["down", "build", "up", "tests", "down"])

    def test_binary_consumer_scan_reads_only_service_mounts(self) -> None:
        compose = (
            "services:\n"
            "  journal-guard:\n"
            "    volumes:\n"
            "      - ${METRILARK_DEV_JOURNAL_BIN:-x}:/usr/local/bin/metrilark:ro\n"
            '  "journal-extra":  # quoted key\n'
            "    # METRILARK_DEV_JOURNAL_BIN in a comment is not a mount\n"
            "    volumes:\n"
            "      - ${METRILARK_DEV_JOURNAL_INIT_BIN:-y}:/usr/local/bin/init:ro\n"
            "  plain:\n"
            "    image: x  # METRILARK_DEV_JOURNAL_BIN\n"
            "volumes:\n"
            "  METRILARK_DEV_JOURNAL_BIN: {}\n"
        )
        self.assertEqual(binary_consumers(compose), {"journal-guard", "journal-extra"})

    def test_e8_down_invalidates_service_flag(self) -> None:
        self.assertIn('"target/ci/services-up").unlink', inspect.getsource(e8.up))
        self.assertIn('"target/ci/services-up").unlink', inspect.getsource(e8.down))

    def test_live_repeats_the_full_single_postgres_acceptance(self) -> None:
        live = inspect.getsource(schema.live)
        self.assertIn("quick_cluster(cluster, full=True)", live)
        self.assertIn("**single", live)
        quick = inspect.getsource(schema.quick_cluster)
        self.assertLess(quick.index("if not full:"), quick.index("catalog_negative_controls(pg)"))
        self.assertEqual(schema.QUICK_CONTROLS, {"grant", "membership", "overload"})

    def test_quick_step_runs_the_deletion_e2e_on_the_fast_parts_clickhouse(self) -> None:
        quick = inspect.getsource(schema.quick_suites)
        self.assertLess(quick.index("with fast_parts_environment():"), quick.index("e2e.run(pg)"))
        self.assertIn("fast_parts_environment()", inspect.getsource(schema.live_only))
        self.assertIn("assert_fast_parts_applied(", inspect.getsource(schema.e2e_clickhouse))

    def test_quick_allocator_bootstraps_a_copy_of_the_journal_as_migrated(self) -> None:
        cluster = inspect.getsource(schema.quick_cluster)
        self.assertLess(cluster.index('pristine = pg.clone("journal_migrated")'), cluster.index("quick_suites(pg, pristine)"))
        self.assertIn('DROP DATABASE "{pristine.name}" WITH (FORCE)', cluster.split("finally:", 1)[1])
        quick = inspect.getsource(schema.quick_suites)
        self.assertIn("allocator.run(pristine)", quick)
        self.assertNotIn("allocator.run(pg)", quick)

    def test_restore_suite_runs_alone_and_first_on_the_untouched_journal(self) -> None:
        self.assertEqual(schema.LIVE_ONLY["journal-restore"], "journal_restore_live")
        alone = inspect.getsource(schema.live_only)
        self.assertLess(alone.index("build_cli()"), alone.index("restore_live(prepared_journal(cluster))"))
        quick = inspect.getsource(schema.quick_cluster)
        self.assertLess(quick.index("if not full:"), quick.index("restore_live(pg)"))
        self.assertLess(quick.index("restore_live(pg)"), quick.index("negative_controls(pg) +"))
        self.assertIn("e2e_clickhouse(one_secret=True)", inspect.getsource(schema.restore_live))

    def test_restore_suite_refuses_single_tests(self) -> None:
        with patch.object(schema, "build_cli"), patch.object(schema.transport, "Postgres") as cluster:
            with self.assertRaisesRegex(AssertionError, "--test is not supported"):
                schema.live_only("journal-restore", ["restore_cursor_rollback_under_the_failover_login"])
        cluster.assert_not_called()

    def test_fast_parts_settings_are_read_from_the_test_file(self) -> None:
        expected = schema.expected_fast_parts(schema.FAST_PARTS)
        self.assertEqual(expected["old_parts_lifetime"], "1")
        self.assertIn("merge_tree_clear_old_parts_interval_seconds", expected)

    def test_empty_fast_parts_file_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            empty = Path(scratch) / "x.xml"
            empty.write_text("<clickhouse><merge_tree/></clickhouse>")
            with self.assertRaisesRegex(RuntimeError, "no <merge_tree> settings"):
                schema.expected_fast_parts(empty)
            with self.assertRaises(FileNotFoundError):
                schema.expected_fast_parts(Path(scratch) / "missing.xml")

    def test_setting_not_picked_up_is_reported(self) -> None:
        expected = {"old_parts_lifetime": "1", "cleanup_delay_period": "1"}
        self.assertEqual(schema.fast_parts_mismatches(expected, dict(expected)), [])
        self.assertEqual(len(schema.fast_parts_mismatches(expected, {"old_parts_lifetime": "480", "cleanup_delay_period": "1"})), 1)
        self.assertEqual(len(schema.fast_parts_mismatches(expected, {})), 2)

    def test_unapplied_config_stops_the_step(self) -> None:
        with patch.object(schema, "read_merge_tree_settings", return_value={}):
            with self.assertRaisesRegex(AssertionError, "did not pick up"):
                schema.assert_fast_parts_applied("http://127.0.0.1:1", "x")

    def test_fast_parts_environment_restores_the_env(self) -> None:
        @contextlib.contextmanager
        def fake():
            yield {"METRILARK__CLICKHOUSE__URL": "http://throwaway"}
        before = dict(schema.os.environ)
        with patch.object(schema, "e2e_clickhouse", fake):
            with schema.fast_parts_environment():
                self.assertEqual(schema.os.environ["METRILARK__CLICKHOUSE__URL"], "http://throwaway")
        self.assertEqual(dict(schema.os.environ), before)

    def test_environment_is_restored_when_the_body_raises(self) -> None:
        @contextlib.contextmanager
        def fake():
            yield {"METRILARK__CLICKHOUSE__URL": "http://throwaway"}
        before = dict(schema.os.environ)
        with patch.object(schema, "e2e_clickhouse", fake):
            with self.assertRaises(ValueError):
                with schema.fast_parts_environment():
                    raise ValueError("body failed")
        self.assertEqual(dict(schema.os.environ), before)

    def test_applied_check_refuses_wrong_value_and_absent_setting(self) -> None:
        expected = schema.expected_fast_parts(schema.FAST_PARTS)
        name = sorted(expected)[0]
        wrong = {**expected, name: "480"}
        absent = {key: value for key, value in expected.items() if key != name}
        for answer in (wrong, absent):
            with patch.object(schema, "read_merge_tree_settings", return_value=answer):
                with self.assertRaisesRegex(AssertionError, name):
                    schema.assert_fast_parts_applied("http://127.0.0.1:1", "x")
        with patch.object(schema, "read_merge_tree_settings", return_value=dict(expected)):
            schema.assert_fast_parts_applied("http://127.0.0.1:1", "x")

    def test_empty_setting_value_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "x.xml"
            path.write_text("<clickhouse><merge_tree><old_parts_lifetime/></merge_tree></clickhouse>")
            with self.assertRaisesRegex(RuntimeError, "empty value"):
                schema.expected_fast_parts(path)

    def test_scanner_accepts_all_owners_and_computed_hash(self) -> None:
        self.scan_fixture()

    def test_scanner_accepts_acquisition_variants_and_uppercase_sql(self) -> None:
        for acquisition in LOCK_ACQUISITIONS:
            for name in (acquisition, acquisition.upper()):
                with self.subTest(acquisition=name):
                    self.scan_fixture(f"SELECT {name}(10601, 5);", uppercase_sql=True)

    def test_scanner_rejects_unknown_key(self) -> None:
        for acquisition in LOCK_ACQUISITIONS:
            for name in (acquisition, acquisition.upper()):
                with self.subTest(acquisition=name), self.assertRaisesRegex(AssertionError, "unregistered advisory lock"):
                    self.scan_fixture(f"SELECT {name}(10601, 99);")

    def test_scanner_rejects_wrong_owner(self) -> None:
        for acquisition in LOCK_ACQUISITIONS:
            for name in (acquisition, acquisition.upper()):
                with self.subTest(acquisition=name), self.assertRaisesRegex(AssertionError, "wrong owner"):
                    self.scan_fixture(f"SELECT {name}(10601, 3);")

    def test_scanner_key_one_only_in_the_two_processing_leaders(self) -> None:
        # 4-07 D-3: worker_reader and failover take key 1 through their own functions.
        self.assertEqual(schema.ADVISORY_LOCKS[(10601, 1)],
                         ("journal.processing_leader_try", "journal.processing_leader_try_failover"))
        with self.assertRaisesRegex(AssertionError, "wrong owner"):
            self.scan_fixture("CREATE FUNCTION journal.lifecycle_leader_try() AS $f$ SELECT pg_try_advisory_lock(10601, 1) $f$;")
        with self.assertRaisesRegex(AssertionError, "wrong owner"):
            self.scan_fixture("SELECT pg_advisory_lock(10601, 1);")
        with self.assertRaisesRegex(AssertionError, "wrong owner"):
            self.scan_fixture(rust={"crates/ingestion/src/worker_probe.rs": '"SELECT pg_try_advisory_lock(10601, 1)"'})

    def test_scanner_rejects_any_direct_call_in_leader_modules(self) -> None:
        calls = (*LOCK_ACQUISITIONS, "pg_advisory_unlock", "pg_advisory_unlock_shared", "pg_advisory_unlock_all")
        for module in schema.LEADER_MODULES:
            for name in calls:
                with self.subTest(module=module, call=name), self.assertRaisesRegex(AssertionError, "direct advisory call"):
                    self.scan_fixture(rust={module + "probe.rs": f'"SELECT pg_catalog.{name}(7)"'})

    def test_scanner_comments_cannot_supply_missing_acquisition(self) -> None:
        with self.assertRaisesRegex(AssertionError, "missing acquisitions"):
            self.scan_fixture(omit_sampler=True)

    def scan_fixture(self, extra: str = "", *, rust: dict[str, str] | None = None,
                     omit_sampler: bool = False, uppercase_sql: bool = False) -> None:
        functions = "".join(
            f"CREATE FUNCTION journal.{name}() AS $$ SELECT pg_try_advisory_lock(10601, {key}); $$;\n"
            for name, key in (("processing_leader_try", 1), ("processing_leader_try_failover", 1),
                              ("lifecycle_leader_try", 3), ("cleanup_leader_try", 4)))
        with tempfile.TemporaryDirectory(prefix="journal-lock-test-") as directory:
            root = Path(directory)
            sources = {
                "migrations/journal/probe.up.sql": (
                    "CREATE FUNCTION journal.bootstrap_dataset() AS $$ SELECT pg_advisory_xact_lock(10601, 2); $$;\n"
                    "-- pg_advisory_lock(10601, 99)\nSELECT pg_advisory_xact_lock(v_hash);\n" + functions +
                    "CREATE FUNCTION journal.cleanup_leader_release() AS $$ SELECT pg_advisory_unlock(10601, 4); $$;\n"
                    "CREATE FUNCTION journal.sampler_leader_try() AS $$\n"
                    "-- pg_try_advisory_lock(10601, 5)\n/* pg_try_advisory_lock(10601, 5) */\n" +
                    ("" if omit_sampler else "SELECT pg_try_advisory_lock(10601, 5);\n") + extra + "\n$$;\n"),
                # Leader modules mention the functions and read pg_locks; comments are not calls.
                "crates/ingestion/src/journal_lifecycle/probe.rs": (
                    '"SELECT journal.lifecycle_leader_try()" // pg_advisory_lock(10601, 3)\n'
                    "\"SELECT EXISTS (SELECT FROM pg_catalog.pg_locks AS l WHERE l.locktype = 'advisory')\""),
                "crates/ingestion/src/journal_cleanup/probe.rs": '"SELECT journal.cleanup_leader_try()"\n"SELECT journal.cleanup_leader_release()"',
                "crates/ingestion/src/budget_sampler/probe.rs": '/* pg_advisory_lock(10601, 5) */ "SELECT journal.sampler_leader_try()"',
                # Another database's lock outside the leader modules (the salt rotator).
                "crates/ingestion/src/salt_probe.rs": '"SELECT pg_try_advisory_lock($1)"\n"SELECT pg_advisory_unlock($1)"',
                **(rust or {}),
            }
            for name, source in sources.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source.upper() if uppercase_sql and path.suffix == ".sql" else source)
            schema.advisory_lock_selftest(root)

if __name__ == "__main__":
    unittest.main()
