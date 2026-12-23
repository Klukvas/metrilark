"""Offline guards around the `integration` exclusions (2026-12-20).

The orphan list of scripts/ci/steps.sh and the backlog item that names it
must agree term by term, and the runners that took excluded tests over must
fail on a stale or missing test name instead of passing on nothing.
"""
from __future__ import annotations

import ast
import importlib.util
import io
import re
import subprocess
import sys
import unittest
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
STEPS = SCRIPTS / "steps.sh"
BACKLOG = ROOT / "docs/backlog/stage-5.md"
BACKLOG_ITEM = "- **Живые тесты без шага CI"
TERM = re.compile(r"^(binary|test)\(.+\)$")


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    # dataclasses look their module up while the class is being built.
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def steps_orphans(text: str) -> list[str]:
    block = re.search(r"^INTEGRATION_ORPHANS=\(\n(.*?)^\)", text, re.M | re.S)
    if block is None:
        raise AssertionError("steps.sh: no INTEGRATION_ORPHANS=( ... ) block")
    return re.findall(r"^\s*'([^']+)'\s*$", block.group(1), re.M)


def steps_count(text: str) -> int:
    found = re.findall(r"^INTEGRATION_ORPHAN_COUNT=(\d+)$", text, re.M)
    if len(found) != 1:
        raise AssertionError(f"steps.sh: expected one INTEGRATION_ORPHAN_COUNT, found {found}")
    return int(found[0])


def backlog_orphans(text: str) -> list[str]:
    lines = text.splitlines()
    starts = [index for index, line in enumerate(lines) if line.startswith(BACKLOG_ITEM)]
    if len(starts) != 1:
        raise AssertionError(f"{BACKLOG.name}: expected one item {BACKLOG_ITEM!r}, found {len(starts)}")
    terms = []
    for line in lines[starts[0] + 1:]:
        if line.startswith("- ") or line.startswith("#"):
            break
        match = re.match(r"^  - `([^`]+)`", line)
        if match:
            terms.append(match.group(1))
    return terms


def integration_exclusion(text: str) -> str:
    body = re.search(r"^step_integration\(\) \{\n(.*?)^\}", text, re.M | re.S)
    if body is None:
        raise AssertionError("steps.sh: no step_integration")
    first = re.search(r'-E "not \((.*?)\)" \|\| return', body.group(1), re.S)
    if first is None:
        raise AssertionError("steps.sh: no first nextest exclusion in step_integration")
    return first.group(1)


class OrphanListTests(unittest.TestCase):
    def setUp(self) -> None:
        self.steps = STEPS.read_text()
        self.orphans = steps_orphans(self.steps)

    def test_backlog_names_the_same_terms(self) -> None:
        listed = backlog_orphans(BACKLOG.read_text())
        self.assertEqual(listed, self.orphans)

    def test_terms_are_exact_and_unique(self) -> None:
        self.assertTrue(self.orphans)
        self.assertEqual(len(self.orphans), len(set(self.orphans)))
        for term in self.orphans:
            with self.subTest(term=term):
                self.assertRegex(term, TERM)
                # One exact name per term keeps the pinned count a test count.
                self.assertTrue(term.startswith("test(="), term)

    def test_pinned_count_matches_the_terms(self) -> None:
        self.assertEqual(steps_count(self.steps), len(self.orphans))

    def test_adopted_tests_stay_excluded_and_left_the_list(self) -> None:
        exclusion = integration_exclusion(self.steps)
        restore = load("journal_restore_live")
        adopted = ["binary(restore_cursor_rollback_live)", "binary(restore_verify_live)",
                   f"test(={restore.REBASE_JOURNAL})", f"test(={restore.REBASE_RESERVATION})"]
        for term in adopted:
            with self.subTest(term=term):
                self.assertIn(term, exclusion)
                self.assertNotIn(term, self.orphans)
        self.assertIn("$orphans", exclusion)

    def test_parsers_reject_a_drifted_copy(self) -> None:
        backlog = "\n".join([f"{BACKLOG_ITEM} (x):** text", "  - `test(=a)` — one", "  - `test(=b)` — two",
                             "- **Next:** `test(=c)`"])
        self.assertEqual(backlog_orphans(backlog), ["test(=a)", "test(=b)"])
        steps = "INTEGRATION_ORPHANS=(\n  # note\n  'test(=a)'\n)\nINTEGRATION_ORPHAN_COUNT=1\n"
        self.assertEqual(steps_orphans(steps), ["test(=a)"])
        self.assertNotEqual(backlog_orphans(backlog), steps_orphans(steps))
        with self.assertRaises(AssertionError):
            steps_count(steps + "INTEGRATION_ORPHAN_COUNT=2\n")


class ProcessingRunnerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.processing = load("journal_processing")

    def test_every_filter_must_be_registered(self) -> None:
        names = set(self.processing.CYCLE_TESTS)
        self.processing.check_listed(names | {"batch_profile_and_backpressure_match_adr"})
        with self.assertRaisesRegex(AssertionError, "replay::full_replay_from_start_matches_reference"):
            self.processing.check_listed(names - {"replay::full_replay_from_start_matches_reference"})

    def test_a_filter_that_matched_nothing_fails(self) -> None:
        ok = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 1.00s"
        empty = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s"
        self.processing.check_one_passed("name", 0, ok)
        for returncode, stdout in ((0, empty), (101, ok), (0, "")):
            with self.subTest(returncode=returncode, stdout=stdout):
                with self.assertRaises(AssertionError):
                    self.processing.check_one_passed("name", returncode, stdout)

    def test_each_filter_runs_on_its_own_clone_dropped_even_on_failure(self) -> None:
        pg = FakeJournal()
        runs: list[str] = []
        ok = "test result: ok. 1 passed; 0 failed; 0 ignored;"

        def fake_run(cmd: list[str], **kwargs: object) -> SimpleNamespace:
            env = kwargs["env"]
            assert isinstance(env, dict)
            runs.append(env["METRILARK_S4_JOURNAL_DATABASE"])
            failed = cmd[len(self.processing.CYCLE_CARGO)] == self.processing.CYCLE_TESTS[-1]
            return SimpleNamespace(returncode=101 if failed else 0, stdout="" if failed else ok, stderr="")

        with mock.patch.object(self.processing.subprocess, "run", fake_run), \
                mock.patch.object(self.processing.sys, "stdout", io.StringIO()), \
                mock.patch.object(self.processing.sys, "stderr", io.StringIO()):
            for index, name in enumerate(self.processing.CYCLE_TESTS[:-1]):
                self.processing.run_cycle_test(pg, {}, {}, index, name)
            last = len(self.processing.CYCLE_TESTS) - 1
            with self.assertRaises(AssertionError):
                self.processing.run_cycle_test(pg, {}, {}, last, self.processing.CYCLE_TESTS[-1])
        expected = [self.processing.cycle_database(i) for i in range(len(self.processing.CYCLE_TESTS))]
        self.assertEqual(runs, expected)
        self.assertEqual(len(set(runs)), len(runs))
        self.assertEqual(pg.cloned, expected)
        self.assertEqual(pg.cluster.dropped, expected)
        self.assertEqual(pg.harness_databases, {"journal"})


class FakeCluster:
    def __init__(self) -> None:
        self.dropped: list[str] = []

    def run(self, sql: str) -> None:
        match = re.fullmatch(r'DROP DATABASE "([^"]+)" WITH \(FORCE\)', sql)
        assert match, sql
        self.dropped.append(match.group(1))


class FakeJournal:
    def __init__(self) -> None:
        self.cluster = FakeCluster()
        self.cloned: list[str] = []
        self.harness_databases = {"journal"}

    def clone(self, name: str) -> SimpleNamespace:
        self.cloned.append(name)
        self.harness_databases.add(name)
        return SimpleNamespace(name=name)


class RestoreRunnerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.restore = load("journal_restore_live")

    def test_listing_must_equal_the_expected_names(self) -> None:
        expected = self.restore.ROLLBACK_TESTS
        listing = "".join(f"{name}: test\n" for name in expected)
        self.restore.check_listing("rollback", self.restore.parse_listing(listing), expected)
        for listed in (set(expected[1:]), set(expected) | {"new_case"}):
            with self.subTest(listed=sorted(listed)):
                with self.assertRaises(AssertionError):
                    self.restore.check_listing("rollback", listed, expected)

    def test_summary_must_name_the_exact_count(self) -> None:
        line = "test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 9.00s"
        self.restore.check_passed("verify", 13, 0, line)
        for count, returncode, stdout in ((12, 0, line), (13, 101, line), (13, 0, line.replace("ok. 13", "ok. 0"))):
            with self.subTest(count=count, returncode=returncode):
                with self.assertRaises(AssertionError):
                    self.restore.check_passed("verify", count, returncode, stdout)

    def test_expected_names_are_unique_and_counted(self) -> None:
        names = [*self.restore.ROLLBACK_TESTS, *self.restore.VERIFY_TESTS, *self.restore.REBASE_LISTED]
        self.assertEqual(len(names), len(set(names)))
        self.assertEqual(self.restore.EXPECTED_COUNT, 8 + 13 + 2)


