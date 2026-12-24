"""Exercise the runner in isolated stubs; never execute scripts/ci.sh or Docker."""
from __future__ import annotations

import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def run_stub(body: str) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory(prefix="ci-lib-test-") as directory:
        # A stub is a local run unless its body says otherwise.
        script = '''set -Eeuo pipefail
unset CI GITHUB_ACTIONS
ROOT="$1"
source "$ROOT/scripts/ci/lib.sh"
CI_WORK="$2"
CI_ENV_FILE="$CI_WORK/env"
CI_SERVICES_FLAG="$CI_WORK/services-up"
CI_SKIP_FILE="$CI_WORK/skip-reason"
acquire_lock() { :; }
STEPS=("postgres-schema:stub" "journal-schema:stub" "journal-live:stub" "other:stub")
MANDATORY_STEPS="postgres-schema,journal-schema"
DEFERRED_STEPS="journal-live,other"
step_postgres_schema() { :; }
step_journal_schema() { :; }
step_journal_live() { echo live-ran; }
step_other() { :; }
python3() { echo 'required: stub journal change'; }
docker() { command date +%s; }
''' + body
        return subprocess.run(["bash", "-c", script, "bash", str(ROOT), directory], text=True,
                              capture_output=True, check=False)


class CiLibTests(unittest.TestCase):
    def test_step_registration_bijection(self) -> None:
        entry = (ROOT / "scripts/ci.sh").read_text().split("STEPS=(", 1)[1].split("\n)", 1)[0]
        registered = re.findall(r'^  "([a-z0-9-]+):', entry, re.M)
        implemented = re.findall(r"^step_(\w+)\(\)", (ROOT / "scripts/ci/steps.sh").read_text(), re.M)
        self.assertEqual(len(registered), len(set(registered)))
        self.assertEqual({name.replace("-", "_") for name in registered}, set(implemented))

    def test_membership_and_disjoint_policy(self) -> None:
        lib = (ROOT / "scripts/ci/lib.sh").read_text()
        entry = (ROOT / "scripts/ci.sh").read_text()
        sets = [set(re.search(rf'^{name}="([^"]+)"', lib, re.M).group(1).split(","))
                for name in ("MANDATORY_STEPS", "DEFERRED_STEPS")]
        self.assertTrue({"postgres-schema", "journal-schema"} <= sets[0])
        self.assertFalse(sets[0] & sets[1])
        for step in sets[0] | sets[1]:
            self.assertIn(f'"{step}:', entry)

    def test_heavy_steps_stay_deferred(self) -> None:
        # Each of these needs Docker, a browser or minutes of live fixtures; the
        # default run must not start them. A new heavy step is listed here on purpose.
        lib = (ROOT / "scripts/ci/lib.sh").read_text()
        deferred = set(re.search(r'^DEFERRED_STEPS="([^"]+)"', lib, re.M).group(1).split(","))
        self.assertEqual(deferred, {
            "journal-live", "frontend", "live-e2e", "stage1-gate", "stage1-enumeration",
            "integration", "restore-live", "caddy", "privacy-canary", "get-safety", "response-schemas",
            "schemathesis", "compat", "adr0008", "sdk-live", "overload-live",
            "e2e-golden", "ch-backup", "restore-drill", "ch-upgrade-smoke", "staging-smoke",
        })

    def test_mandatory_skip_is_failure(self) -> None:
        result = run_stub('FULL=1\nstep_journal_schema() { skip_because "no fixture"; }\nrun_steps')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("journal-schema: FAILED (exit 3", result.stdout)

    def test_partial_only_label(self) -> None:
        result = run_stub('ONLY=journal-schema\nrun_steps')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("partial: --only journal-schema", result.stdout)
        self.assertNotIn("live-ran", result.stdout)

    def test_partial_skip_label(self) -> None:
        result = run_stub('SKIP=journal-live\nrun_steps')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("partial: --skip journal-live", result.stdout)

    def test_required_live_auto_runs_and_reason_in_summary(self) -> None:
        result = run_stub('JOURNAL_LIVE_AUTO=1\nrun_steps')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("live-ran", result.stdout)
        self.assertEqual(result.stdout.count("journal-live: required: stub journal change"), 2)

    def test_required_live_waits_for_the_deploy_while_auto_is_off(self) -> None:
        result = run_stub('JOURNAL_LIVE_AUTO=0\nrun_steps')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("live-ran", result.stdout)
        self.assertIn("<== journal-live: skipped — deferred until the first deploy", result.stdout)
        # Before the steps, on the step line, in the summary and in its skip list.
        self.assertEqual(result.stdout.count("(required: stub journal change)"), 4)

    def test_auto_is_off_until_the_first_deploy(self) -> None:
        lib = (ROOT / "scripts/ci/lib.sh").read_text()
        self.assertRegex(lib, r"(?m)^JOURNAL_LIVE_AUTO=0$")

    def test_deferred_live_and_full_override(self) -> None:
        body = "python3() { echo 'deferred: no journal paths changed since abc'; }\n"
        deferred = run_stub(body + 'run_steps')
        full = run_stub(body + 'FULL=1\nrun_steps')
        self.assertEqual((deferred.returncode, full.returncode), (0, 0))
        self.assertNotIn("live-ran", deferred.stdout)
        self.assertIn("live-ran", full.stdout)

    def test_invalid_mandatory_deferred_policy_exit_two(self) -> None:
        result = run_stub('DEFERRED_STEPS="journal-schema"\nparse_args')
        self.assertEqual(result.returncode, 2)
        self.assertIn("mandatory step journal-schema cannot be deferred", result.stderr)

    def test_required_live_cannot_skip(self) -> None:
        result = run_stub('JOURNAL_LIVE_AUTO=1\nstep_journal_live() { skip_because "missing Docker"; }\nrun_steps')
        self.assertEqual(result.returncode, 1)
        self.assertIn("journal-live: FAILED (exit 3", result.stdout)

    def test_docker_clock_in_step_is_checked_once(self) -> None:
        body = ('docker() { echo probe >> "$CI_WORK/probes"; command date +%s; }\n'
                'FULL=1\nrun_steps\ncat "$CI_WORK/probes"')
        result = run_stub(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("probe"), 1)
        self.assertIn("live-ran", result.stdout)

    def test_docker_clock_behind_stops_before_any_step(self) -> None:
        # A frozen host clock: the verdict cannot straddle a second boundary.
        body = 'date() { echo 1000; }\ndocker() { echo 400; }\nFULL=1\nrun_steps'
        result = run_stub(body)
        self.assertEqual(result.returncode, 2)
        self.assertIn("Docker VM clock is 600 s behind the host clock (limit 5 s)", result.stderr)
        self.assertIn("restart Docker Desktop", result.stderr)
        self.assertNotIn("==> postgres-schema", result.stdout)
        self.assertNotIn("live-ran", result.stdout)

    def test_docker_clock_verdict_bounds(self) -> None:
        cases = [("100 105 110", 0), ("100 95 110", 0), ("100 94 110", 1),
                 ("100 115 110", 0), ("100 116 110", 1), ("100 later 110", 1)]
        for args, expected in cases:
            result = run_stub(f"clock_skew_verdict {args}")
            self.assertEqual(result.returncode, expected, (args, result.stderr))
        ahead = run_stub("clock_skew_verdict 100 130 110")
        self.assertIn("20 s ahead of the host clock", ahead.stderr)

    def test_host_only_steps_never_probe_docker(self) -> None:
        body = ('docker() { echo probe >> "$CI_WORK/probes"; return 1; }\n'
                'STEPS=("ci-lib:stub" "fmt:stub")\nMANDATORY_STEPS=""\nDEFERRED_STEPS=""\n'
                'step_ci_lib() { :; }\nstep_fmt() { :; }\nrun_steps\ncat "$CI_WORK/probes" 2>/dev/null || true')
        result = run_stub(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("<== fmt: ok", result.stdout)
        self.assertNotIn("probe", result.stdout)

    def test_unreadable_docker_clock_fails(self) -> None:
        result = run_stub('docker() { return 1; }\nFULL=1\nrun_steps')
        self.assertEqual(result.returncode, 2)
        self.assertIn("cannot read the Docker VM clock", result.stderr)
        self.assertNotIn("==> postgres-schema", result.stdout)

    def test_classifier_error_exit_two(self) -> None:
        result = run_stub('python3() { return 2; }\nrun_steps')
        self.assertEqual(result.returncode, 2)
        self.assertNotIn("live-ran", result.stdout)


    def reclaim_stub(self, runner: str, extra: str = "") -> tuple[subprocess.CompletedProcess[str], str]:
        body = (runner + 'CI_TARGET="$CI_WORK/target"\n'
                'mkdir -p "$CI_TARGET/test-hooks" "$CI_TARGET/release" "$CI_TARGET/debug"\n'
                'CI_RECLAIM="release-features:test-hooks tzdata:release release-features:debug"\n'
                'STEPS=("release-features:stub" "fmt:stub")\nMANDATORY_STEPS=""\nDEFERRED_STEPS=""\n'
                'step_release_features() { :; }\nstep_fmt() { :; }\n' + extra +
                'run_steps\nls "$CI_TARGET" | paste -s -d " " -')
        result = run_stub(body)
        return result, result.stdout.strip().splitlines()[-1]

    def test_a_local_run_never_reclaims_build_directories(self) -> None:
        result, left = self.reclaim_stub("")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(left, "debug release test-hooks")
        self.assertNotIn("reclaimed", result.stdout)
        self.assertRegex(result.stdout, r"disk after release-features: [0-9.]+ GiB free of [0-9.]+ GiB\n")

    def test_a_ci_runner_reclaims_after_the_last_reader_and_never_debug(self) -> None:
        result, left = self.reclaim_stub("CI=true\nGITHUB_ACTIONS=true\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(left, "debug release", "tzdata, the last reader of release, did not run")
        self.assertIn("reclaimed target/test-hooks after release-features", result.stdout)
        self.assertIn("not reclaiming target/debug", result.stderr)
        self.assertLess(result.stdout.index("reclaimed target/test-hooks"),
                        result.stdout.index("disk after release-features"))

    def test_the_disk_report_never_fails_a_step(self) -> None:
        result, _ = self.reclaim_stub("CI=true\nGITHUB_ACTIONS=true\n", "df() { return 1; }\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("<== fmt: ok", result.stdout)
        self.assertIn("disk after fmt: unknown\n", result.stdout)

    def test_docker_totals_only_on_a_runner_and_after_a_docker_step(self) -> None:
        body = ('docker() { echo "docker $*" >> "$CI_WORK/calls"; if [[ "$1" == system ]]; then echo "Images 1.5GB"; '
                'else command date +%s; fi; }\nSTEPS=("fmt:stub" "postgres-schema:stub")\n'
                'MANDATORY_STEPS="postgres-schema"\nDEFERRED_STEPS=""\n'
                'step_fmt() { :; }\n')
        local = run_stub(body + 'run_steps\ncat "$CI_WORK/calls"')
        self.assertEqual(local.returncode, 0, local.stderr)
        self.assertNotIn("docker system", local.stdout)
        self.assertNotIn("prune", local.stdout)
        runner = run_stub('CI=true\nGITHUB_ACTIONS=true\n' + body + 'run_steps\ncat "$CI_WORK/calls"')
        self.assertEqual(runner.returncode, 0, runner.stderr)
        self.assertRegex(runner.stdout, r"disk after fmt: [0-9.]+ GiB free of [0-9.]+ GiB\n")
        self.assertIn("disk after postgres-schema: ", runner.stdout)
        self.assertIn("; docker: Images 1.5GB", runner.stdout)
        calls = runner.stdout[runner.stdout.index("==== summary"):]
        self.assertIn("docker image prune --force", calls)
        self.assertIn("docker volume prune --force", calls)
        self.assertNotIn("volume rm", calls)

if __name__ == "__main__":
    unittest.main()
