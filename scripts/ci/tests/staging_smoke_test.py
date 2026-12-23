"""Offline tests of staging-smoke (4-14 S1, S4): the B2-5 search, the CI step and
staging-up.sh's refusals. No Docker, no stand."""
from __future__ import annotations

import os
import runpy
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SMOKE = runpy.run_path(str(ROOT / "scripts/ci/staging_smoke.py"))
ADMIN = "a" * 64


class ProcessSearchTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="staging-smoke-test-")
        self.addCleanup(holder.cleanup)
        self.secrets = Path(holder.name)
        self.admin_path = self.secrets / "clickhouse-admin"
        self.admin_path.write_text(ADMIN)
        self.worker = self.secrets / "clickhouse-worker"
        self.worker.write_text("b" * 64)

    def problems(self, listing: str, role: str = "WORKER") -> list[str]:
        return SMOKE["process_problems"](role, listing, ADMIN, self.admin_path)

    def test_clean_environment_passes(self) -> None:
        listing = f"/bin/worker METRILARK__ENV=test METRILARK__CLICKHOUSE__PASSWORD_FILE={self.worker} HOME=/h"
        self.assertEqual(self.problems(listing), [])

    def test_admin_value_anywhere_fails_without_printing_it(self) -> None:
        for listing in (f"/bin/worker METRILARK__ENV=test METRILARK__CLICKHOUSE__PASSWORD={ADMIN}",
                        f"/bin/worker METRILARK__ENV=test OTHER={ADMIN}"):
            with self.subTest(listing=listing[:40]):
                problems = self.problems(listing)
                self.assertTrue(any("admin password is in the process" in problem for problem in problems))
                self.assertFalse(any(ADMIN in problem for problem in problems))

    def test_inline_secrets_fail_even_with_other_values(self) -> None:
        for key in ("METRILARK__CONTROL_DB__PASSWORD", "METRILARK__AUTH__MASTER__VALUE"):
            with self.subTest(key=key):
                self.assertTrue(any("inline secret" in problem for problem in
                                    self.problems(f"/bin/api METRILARK__ENV=test {key}=c0ffee")))

    def test_file_pointing_at_or_copying_the_admin_secret_fails(self) -> None:
        copy = self.secrets / "copy"
        copy.write_text(ADMIN)
        linked = self.secrets / "linked"
        linked.symlink_to(self.admin_path)
        for path, reason in ((self.admin_path, "names the ClickHouse admin secret"),
                             (linked, "names the ClickHouse admin secret"),
                             (copy, "file holding the ClickHouse admin password")):
            with self.subTest(path=path.name):
                listing = f"/bin/worker METRILARK__ENV=test METRILARK__CLICKHOUSE__PASSWORD_FILE={path}"
                self.assertTrue(any(reason in problem for problem in self.problems(listing)))

    def test_missing_file_and_invisible_environment_fail(self) -> None:
        missing = f"/bin/worker METRILARK__ENV=test METRILARK__AUTH__PEPPER__FILE={self.secrets / 'gone'}"
        self.assertTrue(any("not readable" in problem for problem in self.problems(missing)))
        self.assertTrue(any("vacuous" in problem for problem in self.problems("/bin/worker")))
        self.assertTrue(any("vacuous" in problem for problem in self.problems("node server.js", "WEB")))
        self.assertEqual(self.problems("node server.js NODE_ENV=production", "WEB"), [])
        # Only Next's own renamed title is accepted without a visible environment,
        # and only for WEB.
        self.assertEqual(self.problems("next-server (v16.4.5)\n", "WEB"), [])
        self.assertTrue(any("vacuous" in p for p in self.problems("next-server (v16.4.5)", "WORKER")))
        self.assertTrue(any("vacuous" in p for p in self.problems("next-server (v16.4.5) evil", "WEB")))


