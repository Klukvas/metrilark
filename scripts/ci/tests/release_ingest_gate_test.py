"""The ingest step of scripts/release.sh and its gate (5).

Ingest has no healthcheck, so `compose up --wait` returns once it started. Before the next node the step
waits for /readyz 200 on the node's WireGuard address, gives both Caddies one health tick, then proves
POST /v1/events through each running Caddy. Both nodes are asked first: a node that is not ready goes
first, so a ready ingest is never restarted while the other is not (a rollback from half-way). A node
that never gets ready stops the step and the other node is not touched; the message says what the other
node last answered. The shell functions run for real with `on`, `value`, `compose_on` and `sleep`
stubbed; no ssh, Docker or network."""
from __future__ import annotations

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
CAP = 400  # commands the stub `on` accepts before it kills the run: a broken deadline fails fast, it does not hang
RELEASE = (ROOT / "scripts/release.sh").read_text()
ADDRESSES = {"main": "192.0.2.1", "secondary": "192.0.2.2"}
GATE = ("curl --silent --output /dev/null --write-out '%{http_code}' --max-time 10 "
        "--resolve ingest.example.test:443:127.0.0.1 --request POST https://ingest.example.test/v1/events")
CERT = "find /srv/caddy/caddy/certificates -name ingest.example.test.crt -print -quit 2>/dev/null || true"
RUNNING = "docker ps -q --no-trunc --filter 'name=^metrilark-caddy-1$' --filter status=running"
FUNCTIONS = ("ingest", "ingest_back", "ingest_walk", "ingest_ready", "ingest_on", "ingest_gate", "restart",
             "edge_gate", "certificate_on")
CONSTANTS = ("PROJECT", "INGEST_OPS_PORT", "INGEST_READY_TRIES", "INGEST_READY_INTERVAL_S", "INGEST_STATE_TRIES",
             "INGEST_ROUTE_SETTLE_S", "EDGE_RUNNING", "EDGE_GATE_TRIES", "EDGE_GATE_INTERVAL_S")


def ready(node: str) -> str:
    return (f"curl --noproxy '*' --silent --output /dev/null --write-out '%{{http_code}}' --max-time 5 "
            f"http://{ADDRESSES[node]}:9102/readyz")


def asked(node: str, polls: int) -> list[str]:
    """`polls` /readyz questions to the node, 2 s apart."""
    commands = []
    for index in range(polls):
        commands += (["sleep 2"] if index else []) + [f"{node} {ready(node)}"]
    return commands


def up(node: str) -> str:
    return f"compose {node} up --detach --no-deps --wait ingest"


def function_text(name: str) -> str:
    match = (re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", RELEASE, re.M | re.S)
             or re.search(rf"^{name}\(\) \{{ [^\n]* \}}\n", RELEASE, re.M))
    assert match, name
    return match.group(0)


def constant(name: str) -> str:
    match = re.search(rf"^{name}=.*$", RELEASE, re.M)
    assert match, name
    return match.group(0)


def quoted(text: str) -> str:
    return "'" + text.replace("'", "'\\''") + "'"


