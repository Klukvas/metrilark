"""Tests of the release-order step (4-09 S14): the repository case, and a
negative case per rule: a swapped rollout, a skipped migration, a rollback
that migrates, an item operations names that no step does, a dry-run that
reaches out.
"""
from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


ORDER = load("release_order_under_test", "scripts/ci/release_order.py")
ROLLOUT, _ = ORDER.rollout_steps(ORDER.paragraph_items(ORDER.OPERATIONS.read_text()))
RELEASE = [*ORDER.PREPARE, *ROLLOUT, ORDER.CLOSE]
ROLLBACK = ["preflight", "restore", "tracker-alias", "caddy", "web", "ingest", "api", "worker", "record"]
DATA = """data_services() {
  local node
  for node in "${NODES[@]}"; do
    on "$node" "set -e
      $(deploy_dir)/host/compose.sh up --detach --wait --no-deps \\$services"
  done
}
"""


class ParagraphTests(unittest.TestCase):
    def test_operations_order(self) -> None:
        self.assertEqual(ROLLOUT, ["migrate", "migrate-clickhouse", "worker", "api", "ingest", "web", "caddy",
                                   "tracker-alias"])

    def test_caddy_comes_after_ingest(self) -> None:
        self.assertLess(ROLLOUT.index("ingest"), ROLLOUT.index("caddy"))
        self.assertNotIn("caddy", ORDER.PREPARE)

    def test_an_item_no_step_does_is_refused(self) -> None:
        text = "**Порядок.** Выкат: `metrilark migrate` и `metrilark migrate-journal` → прогрев кэша (новое) → worker. Дальше."
        steps, problems = ORDER.rollout_steps(ORDER.paragraph_items(text))
        self.assertEqual(steps, ["migrate", "worker"])
        self.assertEqual(problems, ["operations: «прогрев кэша» maps onto no release step (ROLLOUT_ITEMS)"])

    def test_nested_parentheses_are_dropped(self) -> None:
        self.assertEqual(ORDER.without_parentheses("api (a (b) c) x"), "api x")


class ReleaseTests(unittest.TestCase):
    def test_the_described_release_passes(self) -> None:
        self.assertEqual(ORDER.check_release(RELEASE, ROLLOUT), [])

    def test_worker_after_api_is_refused(self) -> None:
        swapped = list(RELEASE)
        worker, api = swapped.index("worker"), swapped.index("api")
        swapped[worker], swapped[api] = "api", "worker"
        self.assertIn("differs from operations", ORDER.check_release(swapped, ROLLOUT)[0])

    def test_skipped_clickhouse_migration_is_refused(self) -> None:
        skipped = [name for name in RELEASE if name != "migrate-clickhouse"]
        self.assertEqual(ORDER.check_release(skipped, ROLLOUT),
                         ["release: step migrate-clickhouse appears 0 times, not once"])

    def test_preparation_inside_the_rollout_is_refused(self) -> None:
        moved = [name for name in RELEASE if name != "data"]
        moved.insert(moved.index("worker"), "data")
        self.assertTrue(ORDER.check_release(moved, ROLLOUT))


class RollbackTests(unittest.TestCase):
    def test_the_described_rollback_passes(self) -> None:
        self.assertEqual(ORDER.check_rollback(ROLLBACK, ROLLOUT), [])

    def test_a_down_migration_is_refused(self) -> None:
        migrating = [*ROLLBACK[:2], "migrate", *ROLLBACK[2:]]
        self.assertEqual(ORDER.check_rollback(migrating, ROLLOUT)[0],
                         "rollback: migrate would roll the schema back or forward")

    def test_rollout_order_on_rollback_is_refused(self) -> None:
        forward = ["preflight", "restore", "worker", "api", "ingest", "web", "caddy", "tracker-alias", "record"]
        self.assertIn("operations want", ORDER.check_rollback(forward, ROLLOUT)[0])

    def test_a_rollback_without_caddy_is_refused(self) -> None:
        self.assertIn("operations want", ORDER.check_rollback([n for n in ROLLBACK if n != "caddy"], ROLLOUT)[0])


