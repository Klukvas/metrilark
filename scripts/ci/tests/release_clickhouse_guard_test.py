"""The ClickHouse image guard of scripts/release.sh (4-11): refuse a changed image, allow an equal one and a
first install, refuse an unreadable one. The shell function runs for real with its `on`, `value` and `die`
stubbed; no ssh, Docker or network."""
from __future__ import annotations

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RELEASE = (ROOT / "scripts/release.sh").read_text()
GUARD = ROOT / "scripts/release_clickhouse_guard.py"
RUNBOOK = "docs/operations/runbooks/clickhouse-lts.md"
WANTED = "clickhouse/clickhouse-server:26.8@sha256:" + "a" * 64
OTHER = "clickhouse/clickhouse-server:27.3@sha256:" + "b" * 64


def function_text(name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", RELEASE, re.M | re.S)
    assert match, name
    return match.group(0)


PS = "docker ps -a --filter 'name=^metrilark-clickhouse-1$' --format '{{.Names}}'"
INSPECT = "docker inspect --format '{{.Config.Image}} {{.Image}}' metrilark-clickhouse-1"
IMAGE_ID = f"docker image inspect --format '{{{{.Id}}}}' {WANTED}"
ID_A, ID_B = "sha256:" + "1" * 64, "sha256:" + "2" * 64


def run_guard(ps: str | None, inspect: str | None = None, image_id: str | None = None,
              wanted: str = WANTED) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """Each argument is what the exact remote command prints; None means it fails. An unexpected command fails (9)."""
    answers = [(PS, ps), (INSPECT, inspect), (IMAGE_ID, image_id)]
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "commands"
        env = {"PATH": os.environ["PATH"], "LOG": str(log)}
        branches = []
        for number, (command, answer) in enumerate(answers):
            env[f"COMMAND_{number}"] = command
            env[f"ANSWER_{number}"] = answer if answer is not None else ""
            env[f"FAILS_{number}"] = "1" if answer is None else "0"
            branches.append(f'  if [[ "$2" == "$COMMAND_{number}" ]]; then '
                            f'[[ "$FAILS_{number}" == 1 ]] && return 1; printf "%s\\n" "$ANSWER_{number}"; return 0; fi')
        script = f"""set -Eeuo pipefail
ROOT="{ROOT}"
PROJECT=metrilark
die() {{ echo "release.sh: $*" >&2; exit 1; }}
value() {{ echo "{wanted}"; }}
on() {{
  printf '%s\\n' "$2" >>"$LOG"
{chr(10).join(branches)}
  return 9
}}
{function_text("clickhouse_image_guard")}
clickhouse_image_guard
echo allowed
"""
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=60, env=env)
        return result, (log.read_text().splitlines() if log.exists() else [])


class GuardTests(unittest.TestCase):
    def test_an_equal_string_is_allowed_without_comparing_ids(self) -> None:
        result, commands = run_guard("metrilark-clickhouse-1", f"{WANTED} {ID_A}", ID_B)
        self.assertEqual((result.returncode, result.stdout), (0, "allowed\n"))

    def test_the_remote_commands_are_exactly_these(self) -> None:
        _, commands = run_guard("metrilark-clickhouse-1", f"{WANTED} {ID_A}", ID_A)
        self.assertEqual(commands, [PS, INSPECT, IMAGE_ID])

    def test_a_first_install_asks_only_for_the_container(self) -> None:
        result, commands = run_guard("", None, None)
        self.assertEqual((result.returncode, result.stdout, commands), (0, "allowed\n", [PS]))

    def test_a_changed_image_is_refused_naming_the_runbook_and_both_references(self) -> None:
        result, _ = run_guard("metrilark-clickhouse-1", f"{OTHER} {ID_A}", ID_B)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        for text in (RUNBOOK, WANTED, OTHER, "only supported path"):
            self.assertIn(text, result.stderr)

    def test_another_spelling_of_the_same_image_is_allowed_by_its_id(self) -> None:
        result, _ = run_guard("metrilark-clickhouse-1", f"clickhouse/clickhouse-server:26.8 {ID_A}", ID_A)
        self.assertEqual((result.returncode, result.stdout), (0, "allowed\n"))

    def test_a_different_id_under_a_different_spelling_is_refused(self) -> None:
        result, _ = run_guard("metrilark-clickhouse-1", f"clickhouse/clickhouse-server:26.8 {ID_A}", ID_B)
        self.assertEqual(result.returncode, 1)

    def test_a_release_image_absent_from_main_is_refused(self) -> None:
        result, _ = run_guard("metrilark-clickhouse-1", f"{OTHER} {ID_A}", None)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot be inspected", result.stderr)

    def test_an_unreadable_running_image_is_refused(self) -> None:
        result, _ = run_guard("metrilark-clickhouse-1", None, ID_A)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot be read", result.stderr)

    def test_an_empty_inspect_answer_is_refused(self) -> None:
        self.assertEqual(run_guard("metrilark-clickhouse-1", "", ID_A)[0].returncode, 1)

    def test_a_failed_container_query_is_refused_not_taken_for_a_first_install(self) -> None:
        result, _ = run_guard(None)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot ask main", result.stderr)


class WiringTests(unittest.TestCase):
    def test_preflight_runs_the_guard_after_the_ssh_checks(self) -> None:
        preflight = function_text("preflight")
        self.assertLess(preflight.index("does not answer over SSH"), preflight.index("clickhouse_image_guard"))

    def test_the_guard_script_is_the_one_the_function_calls(self) -> None:
        self.assertIn("scripts/release_clickhouse_guard.py", function_text("clickhouse_image_guard"))
        self.assertTrue(GUARD.is_file())

    def test_the_rollback_plan_has_no_guard_and_no_data_step(self) -> None:
        plan = function_text("rollback_plan")
        self.assertNotIn("data", plan.replace("preflight", ""))

    def test_the_dry_run_names_the_runbook_in_its_preflight_line(self) -> None:
        self.assertIn(RUNBOOK, function_text("release_plan"))


if __name__ == "__main__":
    unittest.main()