def run(plan: str, ready_answers: dict[str, list[str]], gate_answers: dict[str, list[str]] | None = None,
        caddy: dict[str, bool] | None = None, constants: dict[str, str] | None = None
        ) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """ready_answers / gate_answers: per node, what /readyz and the routed probe answer in turn (`fail`: curl
    fails with 000; `sshfail`: ssh itself fails and prints nothing; past the end: 000 and a failure). caddy: per
    node, whether a Caddy with a certificate runs. constants: overrides, to break a deadline on purpose; the stub
    `on` kills the run after CAP commands instead of letting it hang."""
    overrides = constants or {}
    gate_answers = gate_answers or {node: ["415"] for node in ADDRESSES}
    caddy = caddy or {node: True for node in ADDRESSES}
    lines = []
    for node in ADDRESSES:
        lines += [f'READY_{node}="{" ".join(ready_answers.get(node, []))}"',
                  f'GATE_{node}="{" ".join(gate_answers.get(node, []))}"',
                  f"READY_CMD_{node}={quoted(ready(node))}",
                  f"CADDY_{node}={'yes' if caddy[node] else ''}"]
    script = f"""set -Eeuo pipefail
{chr(10).join(f"{name}={overrides[name]}" if name in overrides else constant(name) for name in CONSTANTS)}
NODES=(main secondary)
{chr(10).join(lines)}
GATE_CMD={quoted(GATE)}
CERT_CMD={quoted(CERT)}
RUNNING_CMD={quoted(RUNNING)}
die() {{ echo "release.sh: $*" >&2; exit 1; }}
note() {{ echo "release.sh: $*" >&2; }}
sleep() {{ printf '%s\\n' "sleep $1" >>"$LOG"; }}
value() {{
  case "$1" in
    nodes.main.wireguard_address) echo {ADDRESSES['main']} ;;
    nodes.secondary.wireguard_address) echo {ADDRESSES['secondary']} ;;
    data.caddy_dir) echo /srv/caddy ;;
    domains.ingest) echo ingest.example.test ;;
    *) return 1 ;;
  esac
}}
compose_on() {{ printf '%s\\n' "compose $*" >>"$LOG"; }}
answer() {{
  local name="$2_$1" n
  local list=(${{!name}})
  n=$(cat "$LOG.$2.$1" 2>/dev/null || echo 0)
  echo $((n + 1)) >"$LOG.$2.$1"
  [[ $n -lt ${{#list[@]}} ]] || {{ printf 000; return 7; }}
  [[ "${{list[$n]}}" == sshfail ]] && return 255
  [[ "${{list[$n]}}" == fail ]] && {{ printf 000; return 7; }}
  printf %s "${{list[$n]}}"
}}
on() {{
  printf '%s\\n' "$1 $2" >>"$LOG"
  if [[ $(wc -l <"$LOG") -gt {CAP} ]]; then echo "probe cap exceeded: the deadline did not stop the loop" >&2; kill -KILL 0; fi
  local ready_cmd="READY_CMD_$1" caddy="CADDY_$1"
  if [[ "$2" == "${{!ready_cmd}}" ]]; then answer "$1" READY; return; fi
  if [[ "$2" == "$GATE_CMD" ]]; then answer "$1" GATE; return; fi
  if [[ "$2" == "$RUNNING_CMD" ]]; then [[ -z "${{!caddy}}" ]] || echo "{'f' * 64}"; return 0; fi
  if [[ "$2" == "$CERT_CMD" ]]; then [[ -z "${{!caddy}}" ]] || echo /srv/caddy/caddy/certificates/x.crt; return 0; fi
  return 9
}}
{chr(10).join(function_text(name) for name in FUNCTIONS)}
{plan}
echo done
"""
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "commands"
        env = {"PATH": os.environ["PATH"], "LOG": str(log)}
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=60, env=env,
                                start_new_session=True)
        return result, (log.read_text().splitlines() if log.exists() else [])


def routed(node: str, statuses: int = 1) -> list[str]:
    return [f"{node} {RUNNING}", f"{node} {CERT}", *[f"{node} {GATE}"] * statuses]


def gated(node: str, polls: int = 1) -> list[str]:
    """One node's restart and gate with `polls` /readyz answers, the last 200, and both Caddies routing."""
    return [up(node), *asked(node, polls), "sleep 12", *routed("main"), *routed("secondary")]


UNREADY = ["503"] * 3
FIRST_NOTE = "main: ingest did not become ready: /readyz answered '503' after 45 tries; the other node's ingest"