class DataStepTests(unittest.TestCase):
    def test_a_data_step_with_no_deps_passes(self) -> None:
        self.assertEqual(ORDER.check_data_step(DATA), [])

    def test_a_data_step_without_no_deps_is_refused(self) -> None:
        problems = ORDER.check_data_step(DATA.replace(" --no-deps", ""))
        self.assertEqual(len(problems), 1)
        self.assertIn("without --no-deps", problems[0])

    def test_a_missing_data_function_is_refused(self) -> None:
        self.assertEqual(ORDER.check_data_step("data() {\n}\n"), ["release.sh: no data_services() function"])

    def test_the_repository_data_step_uses_no_deps(self) -> None:
        self.assertEqual(ORDER.check_data_step(ORDER.RELEASE.read_text()), [])

    def test_the_host_data_step_uses_no_deps(self) -> None:
        script = ORDER.host_source()
        self.assertEqual(ORDER.check_data_step(script, "host-deploy.sh"), [])
        self.assertTrue(ORDER.check_data_step(script.replace("--no-deps", ""), "host-deploy.sh"))

    def test_the_host_check_reads_every_sourced_part(self) -> None:
        self.assertIn("data_services() {", ORDER.host_source())
        saved = ORDER.HOST_DEPLOY_PARTS
        try:
            ORDER.HOST_DEPLOY_PARTS = (*saved, ORDER.ROOT / "scripts/deploy/host-deploy.d/absent.sh")
            problems = ORDER.check_host([], Path("/nonexistent"), Path("/nonexistent"))
        finally:
            ORDER.HOST_DEPLOY_PARTS = saved
        self.assertEqual(len(problems), 1)
        self.assertIn("absent.sh", problems[0])


HOST_RELEASE = [*ORDER.HOST_PREPARE, *ROLLOUT, ORDER.CLOSE]


class HostTests(unittest.TestCase):
    """scripts/deploy/host-deploy.sh (stage 6): its own preparation, the same rollout."""

    def test_the_host_release_passes_with_its_preparation_only(self) -> None:
        self.assertEqual(ORDER.check_release(HOST_RELEASE, ROLLOUT, ORDER.HOST_PREPARE), [])
        self.assertTrue(ORDER.check_release(HOST_RELEASE, ROLLOUT))
        self.assertTrue(ORDER.check_release(RELEASE, ROLLOUT, ORDER.HOST_PREPARE))

    def test_a_reordered_host_preparation_is_refused(self) -> None:
        swapped = list(HOST_RELEASE)
        swapped[2], swapped[4] = swapped[4], swapped[2]
        self.assertIn("before the rollout only", ORDER.check_release(swapped, ROLLOUT, ORDER.HOST_PREPARE)[0])

    def test_the_repository_host_plans_follow_operations(self) -> None:
        rollout, problems = ORDER.rollout_steps(ORDER.paragraph_items(ORDER.OPERATIONS.read_text()))
        self.assertEqual(problems, [])
        with tempfile.TemporaryDirectory() as scratch:
            stubs = Path(scratch) / "bin"
            stubs.mkdir()
            self.assertEqual(ORDER.check_host(rollout, stubs, Path(scratch)), [])

    def test_a_host_dry_run_without_its_result_line_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            script = Path(scratch) / "host.sh"
            script.write_text('echo "step preflight: x"\n')
            steps, failure = ORDER.host_dry_run([ORDER.HOST_SHA], Path(scratch), Path(scratch), script)
        self.assertEqual(steps, [])
        self.assertIn("did not end with", failure)


INGEST = '''ingest() { ingest_walk main secondary; }
ingest_back() { ingest_walk secondary main; }

ingest_walk() {
  local first="$1" second="$2"
  first_state="$(ingest_ready "$first" 3)" || true
  second_state="$(ingest_ready "$second" 3)" || true
  if [[ "$first_state" == 200 && "$second_state" != 200 ]]; then
    ingest_on "$second" "$first" "$first_state"
    ingest_on "$first" "$second" 200
    return 0
  fi
  ingest_on "$first" "$second" "$second_state"
  ingest_on "$second" "$first" 200
}

ingest_ready() {
  probe="curl --noproxy '*' http://x:9102/readyz"
}

ingest_on() {
  # one node, then the gate
  restart "$1" ingest
  ingest_gate "$@"
}

ingest_gate() {
  if ! status="$(ingest_ready "$node" 45)"; then
    die "not ready"
  fi
  edge_gate "$1" 30
}
'''