DEV = ROOT / "scripts/dev"
STEP9_TESTS = ROOT / "crates/ops/tests/restore_step9_live"
# Rust prints it with the name inline or as `{name}`; restore_live.child_marker agrees.
CHILD_MARKER = "child {name} started"
# Pinned on its own: dropping a mode must not shrink the list and the pin together.
OWNED_COUNT = 6


def load_dev(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, DEV / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def runner_tests(runner: str) -> set[str]:
    """Test names a runner passes to `--exact`: its TEST, and restore_step9_live's
    TEST when it runs that runner's module and uses its `["TEST"]`."""
    source = (DEV / runner).read_text()
    names = set()
    for node in ast.parse(source).body:
        if (isinstance(node, ast.Assign) and len(node.targets) == 1
                and isinstance(node.targets[0], ast.Name) and node.targets[0].id == "TEST"
                and isinstance(node.value, ast.Constant)):
            names.add(node.value.value)
    if '["TEST"]' in source and '"restore_step9_live.py"' in source:
        names |= runner_tests("restore_step9_live.py")
    return names


def runner_options(runner: str) -> set[str]:
    options = set()
    for node in ast.walk(ast.parse((DEV / runner).read_text())):
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr == "add_argument" and node.args
                and isinstance(node.args[0], ast.Constant)):
            options.add(node.args[0].value)
    return options


def ownership_problems(modes: tuple, children: tuple) -> list[str]:
    """Every name a mode claims must really be invoked by its runner."""
    by_name = {child.name: child for child in children}
    problems = []
    for mode in modes:
        if not (DEV / mode.runner).is_file():
            problems.append(f"{mode.name}: no runner {mode.runner}")
            continue
        unknown = set(mode.args) - runner_options(mode.runner)
        if unknown:
            problems.append(f"{mode.name}: {mode.runner} has no option {sorted(unknown)}")
        for name in mode.direct:
            if name not in runner_tests(mode.runner):
                problems.append(f"{mode.name}: {mode.runner} never runs --exact {name}")
        runner_source = (DEV / mode.runner).read_text()
        for name in mode.children:
            child = by_name.get(name)
            if child is None:
                problems.append(f"{mode.name}: {name} is no registered child")
                continue
            spawner = (STEP9_TESTS / child.spawned_in).read_text()
            if '"--exact"' not in spawner or f'"{name}"' not in spawner:
                problems.append(f"{mode.name}: {child.spawned_in} does not spawn --exact {name}")
            # The live proof: the spawn prints the marker the step counts per mode.
            if (f'"{CHILD_MARKER.format(name=name)}"' not in spawner
                    and f'"{CHILD_MARKER}"' not in spawner):
                problems.append(f"{mode.name}: {child.spawned_in} prints no start marker for {name}")
            gate = dict(child.gates).get(mode.runner)
            if gate is None or gate not in runner_source:
                problems.append(f"{mode.name}: {mode.runner} does not pass the gate of {name}")
    return problems


