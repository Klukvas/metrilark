"""Invoke real step functions with offline process/service boundary stubs."""
from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


class IngestStepsTests(unittest.TestCase):
    def invoke(self, step: str, *, linux: bool, ci: bool) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as directory:
            venv = Path(directory) / 'schemathesis'
            (venv / 'bin').mkdir(parents=True)
            (venv / '.version').write_text('test-version\n')
            python = venv / 'bin/python'
            python.write_text('#!/bin/bash\nprintf "ST %s\\n" "$*"\n')
            python.chmod(0o700)
            # Steps call the built CLI by path; never the developer's real binary.
            cli = Path(directory) / 'target/debug/metrilark'
            cli.parent.mkdir(parents=True)
            cli.write_text('#!/bin/bash\nprintf "METRILARK %s\\n" "$*"\n')
            cli.chmod(0o700)
            script = '''set -Eeuo pipefail
source "$1/scripts/ci/steps.sh"
CI_WORK="$2"
SCHEMATHESIS_VERSION=test-version
CI="$4"
ROOT="$2"
load_ci_env() { echo env; }
has_public_routes() { return 0; }
ensure_venv() { echo venv; }
ensure_services() { echo services; }
skip_because() { echo WHOLE-SKIP; exit 3; }
python3() { echo "PYTHON $*"; }
py() { echo "PY skip=${METRILARK_CI_SKIP_INGEST:-0} $*"; }
cargo() { echo "CARGO $*"; }
step="$5"
# Functions have their own positional arguments; retain the host predicate.
host_kind="$3"
is_linux() { [[ "$host_kind" = linux ]]; }
"step_$step"
'''
            return subprocess.run(['bash', '-c', script, 'bash', str(ROOT), directory,
                                   'linux' if linux else 'darwin', 'true' if ci else '', step],
                                  text=True, capture_output=True, check=False)

    def test_unsafe_linux_retains_database_canary_and_auth_without_whole_step_skip(self) -> None:
        for step in ('privacy_canary', 'response_schemas', 'schemathesis'):
            with self.subTest(step=step):
                result = self.invoke(step, linux=True, ci=False)
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                self.assertNotIn('WHOLE-SKIP', result.stdout)
                self.assertNotIn('--test edge', result.stdout)
                self.assertIn('ingest behind Caddy: skipped', result.stdout)
                self.assertIn('METRILARK migrate-clickhouse', result.stdout)
                if step == 'privacy_canary':
                    self.assertIn('privacy_canary.py --skip-ingest', result.stdout)
                else:
                    self.assertIn('skip=1 scripts/ci/auth_ci.py --mode', result.stdout)

    def test_safe_hosts_and_ci_keep_real_ingest_coverage(self) -> None:
        for linux, ci in ((False, False), (True, True)):
            for step in ('privacy_canary', 'response_schemas', 'schemathesis'):
                with self.subTest(step=step, linux=linux, ci=ci):
                    result = self.invoke(step, linux=linux, ci=ci)
                    self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                    self.assertIn('--test edge --no-run', result.stdout)
                    self.assertNotIn('--skip-ingest', result.stdout)
                    self.assertNotIn('skip=1', result.stdout)
                    self.assertIn('METRILARK migrate-clickhouse', result.stdout)

    def test_every_auth_ci_step_prepares_live_report_clickhouse_first(self) -> None:
        # auth_ci.py runs the fail-closed reports::http_tests in every mode.
        for step, mode in (('get_safety', 'get-safety'), ('response_schemas', 'response-schemas'),
                           ('schemathesis', 'schemathesis')):
            with self.subTest(step=step):
                result = self.invoke(step, linux=False, ci=False)
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                lines = result.stdout.splitlines()
                migrate = lines.index('METRILARK migrate-clickhouse')
                auth = next(i for i, line in enumerate(lines)
                            if f'scripts/ci/auth_ci.py --mode {mode}' in line)
                self.assertLess(lines.index('services'), migrate)
                self.assertLess(lines.index('env'), migrate)
                self.assertLess(migrate, auth)


if __name__ == '__main__':
    unittest.main()