class StandArtifactTests(unittest.TestCase):
    """4-14 S4: staging-local, build markers, the fake's settings, the forward_only WARN."""

    def test_stand_environment_passes_and_fake_settings_stay_with_the_fake(self) -> None:
        clean = {role: f"/bin/x METRILARK__ENV=staging-local METRILARK__LOG__FORMAT=json"
                 for role in SMOKE["SERVICE_ROLES"]}
        clean["FAKE_PROVIDER"] = ("/bin/fake-provider METRILARK__FAKE_PROVIDER__LISTEN=127.0.0.1:1 "
                                  "METRILARK__FAKE_PROVIDER__WEBHOOK_URL=http://127.0.0.1:2/x "
                                  "METRILARK__BILLING__FAKE__SIGNING_KEY__FILE=/s/k")
        clean["WEB"] = "next-server (v15.0.0)"
        self.assertEqual(SMOKE["environment_problems"](clean), [])
        for change, expected in (
            ({"WORKER": "/bin/worker METRILARK__ENV=test"}, "WORKER: METRILARK__ENV is test"),
            ({"SALT_ROTATOR": "/bin/salt-rotator HOME=/h"}, "SALT_ROTATOR: METRILARK__ENV is unset"),
            ({"API": "/bin/api METRILARK__ENV=staging-local METRILARK__FAKE_PROVIDER__LISTEN=127.0.0.1:1"},
             "API: the fake-provider's settings"),
            ({"FAKE_PROVIDER": clean["FAKE_PROVIDER"] + " METRILARK__ENV=staging-local"},
             "FAKE_PROVIDER: settings of other processes: METRILARK__ENV"),
            ({"FAKE_PROVIDER": "fake-provider"}, "FAKE_PROVIDER: no METRILARK__ setting visible"),
        ):
            with self.subTest(expected=expected):
                problems = SMOKE["environment_problems"]({**clean, **change})
                self.assertTrue(any(problem.startswith(expected) for problem in problems), problems)
        without_fake = {role: line for role, line in clean.items() if role != "FAKE_PROVIDER"}
        self.assertIn("FAKE_PROVIDER: no fake-provider process on the stand",
                      SMOKE["environment_problems"](without_fake))

    def test_build_markers_need_fake_providers_everywhere_and_test_hooks_nowhere(self) -> None:
        fake = '{"level":"WARN","build":"MLK_FAKE_PROVIDERS_BUILD","message":"fake payment providers"}'
        logs = {role: fake for role in SMOKE["SERVICE_ROLES"]}
        logs["FAKE_PROVIDER"] = '{"message":"listening","listener":"fake-provider"}'
        self.assertEqual(SMOKE["build_marker_problems"](logs), [])
        missing = SMOKE["build_marker_problems"]({**logs, "INGEST": '{"message":"configuration loaded"}'})
        self.assertTrue(any(problem.startswith("INGEST: no `fake-providers`") for problem in missing), missing)
        empty = SMOKE["build_marker_problems"]({**logs, "WORKER": ""})
        self.assertTrue(any("empty log" in problem for problem in empty), empty)
        hooks = SMOKE["build_marker_problems"]({**logs, "FAKE_PROVIDER": "MLK_TEST_HOOKS_BUILD"})
        self.assertTrue(any("`test-hooks` build marker" in problem for problem in hooks), hooks)

    def test_the_forward_only_warning_must_be_logged_at_warn(self) -> None:
        check = SMOKE["forward_only_warning_problems"]
        warn = '{"level":"WARN","code":"journal_maint_forward_only_temporary","message":"m"}'
        nested = '{"level":"WARN","fields":{"code":"journal_maint_forward_only_temporary"}}'
        self.assertEqual(check(f"noise\n{warn}\n"), [])
        self.assertEqual(check(nested), [])
        for log in ("", '{"level":"INFO","code":"journal_maint_forward_only_temporary"}',
                    '{"level":"WARN","code":"other"}', "journal_maint_forward_only_temporary"):
            with self.subTest(log=log):
                self.assertEqual(len(check(log)), 1)

class JournalTests(unittest.TestCase):
    """4-14 S6: one synchronous standby, the guards by journal mode, one ingest 202."""

    def test_exactly_one_streaming_synchronous_standby_passes(self) -> None:
        problems = SMOKE["replication_problems"]
        self.assertEqual(problems("journal_standby|streaming|sync\n"), [])
        for rows in ("", "journal_standby|streaming|async\n", "journal_standby|catchup|sync\n",
                     "journal_standby|streaming|sync\nother|streaming|potential\n", "other|streaming|sync\n"):
            with self.subTest(rows=rows):
                self.assertEqual(len(problems(rows)), 1)

    def test_full_journal_needs_both_guards_healthy_and_light_has_none(self) -> None:
        problems = SMOKE["guard_problems"]
        healthy = {"journal-guard": "healthy", "journal-guard-standby": "healthy"}
        self.assertEqual(problems("full", healthy), [])
        self.assertEqual(problems("full", {**healthy, "journal-guard-standby": "starting"}),
                         ["journal-guard-standby: starting, expected healthy"])
        self.assertEqual(problems("full", {"journal-guard": "healthy"}),
                         ["journal-guard-standby: no container, expected healthy"])
        self.assertEqual(problems("light", {}), [])
        self.assertEqual(len(problems("light", healthy)), 1)

    def test_ingest_must_accept_the_one_event_with_202(self) -> None:
        problems = SMOKE["ingest_problems"]
        accepted = b'{"results":[{"index":0,"event_id":"e1","status":"accepted"}]}'
        self.assertEqual(problems(202, accepted, "e1"), [])
        self.assertEqual(problems(400, b'{"code":"hostname_not_allowed"}', "e1"),
                         ["ingest answered 400 to one event, expected 202"])
        for body in (b"not json", b"[]", b'{"results":[]}', accepted.replace(b"accepted", b"duplicate"),
                     accepted.replace(b"e1", b"e2")):
            with self.subTest(body=body):
                self.assertEqual(len(problems(202, body, "e1")), 1)