class RestoreLiveOwnershipTests(unittest.TestCase):
    def setUp(self) -> None:
        self.live = load("restore_live")
        self.steps = STEPS.read_text()

    def test_every_owned_test_is_invoked_by_a_mode_that_claims_it(self) -> None:
        self.assertEqual(ownership_problems(self.live.MODES, self.live.CHILDREN), [])
        claimed = {name for mode in self.live.MODES for name in (*mode.direct, *mode.children)}
        self.assertEqual(set(self.live.owned()), claimed)
        self.assertEqual(len(self.live.owned()), len(set(self.live.owned())))
        self.assertEqual(len(self.live.owned()), OWNED_COUNT)
        for child in self.live.CHILDREN:
            self.assertEqual(self.live.child_marker(child.name), CHILD_MARKER.format(name=child.name))

    def test_local_images_are_the_runners_own(self) -> None:
        openssh = load_dev("restore_openssh")
        images = {image for mode in self.live.MODES for image in mode.images}
        self.assertEqual(images, {openssh.IMAGE})
        claiming = {mode.name for mode in self.live.MODES if "--openssh" in mode.args}
        self.assertEqual(claiming, {mode.name for mode in self.live.MODES if mode.images})

    def test_a_claim_no_runner_makes_fails(self) -> None:
        mode, child = self.live.Mode, self.live.Child
        cases = [
            (mode("x", "restore_step9_live.py", (), 1, ("no::such::test",)), ()),
            (mode("x", "restore_step9_live.py", ("--no-such-mode",), 1, ()), ()),
            (mode("x", "restore_step9_live.py", (), 1, (), ("archive_run::isolated::children::publish",)),
             self.live.CHILDREN),
            (mode("x", "restore_step9_live.py", (), 1, (), ("archive_run::handoff::writer_process",)),
             (child("archive_run::handoff::writer_process", "archive_isolated.rs",
                    (("restore_step9_live.py", 'exercise("selected"'),)),)),
            (mode("x", "restore_step9_live.py", (), 1, (), ("unregistered",)), ()),
        ]
        for modes, children in cases:
            with self.subTest(mode=modes):
                self.assertTrue(ownership_problems((modes,), children))

    def test_owned_and_orphans_are_disjoint(self) -> None:
        orphans = {term[len("test(="):-1] for term in steps_orphans(self.steps)}
        self.assertFalse(orphans & set(self.live.owned()))

    def test_integration_excludes_exactly_the_owned_filter(self) -> None:
        exclusion = integration_exclusion(self.steps)
        self.assertIn("$owned", exclusion)
        body = re.search(r"^step_integration\(\) \{\n(.*?)^\}", self.steps, re.M | re.S).group(1)
        self.assertIn('owned="$(restore_live_owned)"', body)
        self.assertIn("check_restore_live_owned", body)
        self.assertRegex(self.steps, r"(?m)^restore_live_owned\(\) \{ python3 -I \"\$RESTORE_LIVE\" --integration-filter; \}$")
        self.assertRegex(self.steps, r"(?m)^RESTORE_LIVE=scripts/ci/restore_live\.py$")
        terms = self.live.integration_filter(self.live.owned()).split(" | ")
        self.assertEqual(len(terms), len(self.live.owned()))
        for term in terms:
            with self.subTest(term=term):
                self.assertRegex(term, TERM)
                self.assertTrue(term.startswith("test(="), term)
        self.assertIn("test(=held::remote::process::step_nine_across_process_exits)", terms)

    def test_step_is_deferred_and_runs_every_mode(self) -> None:
        lib = (ROOT / "scripts/ci/lib.sh").read_text()
        deferred = re.search(r'^DEFERRED_STEPS="([^"]+)"', lib, re.M).group(1).split(",")
        self.assertIn("restore-live", deferred)
        self.assertIn('"restore-live:(deferred, --full only)', (ROOT / "scripts/ci.sh").read_text())
        body = re.search(r"^step_restore_live\(\) \{\n(.*?)^\}", self.steps, re.M | re.S).group(1)
        self.assertIn("check_restore_live_owned || return $?", body)
        self.assertRegex(body, r'(?m)^  python3 -I "\$RESTORE_LIVE"$')
        names = [mode.name for mode in self.live.MODES]
        self.assertEqual(len(names), len(set(names)))
        self.assertTrue(all(mode.budget > 0 for mode in self.live.MODES))