class IngestGateTests(unittest.TestCase):
    def test_both_ready_walks_main_then_the_secondary_with_exactly_these_commands(self) -> None:
        result, commands = run("ingest", {"main": ["200", "200"], "secondary": ["200", "200"]},
                               {"main": ["415", "415"], "secondary": ["401", "415"]})
        self.assertEqual((result.returncode, result.stdout), (0, "done\n"), result.stderr)
        self.assertEqual(commands, [*asked("main", 1), *asked("secondary", 1), *gated("main"), *gated("secondary")])
        self.assertIn("main: ingest is ready; 12 s for both Caddies to take it back", result.stderr)
        self.assertNotIn("NEITHER", result.stderr)

    def test_ready_after_some_polls_waits_for_it(self) -> None:
        result, commands = run("ingest", {"main": ["200", "fail", "503", "503", "200"], "secondary": ["200", "200"]},
                               {"main": ["415", "415"], "secondary": ["415", "415"]})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, [*asked("main", 1), *asked("secondary", 1), *gated("main", polls=4),
                                    *gated("secondary")])

    def test_never_ready_dies_saying_the_other_served_and_does_not_touch_it(self) -> None:
        result, commands = run("ingest", {"main": ["200", *["503"] * 60], "secondary": ["200"]})
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn(f"{FIRST_NOTE} (secondary) answered /readyz 200 when last asked and was not touched",
                      result.stderr)
        self.assertEqual(commands, [*asked("main", 1), *asked("secondary", 1), up("main"), *asked("main", 45)])

    def test_a_rollback_from_half_way_restarts_the_unready_main_before_the_serving_secondary(self) -> None:
        result, commands = run("ingest_back", {"main": [*UNREADY, "200"], "secondary": ["200", "200"]},
                               {"main": ["415", "415"], "secondary": ["415", "415"]})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, [*asked("secondary", 1), *asked("main", 3), *gated("main"), *gated("secondary")])
        self.assertIn("main: ingest is not ready (/readyz '503') and serves nothing: it goes first, secondary after it",
                      result.stderr)

    def test_a_rollback_whose_unready_node_fails_again_never_restarts_the_ready_one(self) -> None:
        result, commands = run("ingest_back", {"main": [*UNREADY, *["503"] * 45], "secondary": ["200"]})
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"{FIRST_NOTE} (secondary) answered /readyz 200 when last asked and was not touched",
                      result.stderr)
        self.assertNotIn(up("secondary"), commands)
        self.assertEqual(commands, [*asked("secondary", 1), *asked("main", 3), up("main"), *asked("main", 45)])

    def test_an_initial_probe_that_fails_over_ssh_counts_as_not_ready(self) -> None:
        result, commands = run("ingest", {"main": ["200", "200"], "secondary": ["sshfail"] * 3 + ["200"]},
                               {"main": ["415", "415"], "secondary": ["415", "415"]})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("secondary: ingest is not ready (/readyz 'none') and serves nothing: it goes first, main after "
                      "it", result.stderr)
        self.assertEqual(commands, [*asked("main", 1), *asked("secondary", 3), *gated("secondary"), *gated("main")])

    def test_a_broken_deadline_fails_the_run_quickly_instead_of_hanging(self) -> None:
        result, commands = run("ingest", {"main": ["200"], "secondary": ["200"]},
                               constants={"INGEST_READY_TRIES": "100000000"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("probe cap exceeded", result.stderr)
        self.assertLessEqual(len(commands), CAP + 5)

    def test_neither_ready_keeps_the_fixed_order_and_says_so(self) -> None:
        for plan, order in (("ingest", ("main", "secondary")), ("ingest_back", ("secondary", "main"))):
            with self.subTest(plan=plan):
                result, commands = run(plan, {"main": [*UNREADY, "200"], "secondary": [*UNREADY, "200"]},
                                       {"main": ["415", "415"], "secondary": ["415", "415"]})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(commands, [*asked(order[0], 3), *asked(order[1], 3), *gated(order[0]),
                                            *gated(order[1])])
                self.assertIn(f"NEITHER ingest is ready (/readyz {order[0]} '503', {order[1]} '503'): /v1/events is "
                              "down already", result.stderr)

    def test_neither_ready_and_a_failed_gate_says_the_other_was_not_ready(self) -> None:
        result, _ = run("ingest", {"main": [*UNREADY, *["503"] * 45], "secondary": UNREADY})
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"{FIRST_NOTE} (secondary) was not ready either (/readyz '503' when last asked)", result.stderr)

    def test_a_routed_probe_answered_by_caddy_waits_for_an_ingest_answer(self) -> None:
        result, commands = run("ingest", {"main": ["200", "200"], "secondary": ["200", "200"]},
                               {"main": ["503", "502", "415", "415"], "secondary": ["415", "415"]})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands[2:10], [up("main"), f"main {ready('main')}", "sleep 12", f"main {RUNNING}",
                                          f"main {CERT}", f"main {GATE}", "sleep 2", f"main {GATE}"])

    def test_a_caddy_that_never_routes_stops_before_the_secondary(self) -> None:
        result, commands = run("ingest", {"main": ["200", "200"], "secondary": ["200"]},
                               {"main": ["503"] * 40, "secondary": ["415"]})
        self.assertEqual(result.returncode, 1)
        self.assertIn("main: Caddy does not reach an ingest over HTTPS after 30 tries", result.stderr)
        self.assertNotIn(up("secondary"), commands)

    def test_a_first_install_without_caddy_skips_the_routed_check(self) -> None:
        result, commands = run("ingest", {"main": ["fail"] * 3 + ["200"], "secondary": ["fail"] * 3 + ["200"]},
                               caddy={"main": False, "secondary": False})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(f"main {GATE}", commands)
        self.assertEqual(result.stderr.count("no Caddy with a certificate runs yet"), 4)
        self.assertIn("(or this is the first install)", result.stderr)

    def test_a_rollback_with_both_ready_walks_the_secondary_first(self) -> None:
        result, commands = run("ingest_back", {"main": ["200", "200"], "secondary": ["200", "200"]},
                               {"main": ["415", "415"], "secondary": ["415", "415"]})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, [*asked("secondary", 1), *asked("main", 1), *gated("secondary"), *gated("main")])

    def test_the_bound_is_derived_from_the_caddyfile(self) -> None:
        caddyfile = (ROOT / "config/caddy/Caddyfile").read_text()
        interval = int(re.search(r"health_interval (\d+)s", caddyfile).group(1))
        timeout = int(re.search(r"health_timeout (\d+)s", caddyfile).group(1))
        fail_duration = int(re.search(r"fail_duration (\d+)s", caddyfile).group(1))
        settle = int(constant("INGEST_ROUTE_SETTLE_S").split("=")[1])
        self.assertGreater(settle, max(interval + timeout, fail_duration))
        self.assertEqual(constant("INGEST_READY_TRIES"), "INGEST_READY_TRIES=45")
        self.assertEqual(constant("INGEST_OPS_PORT"), "INGEST_OPS_PORT=9102")


if __name__ == "__main__":
    unittest.main()
