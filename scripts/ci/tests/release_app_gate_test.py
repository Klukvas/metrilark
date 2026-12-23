"""The api and web steps of scripts/release.sh and their gates (5).

Neither service has a healthcheck, so `compose up --wait` returns once the process started. After api the
step waits for /readyz 200 on main's WireGuard address and the ops port; after web it waits for a page
answer under 500 from inside the web container. Each wait has a bounded number of tries; a failure dies with
what was probed and the last answer, and the steps after it do not run. The shell functions run for real with
`on`, `value`, `compose_on` and `sleep` stubbed; no ssh, Docker or network. The stub `on` is capped: a deadline
that stopped working kills the run after CAP commands instead of hanging."""
from __future__ import annotations

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RELEASE = (ROOT / "scripts/release.sh").read_text()
MAIN_ADDRESS = "192.0.2.1"
CAP = 300
FUNCTIONS = ("api", "web", "api_gate", "web_gate", "poll_until", "restart")
CONSTANTS = ("PROJECT", "API_OPS_PORT", "WEB_PORT", "WEB_PROBE_PATH", "API_READY_TRIES", "API_READY_INTERVAL_S",
             "WEB_READY_TRIES", "WEB_READY_INTERVAL_S")
API_PROBE = ("main curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' --max-time 5 "
             f"http://{MAIN_ADDRESS}:9101/readyz")
WEB_PROBE_PREFIX = "main docker exec metrilark-web-1 node -e "
UP_API = "compose main up --detach --no-deps --wait api"
UP_WEB = "compose main up --detach --no-deps --wait web"


def function_text(name: str) -> str:
    match = (re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", RELEASE, re.M | re.S)
             or re.search(rf"^{name}\(\) \{{ [^\n]* \}}\n", RELEASE, re.M))
    assert match, name
    return match.group(0)


def constant(name: str) -> str:
    match = re.search(rf"^{name}=.*$", RELEASE, re.M)
    assert match, name
    return match.group(0)


def run(plan: str, api: list[str] | None = None, web: list[str] | None = None,
        constants: dict[str, str] | None = None) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """api / web: what the probe answers in turn (`fail`: the probe fails with 000; `sshfail`: ssh fails with
    no output; past the end: `sshfail`). constants: overrides, to break a deadline on purpose."""
    overrides = constants or {}
    declared = "\n".join(f"{name}={overrides[name]}" if name in overrides else constant(name) for name in CONSTANTS)
    script = f"""set -Eeuo pipefail
{declared}
API_ANSWERS="{" ".join(api or [])}"
WEB_ANSWERS="{" ".join(web or [])}"
die() {{ echo "release.sh: $*" >&2; exit 1; }}
note() {{ echo "release.sh: $*" >&2; }}
sleep() {{ printf '%s\\n' "sleep $1" >>"$LOG"; }}
value() {{
  case "$1" in
    nodes.main.wireguard_address) echo {MAIN_ADDRESS} ;;
    *) return 1 ;;
  esac
}}
compose_on() {{ printf '%s\\n' "compose $*" >>"$LOG"; }}
answer() {{
  local name="$1_ANSWERS" n
  local list=(${{!name}})
  n=$(cat "$LOG.$1" 2>/dev/null || echo 0)
  echo $((n + 1)) >"$LOG.$1"
  [[ $n -lt ${{#list[@]}} ]] || return 255
  case "${{list[$n]}}" in
    sshfail) return 255 ;;
    fail) printf 000; return 7 ;;
    *) printf %s "${{list[$n]}}" ;;
  esac
}}
on() {{
  printf '%s\\n' "$1 $2" >>"$LOG"
  if [[ $(wc -l <"$LOG") -gt {CAP} ]]; then echo "probe cap exceeded: the deadline did not stop the loop" >&2; kill -KILL 0; fi
  case "$2" in
    curl*) answer API ;;
    "docker exec metrilark-web-1 node -e "*) answer WEB ;;
    *) return 9 ;;
  esac
}}
{chr(10).join(function_text(name) for name in FUNCTIONS)}
{plan}
echo done
"""
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "commands"
        env = {"PATH": os.environ["PATH"], "LOG": str(log)}
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30, env=env,
                                start_new_session=True)
        return result, (log.read_text().splitlines() if log.exists() else [])


def probes(commands: list[str]) -> list[str]:
    return [command for command in commands if command.startswith(("main curl", "main docker exec"))]


def sleeps(commands: list[str]) -> int:
    return commands.count("sleep 2")