class LedgerLogTests(unittest.TestCase):
    def test_failed_ledger_cycles_and_an_empty_log_fail(self) -> None:
        problems = SMOKE["ledger_problems"]
        healthy = '{"level":"INFO","fields":{"code":"worker_started"}}\n'
        failed = '{"level":"WARN","fields":{"code":"ledger_cycle_failed"}}\n'
        self.assertEqual(problems(healthy), [])
        self.assertTrue(any("2 ledger_cycle_failed" in p for p in problems(healthy + failed * 2)))
        self.assertTrue(any("vacuous" in p for p in problems("  \n")))


class SmtpAuthTests(unittest.TestCase):
    """D-3: the demo owner's letters came over an authenticated SMTP session."""
    LOGIN = "c" * 32

    def letter(self, to: str, username: str | None) -> dict[str, object]:
        message: dict[str, object] = {"ID": to, "To": [{"Name": "", "Address": to}]}
        if username is not None:
            message["Username"] = username
        return message

    def test_authenticated_letters_pass_and_others_are_ignored(self) -> None:
        found = [self.letter("Owner@Demo.test", self.LOGIN), self.letter("other@demo.test", None)]
        self.assertEqual(SMOKE["smtp_auth_problems"](found, "owner@demo.test", self.LOGIN), [])

    def test_missing_or_foreign_login_and_no_letter_fail_without_the_login(self) -> None:
        problems = SMOKE["smtp_auth_problems"]
        for username in (None, "", "someone-else"):
            found = problems([self.letter("owner@demo.test", username)], "owner@demo.test", self.LOGIN)
            self.assertTrue(any("without the stand's SMTP login" in p for p in found), username)
            self.assertFalse(any(self.LOGIN in p for p in found))
        self.assertTrue(any("vacuous" in p for p in problems([self.letter("x@demo.test", self.LOGIN)],
                                                             "owner@demo.test", self.LOGIN)))


class ContainerSearchTests(unittest.TestCase):
    def test_positive_control_and_leaks(self) -> None:
        good = [("clickhouse", f'{{"Env":["CLICKHOUSE_PASSWORD={ADMIN}"]}}'), ("caddy", '{"Env":[]}')]
        self.assertEqual(SMOKE["container_problems"](good, ADMIN), [])
        broken_control = [("clickhouse", '{"Env":[]}'), ("caddy", "{}")]
        self.assertTrue(any("search is broken" in p for p in SMOKE["container_problems"](broken_control, ADMIN)))
        leak = [*good, ("garage", f'{{"Env":["X={ADMIN}"]}}')]
        self.assertTrue(any(p.startswith("garage:") for p in SMOKE["container_problems"](leak, ADMIN)))
        self.assertTrue(any("no clickhouse" in p for p in SMOKE["container_problems"]([("caddy", "{}")], ADMIN)))


def bash(script: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False,
                          env={**os.environ, **(env or {})}, timeout=60)