class RestoreLiveRunTests(unittest.TestCase):
    def setUp(self) -> None:
        self.live = load("restore_live")
        self.mode = self.live.MODES[0]

    def run_with(self, wait: object, leaked: list[str], *, output: str = "", mode: object = None,
                 broken: str = "") -> tuple[object, list[list[str]], FakeProcess]:
        """Run one mode on fakes; `broken` names a docker subcommand that fails."""
        process = FakeProcess(wait, output)
        docker: list[list[str]] = []

        def fake_run(cmd: list[str], **kwargs: object) -> SimpleNamespace:
            docker.append(cmd)
            if cmd[1] == broken:
                raise subprocess.CalledProcessError(1, cmd, "", "line 1\nCannot connect to the Docker daemon\n")
            return SimpleNamespace(returncode=0, stdout="\n".join(leaked) if cmd[1] == "ps" else "", stderr="")

        started: list[object] = []

        def fake_popen(*args: object, **kwargs: object) -> FakeProcess:
            started.append(args)
            return process

        with mock.patch.object(self.live.subprocess, "Popen", fake_popen), \
                mock.patch.object(self.live.subprocess, "run", fake_run), \
                mock.patch.object(self.live.sys, "stdout", io.StringIO()):
            outcome = self.live.run_mode(mode or self.mode, "run")
        process.started = bool(started)
        return outcome, docker, process

    def test_a_green_mode_passes_and_looks_only_for_its_label(self) -> None:
        outcome, docker, _ = self.run_with(0, [])
        self.assertIsNone(outcome.failure)
        self.assertEqual(docker, [["docker", "ps", "-aq", "--filter",
                                   f"label=metrilark.restore-live=run-{self.mode.name}"]])

    def test_failure_overrun_and_leftovers_fail_the_mode(self) -> None:
        outcome, _, _ = self.run_with(101, [])
        self.assertEqual(outcome.failure, "exit 101")
        outcome, _, process = self.run_with(None, [])
        self.assertIn("over its budget", outcome.failure)
        self.assertEqual(process.signals, [self.live.signal.SIGINT])
        outcome, docker, _ = self.run_with(0, ["abc", "def"])
        self.assertIn("left 2 container(s)", outcome.failure)
        self.assertEqual(docker[-1], ["docker", "rm", "-f", "abc", "def"])

    def test_a_claimed_child_must_have_started(self) -> None:
        mode = next(m for m in self.live.MODES if m.name == "hours-selected")
        markers = "".join(f"{self.live.child_marker(name)}\n" for name in mode.children)
        outcome, _, _ = self.run_with(0, [], output=f"noise\n{markers}", mode=mode)
        self.assertIsNone(outcome.failure)
        outcome, _, _ = self.run_with(0, [], output=markers.replace("read_back", "other"), mode=mode)
        self.assertEqual(outcome.failure, "never started child archive_run::isolated::children::read_back")

    def test_a_docker_failure_fails_the_mode_not_the_step(self) -> None:
        outcome, _, _ = self.run_with(0, [], broken="ps")
        self.assertIn("leftover check failed: docker ps exit 1", outcome.failure)
        self.assertIn("Cannot connect to the Docker daemon", outcome.failure)

    def test_a_missing_local_image_fails_before_the_runner(self) -> None:
        mode = next(m for m in self.live.MODES if m.images)
        outcome, docker, process = self.run_with(0, [], mode=mode, broken="image")
        self.assertIn("metrilark-restore-ssh:bookworm missing", outcome.failure)
        self.assertIn("scripts/dev/restore_openssh.py", outcome.failure)
        self.assertFalse(process.started)
        self.assertFalse(any(cmd[1] in ("build", "pull") for cmd in docker))
        outcome, _, process = self.run_with(0, [], mode=mode)
        self.assertIsNone(outcome.failure)
        self.assertTrue(process.started)

    def test_report_fails_when_any_mode_failed(self) -> None:
        outcome = self.live.Outcome
        with mock.patch.object(self.live.sys, "stdout", io.StringIO()):
            self.assertTrue(self.live.report([outcome("a", 1, None)]))
            self.assertFalse(self.live.report([outcome("a", 1, None), outcome("b", 1, "exit 1")]))


class FakeProcess:
    """`wait` returns the code, or overruns once when it is None."""

    def __init__(self, code: object, output: str = "") -> None:
        self.code = code
        self.stdout = io.StringIO(output)
        self.signals: list[object] = []
        self.started = False

    def wait(self, timeout: float | None = None) -> int:
        if self.code is None and not self.signals:
            raise subprocess.TimeoutExpired("runner", timeout or 0)
        return 0 if self.code is None else int(self.code)

    def send_signal(self, value: object) -> None:
        self.signals.append(value)

    def kill(self) -> None:
        self.signals.append("kill")


class ServicesLaunchCountTests(unittest.TestCase):
    def setUp(self) -> None:
        self.services = load_dev("restore_services_live")

    def test_the_inner_launches_must_all_appear_in_order(self) -> None:
        launches = self.services.LAUNCHES
        self.assertEqual(len(launches), 17)
        output = "\n".join(["running 1 test", *launches, "test result: ok. 1 passed; 0 failed"])
        self.services.check_launches(output)
        for broken in (launches[1:], launches[:-1], (*launches, launches[0]), tuple(reversed(launches))):
            with self.subTest(count=len(broken)):
                with self.assertRaises(RuntimeError):
                    self.services.check_launches("\n".join(broken))

    def test_every_counted_case_is_a_case_of_the_fixture(self) -> None:
        sources = {
            "pair": (STEP9_TESTS / "supervised_fixture.rs").read_text(),
            "retained": (STEP9_TESTS / "supervised_fixture.rs").read_text()
            + (STEP9_TESTS / "supervised_retained.rs").read_text(),
        }
        for line in self.services.LAUNCHES:
            kind, _, case, _ = line.split(" ")
            with self.subTest(line=line):
                self.assertIn(f'"{case}"', sources[kind])
        for name in ("supervised.rs", "supervised_retained.rs"):
            kind = "pair" if name == "supervised.rs" else "retained"
            self.assertIn(f'"{kind} launch {{case}} passed"', (STEP9_TESTS / name).read_text())


if __name__ == "__main__":
    unittest.main()