class ApiGateTests(unittest.TestCase):
    def test_ready_at_once_restarts_api_then_asks_readyz_once(self) -> None:
        result, commands = run("api", api=["200"])
        self.assertEqual((result.returncode, result.stdout), (0, "done\n"), result.stderr)
        self.assertEqual(commands, [UP_API, API_PROBE])
        self.assertIn("main: api is ready", result.stderr)

    def test_ready_after_some_probes_waits_for_it(self) -> None:
        result, commands = run("api", api=["503", "fail", "sshfail", "200"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, [UP_API, API_PROBE, "sleep 2", API_PROBE, "sleep 2", API_PROBE, "sleep 2",
                                    API_PROBE])

    def test_never_ready_dies_with_the_probe_and_last_answer_and_the_release_stops(self) -> None:
        result, commands = run("api; echo later-step", api=["503"] * 60)
        self.assertEqual((result.returncode, result.stdout), (1, ""), "no later step runs")
        for part in (f"main: api did not become ready: /readyz at http://{MAIN_ADDRESS}:9101 answered '503' after 45 "
                     "tries", "The steps after api did not run and nothing was rolled back",
                     "docker logs metrilark-api-1"):
            self.assertIn(part, result.stderr)
        self.assertEqual(len(probes(commands)), 45, "the deadline is 45 tries")
        self.assertEqual(sleeps(commands), 44, "no sleep after the last try")

    def test_a_probe_that_fails_over_ssh_is_not_ready(self) -> None:
        result, commands = run("api", api=["sshfail"] * 60)
        self.assertEqual(result.returncode, 1)
        self.assertIn("answered 'none' after 45 tries", result.stderr)
        self.assertEqual(len(probes(commands)), 45)

    def test_a_200_with_a_failing_ssh_does_not_count(self) -> None:
        result, _ = run("api", api=["fail"] * 60)
        self.assertEqual(result.returncode, 1)
        self.assertIn("answered '000' after 45 tries", result.stderr)

    def test_anything_but_200_is_not_ready(self) -> None:
        result, commands = run("api", api=["204", "301", "200"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(probes(commands)), 3)


class WebGateTests(unittest.TestCase):
    def test_answering_at_once_restarts_web_then_asks_the_page_once(self) -> None:
        result, commands = run("web", web=["200"])
        self.assertEqual((result.returncode, result.stdout), (0, "done\n"), result.stderr)
        self.assertEqual(commands[0], UP_WEB)
        self.assertEqual(len(commands), 2)
        self.assertTrue(commands[1].startswith(WEB_PROBE_PREFIX), commands[1])
        for part in ("http://127.0.0.1:3000/login", "redirect:", "AbortSignal.timeout"):
            self.assertIn(part, commands[1].replace("\\", ""))
        self.assertIn("main: web answers (200)", result.stderr)

    def test_answers_under_500_count_and_5xx_do_not(self) -> None:
        result, commands = run("web", web=["502", "503", "500", "fail", "sshfail", "307"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(probes(commands)), 6)
        self.assertEqual(sleeps(commands), 5)

    def test_never_answering_dies_with_the_probe_and_last_answer_and_the_release_stops(self) -> None:
        result, commands = run("web; echo later-step", web=["502"] * 60)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        for part in ("main: web did not answer: GET http://127.0.0.1:3000/login inside metrilark-web-1 gave '502' "
                     "after 30 tries", "a 5xx does not count", "The steps after web did not run",
                     "docker logs metrilark-web-1"):
            self.assertIn(part, result.stderr)
        self.assertEqual(len(probes(commands)), 30, "the deadline is 30 tries")
        self.assertEqual(sleeps(commands), 29)

    def test_a_probe_that_fails_over_ssh_is_no_answer(self) -> None:
        result, commands = run("web", web=["sshfail"] * 60)
        self.assertEqual(result.returncode, 1)
        self.assertIn("gave 'none' after 30 tries", result.stderr)
        self.assertEqual(len(probes(commands)), 30)


class DeadlineCapTests(unittest.TestCase):
    def test_a_broken_deadline_fails_the_run_quickly_instead_of_hanging(self) -> None:
        for plan, key in (("api", "API_READY_TRIES"), ("web", "WEB_READY_TRIES")):
            with self.subTest(plan=plan):
                result, commands = run(plan, constants={key: "100000000"})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("probe cap exceeded", result.stderr)
                self.assertLessEqual(len(commands), CAP + 5)


class ConstantsTests(unittest.TestCase):
    def test_the_ports_are_the_ones_the_deploy_files_and_the_image_use(self) -> None:
        self.assertEqual(constant("API_OPS_PORT"), "API_OPS_PORT=9101")
        self.assertEqual(constant("WEB_PORT"), "WEB_PORT=3000")
        main = (ROOT / "deploy/main.yml").read_text()
        self.assertIn("METRILARK_WEB_UPSTREAM: web:3000", main)
        self.assertIn("PORT=3000", (ROOT / "deploy/images/web.Dockerfile").read_text())
        self.assertIn("health_uri /readyz", (ROOT / "config/caddy/Caddyfile").read_text())

    def test_the_deadlines_are_bounded(self) -> None:
        self.assertEqual(constant("API_READY_TRIES"), "API_READY_TRIES=45")
        self.assertEqual(constant("WEB_READY_TRIES"), "WEB_READY_TRIES=30")
        self.assertEqual(constant("API_READY_INTERVAL_S"), "API_READY_INTERVAL_S=2")
        self.assertEqual(constant("WEB_READY_INTERVAL_S"), "WEB_READY_INTERVAL_S=2")

    def test_the_gates_use_the_operators_ssh_helper_and_no_proxy(self) -> None:
        self.assertNotRegex(re.sub(r"(?m)^\s*#.*$", "", function_text("poll_until")), r"\bssh\b")
        self.assertIn("--noproxy '*'", function_text("api_gate"))


if __name__ == "__main__":
    unittest.main()