class StepTests(unittest.TestCase):
    def test_staging_smoke_is_last_and_deferred(self) -> None:
        result = bash(f"cd {shlex.quote(str(ROOT))} && bash scripts/ci.sh --list")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip().splitlines()[-1].split()[0], "staging-smoke")
        lib = (ROOT / "scripts/ci/lib.sh").read_text()
        deferred = next(line for line in lib.splitlines() if line.startswith("DEFERRED_STEPS="))
        self.assertIn("staging-smoke", deferred)

    def test_linux_skip_is_explicit_without_tool_calls(self) -> None:
        result = bash(f"""
source {shlex.quote(str(ROOT / 'scripts/ci/steps.sh'))}
is_linux() {{ return 0; }}
skip_because() {{ echo "$1"; return 3; }}
docker() {{ echo unexpected-docker; return 99; }}
release_ci_services() {{ echo unexpected-release; }}
step_staging_smoke
""")
        self.assertEqual(result.returncode, 3)
        self.assertIn("5-04", result.stdout)
        self.assertNotIn("unexpected-", result.stdout)

    def run_step(self, smoke_status: int) -> tuple[int, list[str]]:
        with tempfile.TemporaryDirectory(prefix="staging-step-") as holder:
            fake = Path(holder)
            calls = fake / "calls"
            # `up` leaves the stack.env the step exports for phase 2.
            stand = ('echo "stand $*" >> "$CALLS"\n'
                     'if [[ "$1" == up ]]; then mkdir -p "$5/live"; echo METRILARK_LIVE_STACK=x > "$5/live/stack.env"; fi')
            for relative, body in (("scripts/dev/staging-up.sh", stand),
                                   ("scripts/ci/staging_smoke.py", f'import os\nopen(os.environ["CALLS"], "a").write("smoke\\n")\nraise SystemExit({smoke_status})'),
                                   ("scripts/ci/stand_restart.py", 'import os\nopen(os.environ["CALLS"], "a").write("restart\\n")')):
                path = fake / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(("#!/bin/bash\n" if relative.endswith(".sh") else "") + body + "\n")
                path.chmod(0o755)
            (fake / "work").mkdir()
            (fake / "frontend").mkdir()
            result = bash(f"""
source {shlex.quote(str(ROOT / 'scripts/ci/steps.sh'))}
ROOT={shlex.quote(str(fake))}; CI_WORK={shlex.quote(str(fake / 'work'))}; cd "$ROOT"
is_linux() {{ return 1; }}
docker() {{ return 0; }}
release_ci_services() {{ echo release >> "$CALLS"; }}
require_live_playwright() {{ return 0; }}
stand_sops_roundtrip() {{ echo sops >> "$CALLS"; }}
pnpm() {{ echo "e2e $* ${{METRILARK_LIVE_STACK:-unexported}}" >> "$CALLS"; }}
step_staging_smoke
""", {"CALLS": str(calls)})
            # The state directory is the step's own mktemp; keep the rest of each call.
            lines = [" ".join(word for word in line.split() if not word.startswith(str(fake)) and word != "--state-dir")
                     for line in calls.read_text().splitlines()]
            return result.returncode, lines

    def test_step_releases_ci_services_then_always_removes_the_stand(self) -> None:
        # Phase 2 runs the Playwright spec with the stand's stack.env exported;
        # phase 3 (S7) stops and starts the stand. The dev-compose journal
        # with guards (S6) and two ingest replicas (S7).
        phase2 = "e2e e2e:live staging-smoke.live.spec.ts --max-failures=0 x"
        up = "stand up --journal full --ingest-replicas 2"
        # The sops round trip (S5) runs first, before the CI services stop.
        self.assertEqual(self.run_step(0), (0, ["sops", "release", up, "smoke", phase2, "restart", "stand down"]))
        status, calls = self.run_step(1)
        self.assertNotEqual(status, 0)
        # A failed smoke skips phases 2 and 3, still removes the stand and keeps its logs.
        self.assertEqual(calls, ["sops", "release", up, "smoke", "stand down --keep-logs"])


class StagingUpRefusalTests(unittest.TestCase):
    def refuse(self, *args: str) -> str:
        with tempfile.TemporaryDirectory(prefix="staging-up-test-") as holder:
            state = Path(holder) / "state"
            result = subprocess.run([str(ROOT / "scripts/dev/staging-up.sh"), *args, "--state-dir", str(state)],
                                    capture_output=True, text=True, check=False, timeout=60,
                                    env={**os.environ, "METRILARK_STAND_LOCK": str(Path(holder) / "lock")})
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(state.exists(), "a refused up must create nothing")
            self.assertFalse((Path(holder) / "lock").exists())
            return result.stderr

    def test_secrets_init_needs_a_public_age_recipient_and_writes_nothing_without_one(self) -> None:
        # S5 replaced the `--secrets sops` stub; its file and key are stand_secrets_sops_test's.
        before = [(path, path.read_bytes()) for path in (ROOT / ".sops.yaml", ROOT / "deploy/secrets/staging-local.enc.env")]
        self.assertIn("age recipient", self.refuse("secrets-init"))
        self.assertIn("age1", self.refuse("secrets-init", "AGE-SECRET-KEY-1QQQ"))
        self.assertEqual(before, [(path, path.read_bytes()) for path, _ in before])

    def test_unknown_values_are_refused(self) -> None:
        # Both journal modes exist since S6; any other is refused before anything is made.
        self.assertIn("light or full", self.refuse("up", "--journal", "heavy"))
        self.assertIn("generated or sops", self.refuse("up", "--secrets", "plain"))
        self.assertIn("unknown", self.refuse("up", "--fast"))

    def test_down_of_a_foreign_directory_touches_nothing(self) -> None:
        with tempfile.TemporaryDirectory(prefix="staging-up-test-") as holder:
            (Path(holder) / "keep").write_text("x")
            result = subprocess.run([str(ROOT / "scripts/dev/staging-up.sh"), "down", "--state-dir", holder],
                                    capture_output=True, text=True, check=False, timeout=60,
                                    env={**os.environ, "METRILARK_STAND_LOCK": str(Path(holder) / "lock")})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("no stand", result.stdout)
            self.assertTrue((Path(holder) / "keep").exists())


if __name__ == "__main__":
    unittest.main()