class IngestGateTests(unittest.TestCase):
    def test_a_gated_ingest_step_passes(self) -> None:
        self.assertEqual(ORDER.check_ingest_gate(INGEST), [])

    def test_restarting_ingest_without_the_walk_is_refused(self) -> None:
        script = INGEST.replace("ingest() { ingest_walk main secondary; }",
                                "ingest() { restart main ingest; restart secondary ingest; }")
        problems = ORDER.check_ingest_gate(script)
        self.assertEqual(problems, ["release.sh: ingest() is not `ingest_walk main secondary`"])

    def test_a_rollback_in_rollout_order_is_refused(self) -> None:
        script = INGEST.replace("ingest_back() { ingest_walk secondary main; }",
                                "ingest_back() { ingest_walk main secondary; }")
        self.assertEqual(ORDER.check_ingest_gate(script), ["release.sh: ingest_back() is not `ingest_walk secondary main`"])

    def test_a_walk_without_asking_both_first_or_without_the_swap_is_refused(self) -> None:
        swap = ('  if [[ "$first_state" == 200 && "$second_state" != 200 ]]; then\n'
                '    ingest_on "$second" "$first" "$first_state"\n    ingest_on "$first" "$second" 200\n'
                '    return 0\n  fi\n')
        for broken in (INGEST.replace('  second_state="$(ingest_ready "$second" 3)" || true\n', ""),
                       INGEST.replace(swap, "")):
            with self.subTest(broken=broken[:40]):
                problems = ORDER.check_ingest_gate(broken)
                self.assertEqual(len(problems), 1)
                self.assertIn("ingest_walk() does not ask both nodes first", problems[0])

    def test_a_gate_dropped_from_ingest_on_is_refused(self) -> None:
        problems = ORDER.check_ingest_gate(INGEST.replace('  ingest_gate "$@"\n', ""))
        self.assertEqual(problems, ['release.sh: ingest_on() is not `restart "$1" ingest` then `ingest_gate "$@"`'])

    def test_a_commented_out_gate_is_refused(self) -> None:
        for commented in (INGEST.replace('  ingest_gate "$@"\n', '  # ingest_gate "$@"\n'),
                          INGEST.replace('  edge_gate "$1" 30\n', '  : # edge_gate "$1" 30\n'),
                          INGEST.replace("ingest() { ingest_walk main secondary; }",
                                         "ingest() {\n  # ingest_walk main secondary\n  restart main ingest\n}")):
            with self.subTest(commented=commented[:30]):
                self.assertTrue(ORDER.check_ingest_gate(commented))

    def test_a_gate_without_readyz_noproxy_or_the_routed_check_is_refused(self) -> None:
        for dropped in ("/readyz", "--noproxy '*'", "edge_gate"):
            with self.subTest(dropped=dropped):
                self.assertEqual(len(ORDER.check_ingest_gate(INGEST.replace(dropped, "x"))), 1)

    def test_the_repository_ingest_step_is_gated(self) -> None:
        self.assertEqual(ORDER.check_ingest_gate((ROOT / "scripts/release.sh").read_text()), [])


APP_STEPS = '''
api() {
  restart main api
  api_gate
}
web() {
  restart main web
  web_gate
}
api_gate() {
  probe="curl --noproxy '*' http://x:9101/readyz"
  if ! status="$(poll_until main 45 2 "$probe" '^200$')"; then
    die "not ready"
  fi
}
web_gate() {
  if ! status="$(poll_until main 30 2 "$probe" '^[1-4]..$')"; then
    die "no answer"
  fi
}
'''


class AppGateTests(unittest.TestCase):
    def test_gated_api_and_web_steps_pass(self) -> None:
        self.assertEqual(ORDER.check_app_gates(APP_STEPS), [])

    def test_a_step_without_its_gate_is_refused(self) -> None:
        for name in ("api", "web"):
            with self.subTest(name=name):
                problems = ORDER.check_app_gates(APP_STEPS.replace(f"  {name}_gate\n}}", "}", 1))
                self.assertIn(f"release.sh: {name}() is not `restart main {name}` then `{name}_gate`", problems)

    def test_a_commented_out_gate_or_a_gate_without_its_wait_or_die_is_refused(self) -> None:
        for broken in (APP_STEPS.replace("  api_gate\n}", "  # api_gate\n}", 1),
                       APP_STEPS.replace('    die "no answer"\n', "    :\n"),
                       APP_STEPS.replace("poll_until main 45", "x")):
            with self.subTest(broken=broken[:30]):
                self.assertTrue(ORDER.check_app_gates(broken))

    def test_an_api_gate_without_readyz_or_noproxy_is_refused(self) -> None:
        for dropped in ("/readyz", "--noproxy '*'"):
            with self.subTest(dropped=dropped):
                self.assertTrue(any("api_gate() does not ask" in problem
                                    for problem in ORDER.check_app_gates(APP_STEPS.replace(dropped, "x"))))

    def test_the_repository_api_and_web_steps_are_gated(self) -> None:
        self.assertEqual(ORDER.check_app_gates((ROOT / "scripts/release.sh").read_text()), [])


class DryRunTests(unittest.TestCase):
    def test_a_dry_run_that_reaches_out_is_recorded(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            stubs, log, script = Path(scratch) / "bin", Path(scratch) / "calls.log", Path(scratch) / "release.sh"
            stubs.mkdir()
            log.touch()
            ORDER.make_stubs(stubs, log)
            script.write_text("ssh root@203.0.113.10 true || true\necho 'step preflight: checks'\n")
            steps, failure = ORDER.dry_run(["staging"], stubs, script)
            self.assertEqual((steps, failure), (["preflight"], ""))
            self.assertEqual(log.read_text(), "ssh root@203.0.113.10 true\n")

    def test_a_line_that_is_not_a_step_fails(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            script = Path(scratch) / "release.sh"
            script.write_text("echo 'building images'\n")
            _, failure = ORDER.dry_run(["staging"], Path(scratch), script)
            self.assertIn("not a step", failure)

    def test_repository(self) -> None:
        self.assertEqual(ORDER.check_repository(), [])


if __name__ == "__main__":
    unittest.main()
