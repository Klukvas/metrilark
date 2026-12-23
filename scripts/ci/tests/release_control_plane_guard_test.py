"""The control-pg guard and the Caddy step of scripts/release.sh (5, release data step).

The guard refuses a release that recreates control-pg on main unless --restart-control-plane is given,
and with it while a pgBackRest copy runs; a PostgreSQL major change is refused always; a first install is
allowed; unreadable state is refused. The Caddy step recreates one node at a time and proves the HTTPS
path to an ingest before the next. The shell functions run for real with `on`, `value`, `die` and the
render stubbed; no ssh, Docker or network."""
from __future__ import annotations

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RELEASE = (ROOT / "scripts/release.sh").read_text()
GUARD = ROOT / "scripts/release_control_plane_guard.py"
WANTED = "metrilark-control-pg:content-" + "a" * 24
OLD = "metrilark-control-pg:0123456789abcdef0123456789abcdef01234567"
HASH, OTHER_HASH = "1" * 24, "2" * 24
ID_A, ID_B = "sha256:" + "a" * 64, "sha256:" + "b" * 64
IDENTITY = f"{WANTED} {HASH} 18"
LABEL = "org.metrilark.config-hash"

PS = "docker ps -a --filter 'name=^metrilark-control-pg-1$' --format '{{.Names}}'"
INSPECT = ("docker inspect --format '{{.Config.Image}}|{{.Image}}|{{index .Config.Labels \"" + LABEL + "\"}}' "
           "metrilark-control-pg-1")
IMAGE_ID = f"docker image ls --quiet --no-trunc {WANTED}"
PG_VERSION = "cat /srv/control-pg/PG_VERSION"
BACKUP = "systemctl is-active metrilark-backup-pg.service || true; pgrep -fc '[b]ackup/pg_backup[.]sh' || true"
RUNNING_SAME = f"{WANTED}|{ID_A}|{HASH}"
IDLE = "inactive\n0"
COMPOSE_LABEL = "com.docker.compose.config-hash"
COMPOSE_A, COMPOSE_B = "c" * 64, "d" * 64


def compose_hash_command(service: str) -> str:
    return f"/opt/metrilark/host/compose.sh config --hash {service}"


def running_hash_command(service: str) -> str:
    return (f"docker ps -a --filter 'name=^metrilark-{service}-1$' "
            "--format '{{.Names}}|{{.Label \"" + COMPOSE_LABEL + "\"}}'")


def function_text(name: str) -> str:
    match = (re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", RELEASE, re.M | re.S)
             or re.search(rf"^{name}\(\) \{{ [^\n]* \}}\n", RELEASE, re.M))
    assert match, name
    return match.group(0)


def constant(name: str) -> str:
    match = re.search(rf"^{name}=.*$", RELEASE, re.M)
    assert match, name
    return match.group(0)


def stubbed_on(answers: list[tuple[str, str | None]]) -> tuple[dict[str, str], str]:
    """Environment and an `on` that prints the answer of an exact command (None: it fails); others fail (9)."""
    env, branches = {}, []
    for number, (command, answer) in enumerate(answers):
        env[f"COMMAND_{number}"] = command
        env[f"ANSWER_{number}"] = answer if answer is not None else ""
        env[f"FAILS_{number}"] = "1" if answer is None else "0"
        branches.append(f'  if [[ "$2" == "$COMMAND_{number}" ]]; then '
                        f'[[ "$FAILS_{number}" == 1 ]] && return 1; printf "%s\\n" "$ANSWER_{number}"; return 0; fi')
    body = "\n".join(branches)
    return env, f"""on() {{
  printf '%s\\n' "$1 $2" >>"$LOG"
{body}
  return 9
}}"""


def run_script(answers: list[tuple[str, str | None]], body: str, functions: tuple[str, ...]) -> tuple[
        subprocess.CompletedProcess[str], list[str]]:
    env, on = stubbed_on(answers)
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "commands"
        env.update({"PATH": os.environ["PATH"], "LOG": str(log)})
        constants = "\n".join(constant(name) for name in (
            "CONFIG_HASH_LABEL", "RUNNING_IDENTITY", "COMPOSE_HASH_LABEL", "COMPOSE_HASH", "BACKUP_STATE",
            "EDGE_GATE_TRIES", "EDGE_GATE_ISSUE_TRIES", "EDGE_ID", "COMPOSE_HASH_SENTINEL"))
        script = f"""set -Eeuo pipefail
ROOT="{ROOT}"
PROJECT=metrilark
ENVIRONMENT=production
SHA=0123456789abcdef0123456789abcdef01234567
NODES=(main secondary)
{constants}
EDGE_GATE_INTERVAL_S=0
die() {{ echo "release.sh: $*" >&2; exit 1; }}
note() {{ echo "release.sh: $*" >&2; }}
deploy_dir() {{ echo /opt/metrilark; }}
value() {{
  case "$1" in
    data.control_pg_dir) echo /srv/control-pg ;;
    data.caddy_dir) echo /srv/caddy ;;
    domains.ingest) echo ingest.example.test ;;
    *) return 1 ;;
  esac
}}
compose_on() {{ printf '%s\\n' "compose $*" >>"$LOG"; [[ "${{COMPOSE_FAILS_ON:-}}" != "$1" ]]; }}
{on}
{chr(10).join(function_text(name) for name in functions)}
{body}
"""
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=60, env=env)
        return result, (log.read_text().splitlines() if log.exists() else [])


GUARD_FUNCTIONS = ("control_plane_guard", "compose_hash", "running_compose_hash", "refused_in")


def run_guard(ps: str | None, running: str | None = RUNNING_SAME, image_id: str | None = ID_A,
              pgdata: str | None = "18", backup: str | None = IDLE, flag: bool = False,
              identity: str = IDENTITY, stage: str = "preflight", wanted_compose: str | None = COMPOSE_A,
              running_compose: str | None = COMPOSE_A) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    answers = [(PS, ps), (INSPECT, running), (IMAGE_ID, image_id), (PG_VERSION, pgdata), (BACKUP, backup),
               (compose_hash_command("control-pg"), None if wanted_compose is None else f"control-pg {wanted_compose}"),
               (running_hash_command("control-pg"),
                None if running_compose is None else f"metrilark-control-pg-1|{running_compose}")]
    body = f"""RESTART_CONTROL_PLANE={1 if flag else 0}
wanted_identity() {{ [[ "$1" == main/control-pg ]] && echo "{identity}"; }}
control_plane_guard {stage}
echo "verdict $CONTROL_PLANE"
"""
    return run_script(answers, body, GUARD_FUNCTIONS)


ASKED = [f"main {command}" for command in (PS, INSPECT, IMAGE_ID, PG_VERSION, BACKUP)]
ASKED_IN_DATA = ASKED + [f"main {compose_hash_command('control-pg')}", f"main {running_hash_command('control-pg')}"]


class GuardTests(unittest.TestCase):
    def test_an_unchanged_control_pg_passes_without_the_flag(self) -> None:
        result, commands = run_guard("metrilark-control-pg-1")
        self.assertEqual((result.returncode, result.stdout), (0, "verdict unchanged\n"))
        # The preflight says what it cannot see yet.
        self.assertIn("Compose's own hash of its service (memory, port, environment, healthcheck, volumes) is "
                      "compared on main at the start of step data", result.stderr)

    def test_the_remote_commands_are_exactly_these(self) -> None:
        _, commands = run_guard("metrilark-control-pg-1")
        self.assertEqual(commands, ASKED)

    def test_stage_data_also_asks_for_compose_hashes(self) -> None:
        result, commands = run_guard("metrilark-control-pg-1", stage="data")
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "verdict unchanged\n", ""))
        self.assertEqual(commands, ASKED_IN_DATA)

    def test_stage_data_refuses_any_other_change_of_the_service_without_the_flag(self) -> None:
        # The image and its label are the same: a memory or port change shows only in Compose's hash.
        result, _ = run_guard("metrilark-control-pg-1", stage="data", running_compose=COMPOSE_B)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        for text in (f"its Compose service {'d' * 12} -> {'c' * 12}", "--restart-control-plane",
                     "the nodes have the new directory and the old containers: nothing to roll back",
                     "run the release again"):
            self.assertIn(text, result.stderr)

    def test_stage_data_allows_it_with_the_flag(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", stage="data", running_compose=COMPOSE_B, flag=True)
        self.assertEqual((result.returncode, result.stdout), (0, "verdict restart\n"))

    def test_stage_data_refuses_unreadable_compose_hashes_even_with_the_flag(self) -> None:
        for wanted, running in ((None, COMPOSE_A), (COMPOSE_A, None), ("short", COMPOSE_A), (COMPOSE_A, "")):
            with self.subTest(wanted=wanted, running=running):
                result, _ = run_guard("metrilark-control-pg-1", stage="data", wanted_compose=wanted,
                                      running_compose=running, flag=True)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Compose's hash of control-pg cannot be read on main", result.stderr)

    def test_a_preflight_refusal_does_not_speak_of_the_new_directory(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|")
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("new directory", result.stderr)

    def test_a_first_install_asks_only_for_the_container_and_needs_no_flag(self) -> None:
        result, commands = run_guard("", None, None, None, None)
        self.assertEqual((result.returncode, result.stdout, commands),
                         (0, "verdict first-install\n", [f"main {PS}"]))

    def test_a_new_image_without_the_flag_is_refused_naming_the_effect_and_the_flag(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|")
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        for text in (f"image {OLD} -> {WANTED}", "configuration (no label) -> " + HASH, "about 30 s",
                     "ingest stays ready on records it loaded within 360 s",
                     "503 on /v1/events to backend keys older than 60 s", "api requests fail",
                     "--restart-control-plane", "docs/operations/runbooks/release-rollback.md"):
            self.assertIn(text, result.stderr)

    def test_a_new_image_with_the_flag_is_announced_and_allowed(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|{HASH}", flag=True)
        self.assertEqual((result.returncode, result.stdout), (0, "verdict restart\n"))
        self.assertIn("control-pg on main restarts in step data", result.stderr)
        self.assertIn("ingest stays ready on records it loaded within 360 s", result.stderr)

    def test_a_changed_configuration_alone_needs_the_flag(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{WANTED}|{ID_A}|{OTHER_HASH}")
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"configuration {OTHER_HASH} -> {HASH}", result.stderr)

    def test_the_same_tag_under_another_image_id_needs_the_flag(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{WANTED}|{ID_B}|{HASH}", ID_A)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"the container runs {ID_B}", result.stderr)

    def test_a_running_copy_is_refused_even_with_the_flag(self) -> None:
        for state in ("activating\n0", "inactive\n1", "active\n0"):
            with self.subTest(state=state):
                result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|", backup=state, flag=True)
                self.assertEqual((result.returncode, result.stdout), (1, ""))
                self.assertIn("a pgBackRest copy runs on main", result.stderr)

    def test_an_unreadable_copy_state_is_refused_with_the_flag(self) -> None:
        for state in (None, "unknown\n0", "inactive\n"):
            with self.subTest(state=state):
                result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|", backup=state, flag=True)
                self.assertEqual(result.returncode, 1)
                self.assertIn("cannot be read", result.stderr)

    def test_a_running_copy_does_not_block_an_unchanged_control_pg(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", backup="activating\n1")
        self.assertEqual((result.returncode, result.stdout), (0, "verdict unchanged\n"))

    def test_a_major_change_is_refused_even_with_the_flag(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{OLD}|{ID_B}|", pgdata="17", flag=True)
        self.assertEqual(result.returncode, 1)
        for text in ("PGDATA is PostgreSQL 17", "image is PostgreSQL 18", "Мажорное обновление control-pg",
                     "Refused even with --restart-control-plane"):
            self.assertIn(text, result.stderr)

    def test_an_unreadable_pg_version_is_refused(self) -> None:
        for pgdata in (None, "", "x"):
            with self.subTest(pgdata=pgdata):
                result, _ = run_guard("metrilark-control-pg-1", pgdata=pgdata)
                self.assertEqual(result.returncode, 1)
                self.assertIn("PG_VERSION cannot be read", result.stderr)

    def test_an_unreadable_running_container_is_refused(self) -> None:
        for running in (None, "", f"{WANTED}|not-an-id|{HASH}"):
            with self.subTest(running=running):
                result, _ = run_guard("metrilark-control-pg-1", running)
                self.assertEqual(result.returncode, 1)
                self.assertIn("cannot be read", result.stderr)

    def test_an_uninspectable_release_image_under_the_running_tag_is_refused(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", image_id=None)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot be inspected", result.stderr)

    def test_a_failed_container_query_is_refused_not_taken_for_a_first_install(self) -> None:
        result, _ = run_guard(None)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot ask main for its control-pg container", result.stderr)

    def test_a_missing_label_reads_as_no_label(self) -> None:
        result, _ = run_guard("metrilark-control-pg-1", f"{WANTED}|{ID_A}|<no value>")
        self.assertEqual(result.returncode, 1)
        self.assertIn("configuration (no label)", result.stderr)


def run_edge(nodes: dict[str, tuple[str | None, str | None, list[str]]], plan: str = "edge",
             certificates: dict[str, str] | None = None, issue_tries: int | None = None,
             unhealthy: str = "") -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """nodes: name -> (Caddy's container ID before `up`, after it, the gate's answers in order). An ID `-` is
    no container, `fail` a failed query; a gate answer `fail` is a failed curl. certificates: name -> what
    `find` prints (default: one). unhealthy: the node whose `up --wait` fails. `on` runs in command
    substitutions, so the answer counts live in files."""
    certificates = certificates or {}
    body_lines = [f"COMPOSE_FAILS_ON={unhealthy}"]
    for node, (before, after, statuses) in nodes.items():
        body_lines += [f'STATUSES_{node}="{" ".join(statuses)}"', f'IDS_{node}="{before} {after}"']
    if issue_tries is not None:
        body_lines.append(f"EDGE_GATE_ISSUE_TRIES={issue_tries}")
    # Per-node answers: this `on` replaces run_script's.
    script_on = ["answer() {",
                 '  local name="$2_$1" n',
                 '  local list=(${!name})',
                 '  n=$(cat "$LOG.$2.$1" 2>/dev/null || echo 0)',
                 '  echo $((n + 1)) >"$LOG.$2.$1"',
                 '  [[ $n -lt ${#list[@]} ]] || { printf "$3"; return 7; }',
                 '  [[ "${list[$n]}" == fail ]] && { printf "$3"; return 7; }',
                 '  [[ "${list[$n]}" == - ]] || printf %s "${list[$n]}"',
                 "}",
                 "on() {", '  printf \'%s\\n\' "$1 $2" >>"$LOG"']
    for node in nodes:
        certificate = certificates.get(node, CERTIFICATE)
        script_on.append(f'  if [[ "$1" == {node} && "$2" == "$CERT_CMD" ]]; then echo "{certificate}"; return 0; fi')
    script_on += ['  if [[ "$2" == "$ID_CMD" ]]; then answer "$1" IDS ""; return; fi',
                  '  if [[ "$2" == "$GATE_CMD" ]]; then answer "$1" STATUSES 000; return; fi',
                  '  return 9', "}"]
    body = "\n".join([*body_lines, *script_on,
                      f"ID_CMD={shell_quote(EDGE_ID)}",
                      f"CERT_CMD={shell_quote(CERT)}",
                      f"GATE_CMD={shell_quote(GATE)}",
                      plan, "echo done"])
    return run_script([], body, ("edge", "edge_back", "edge_on", "edge_gate", "certificate_on"))


def shell_quote(text: str) -> str:
    return "'" + text.replace("'", "'\\''") + "'"


GATE = ("curl --silent --output /dev/null --write-out '%{http_code}' --max-time 10 "
        "--resolve ingest.example.test:443:127.0.0.1 --request POST https://ingest.example.test/v1/events")
CERT = "find /srv/caddy/caddy/certificates -name ingest.example.test.crt -print -quit 2>/dev/null || true"
CERTIFICATE = "/srv/caddy/caddy/certificates/acme/ingest.example.test/ingest.example.test.crt"
EDGE_ID = "docker ps -aq --no-trunc --filter 'name=^metrilark-caddy-1$'"
OLD_ID, NEW_ID = "e" * 64, "f" * 64


def edge_commands(node: str) -> list[str]:
    return [f"{node} {CERT}", f"{node} {EDGE_ID}", f"compose {node} up --detach --no-deps --wait caddy",
            f"{node} {EDGE_ID}"]


class CaddyStepTests(unittest.TestCase):
    """Compose decides whether Caddy changed (always `up --no-deps`); the step reads its container ID around it."""

    def test_both_nodes_in_order_each_up_without_deps_then_the_gate(self) -> None:
        result, commands = run_edge({"main": (OLD_ID, OLD_ID, ["415"]), "secondary": (OLD_ID, OLD_ID, ["401"])})
        self.assertEqual((result.returncode, result.stdout), (0, "done\n"), result.stderr)
        self.assertEqual(commands, [*edge_commands("main"), f"main {GATE}",
                                    *edge_commands("secondary"), f"secondary {GATE}"])
        self.assertNotIn("recreated", result.stderr)

    def test_the_step_never_asks_config_hash_of_caddy(self) -> None:
        code = "\n".join(line for line in function_text("edge_on").splitlines() if not line.strip().startswith("#"))
        self.assertNotIn("compose_hash", code)
        self.assertNotIn("config --hash", code)

    def test_a_recreated_caddy_is_announced_with_the_dashboard_blip_on_main(self) -> None:
        result, _ = run_edge({"main": (OLD_ID, NEW_ID, ["415"]), "secondary": ("-", NEW_ID, ["415"])})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"main: Compose recreated Caddy ({'e' * 12} -> {'f' * 12})", result.stderr)
        self.assertIn("the dashboard did not answer", result.stderr)
        self.assertIn(f"secondary: Compose recreated Caddy ( -> {'f' * 12})", result.stderr)
        self.assertEqual(result.stderr.count("dashboard"), 1)

    def test_a_node_without_a_certificate_waits_longer_and_says_a_rerun_is_safe(self) -> None:
        result, commands = run_edge({"main": ("-", NEW_ID, ["503"] * 35 + ["415"]),
                                     "secondary": (OLD_ID, OLD_ID, ["415"])},
                                    certificates={"main": ""}, issue_tries=40)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands.count(f"main {GATE}"), 36)
        self.assertIn("main: no certificate for ingest.example.test yet", result.stderr)
        self.assertIn("run the release again: every step keeps what is done", result.stderr)
        self.assertNotIn("secondary: no certificate", result.stderr)

    def test_a_run_again_without_a_certificate_keeps_the_long_window(self) -> None:
        # Caddy is not recreated now, but its order is still running.
        result, commands = run_edge({"main": (NEW_ID, NEW_ID, ["503"] * 35 + ["415"]),
                                     "secondary": (OLD_ID, OLD_ID, ["415"])},
                                    certificates={"main": ""}, issue_tries=40)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands.count(f"main {GATE}"), 36)

    def test_the_certificate_window_is_ten_times_the_normal_one(self) -> None:
        self.assertEqual(constant("EDGE_GATE_ISSUE_TRIES"), "EDGE_GATE_ISSUE_TRIES=300")
        self.assertEqual(constant("EDGE_GATE_TRIES"), "EDGE_GATE_TRIES=30")

    def test_an_unreadable_caddy_container_stops_the_step(self) -> None:
        result, commands = run_edge({"main": ("fail", OLD_ID, ["415"]), "secondary": (OLD_ID, OLD_ID, ["415"])})
        self.assertEqual(result.returncode, 1)
        self.assertIn("main: cannot ask for its Caddy container", result.stderr)
        self.assertNotIn("compose main up --detach --no-deps --wait caddy", commands)

    def test_the_gate_waits_for_an_ingest_answer(self) -> None:
        result, commands = run_edge({"main": (OLD_ID, OLD_ID, ["fail", "503", "502", "404", "415"]),
                                     "secondary": (OLD_ID, OLD_ID, ["400"])})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands.count(f"main {GATE}"), 5)

    def test_a_failing_gate_stops_before_the_second_node(self) -> None:
        result, commands = run_edge({"main": (OLD_ID, OLD_ID, ["503"] * 40), "secondary": (OLD_ID, OLD_ID, ["415"])})
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn("main: Caddy does not reach an ingest over HTTPS after 30 tries (last status '503')",
                      result.stderr)
        self.assertEqual(commands.count(f"main {GATE}"), 30)
        self.assertFalse([command for command in commands if command.startswith("secondary")
                          or command.startswith("compose secondary")])

    def test_an_unhealthy_caddy_stops_with_a_clear_message_before_the_second_node(self) -> None:
        result, commands = run_edge({"main": (OLD_ID, NEW_ID, ["415"]), "secondary": (OLD_ID, OLD_ID, ["415"])},
                                    unhealthy="main")
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn("main: Caddy did not come up healthy", result.stderr)
        self.assertEqual(commands, [f"main {CERT}", f"main {EDGE_ID}",
                                    "compose main up --detach --no-deps --wait caddy"])

    def test_a_rollback_walks_the_secondary_first(self) -> None:
        result, commands = run_edge({"main": (OLD_ID, OLD_ID, ["415"]), "secondary": (OLD_ID, OLD_ID, ["415"])},
                                    plan="edge_back")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(commands[0].startswith("secondary "))


def run_clickhouse(running: str | None, wanted: str | None) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    answers = [(running_hash_command("clickhouse"), running),
               (compose_hash_command("clickhouse"), None if wanted is None else f"clickhouse {wanted}")]
    return run_script(answers, "clickhouse_compose_guard\necho passed\n",
                      ("clickhouse_compose_guard", "compose_hash", "running_compose_hash"))


class ClickHouseComposeGuardTests(unittest.TestCase):
    """At the start of step data: any change of ClickHouse's Compose service is refused, no flag."""

    def test_an_unchanged_service_passes_with_exactly_these_commands(self) -> None:
        result, commands = run_clickhouse(f"metrilark-clickhouse-1|{COMPOSE_A}", COMPOSE_A)
        self.assertEqual((result.returncode, result.stdout), (0, "passed\n"), result.stderr)
        self.assertEqual(commands, [f"main {running_hash_command('clickhouse')}",
                                    f"main {compose_hash_command('clickhouse')}"])

    def test_a_first_install_passes(self) -> None:
        result, commands = run_clickhouse("", None)
        self.assertEqual((result.returncode, result.stdout), (0, "passed\n"))
        self.assertEqual(commands, [f"main {running_hash_command('clickhouse')}"])

    def test_a_changed_service_is_refused_pointing_to_the_runbook(self) -> None:
        result, _ = run_clickhouse(f"metrilark-clickhouse-1|{COMPOSE_B}", COMPOSE_A)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        for text in ("would recreate ClickHouse on main under running writers", f"{'d' * 12} -> {'c' * 12}",
                     "docs/operations/runbooks/clickhouse-lts.md", "nothing to roll back"):
            self.assertIn(text, result.stderr)

    def test_unreadable_state_is_refused(self) -> None:
        for running, wanted, text in ((None, COMPOSE_A, "cannot ask main for its ClickHouse container"),
                                      ("metrilark-clickhouse-1|", COMPOSE_A, "cannot be read"),
                                      (f"metrilark-clickhouse-1|{COMPOSE_A}", None, "cannot be read")):
            with self.subTest(running=running, wanted=wanted):
                result, _ = run_clickhouse(running, wanted)
                self.assertEqual(result.returncode, 1)
                self.assertIn(text, result.stderr)


VERSION = "docker compose version --short"
SENTINEL_UP = "compose main up --detach --no-deps --force-recreate --wait node-exporter"
SENTINEL_HASH = f"main {compose_hash_command('node-exporter')}"
SENTINEL_LABEL = f"main {running_hash_command('node-exporter')}"


def run_self_test(printed: str | None, label: str | None, compose_fails: bool = False) -> tuple[
        subprocess.CompletedProcess[str], list[str]]:
    """printed: what `config --hash node-exporter` prints; label: `<container>|<hash>` of the fresh container."""
    answers = [(compose_hash_command("node-exporter"), printed), (running_hash_command("node-exporter"), label),
               (VERSION, "2.21.0-desktop.1")]
    body = ("COMPOSE_FAILS_ON=main\n" if compose_fails else "") + "compose_hash_self_test\necho passed\n"
    return run_script(answers, body, ("compose_hash_self_test", "compose_hash", "running_compose_hash"))


class ComposeHashSelfTestTests(unittest.TestCase):
    """Compose 2.21 printed another service's hash: the data step first recreates node-exporter from the new
    directory and requires its fresh label to equal `config --hash`. Nothing else (release log, other
    services, what the release changed) takes part, so a rollback before it or a first install is no case."""

    def test_a_fresh_label_equal_to_the_hash_passes_with_exactly_these_commands(self) -> None:
        result, commands = run_self_test(f"node-exporter {COMPOSE_A}", f"metrilark-node-exporter-1|{COMPOSE_A}")
        self.assertEqual((result.returncode, result.stdout), (0, "passed\n"), result.stderr)
        self.assertEqual(commands, [SENTINEL_UP, SENTINEL_HASH, SENTINEL_LABEL])
        self.assertIn("main: node-exporter is restarted to check Compose's config --hash", result.stderr)

    def test_a_label_that_differs_refuses_naming_the_compose_version(self) -> None:
        result, commands = run_self_test(f"node-exporter {COMPOSE_A}", f"metrilark-node-exporter-1|{COMPOSE_B}")
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertEqual(commands, [SENTINEL_UP, SENTINEL_HASH, SENTINEL_LABEL, f"main {VERSION}"])
        self.assertIn(f"Compose 2.21.0-desktop.1 on main prints the hash '{'c' * 12}' for node-exporter",
                      result.stderr)
        self.assertIn(f"carries '{'d' * 12}': this Compose cannot tell the data step what it recreates; refusing",
                      result.stderr)

    def test_a_line_naming_another_service_is_refused(self) -> None:
        # The 2.21 quirk: asked for one service, it printed another service's line.
        for printed in (f"cadvisor {COMPOSE_A}", f"node-exporter {COMPOSE_A}\ncadvisor {COMPOSE_A}", None):
            with self.subTest(printed=printed):
                result, _ = run_self_test(printed, f"metrilark-node-exporter-1|{COMPOSE_A}")
                self.assertEqual(result.returncode, 1)
                self.assertIn("this Compose cannot tell the data step what it recreates", result.stderr)

    def test_a_missing_container_after_up_is_refused(self) -> None:
        result, _ = run_self_test(f"node-exporter {COMPOSE_A}", "")
        self.assertEqual(result.returncode, 1)
        self.assertIn("its fresh container carries ''", result.stderr)

    def test_a_failed_up_stops_before_any_hash(self) -> None:
        result, commands = run_self_test(f"node-exporter {COMPOSE_A}", f"metrilark-node-exporter-1|{COMPOSE_A}",
                                         compose_fails=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(commands, [SENTINEL_UP])

    def test_the_guards_compare_only_services_without_depends_on(self) -> None:
        self.assertEqual(constant("COMPOSE_HASH_GUARDED"), "COMPOSE_HASH_GUARDED='control-pg clickhouse'")
        data = function_text("data_services")
        self.assertLess(data.index("compose_hash_self_test"), data.index("control_plane_guard data"))


class WiringTests(unittest.TestCase):
    def test_preflight_runs_the_guard_after_the_clickhouse_guard(self) -> None:
        preflight = function_text("preflight")
        self.assertLess(preflight.index("clickhouse_image_guard"), preflight.index("control_plane_guard"))

    def test_the_data_step_asks_the_guard_again_before_compose(self) -> None:
        data = function_text("data_services")
        self.assertLess(data.index("control_plane_guard data"), data.index("compose.sh up"))
        self.assertLess(data.index("clickhouse_compose_guard"), data.index("compose.sh up"))
        self.assertIn("control_plane_guard preflight", function_text("preflight"))
        self.assertIn("up --detach --wait --no-deps", data)
        self.assertIn("$EDGE", data)

    def test_the_guard_script_is_the_one_the_function_calls(self) -> None:
        self.assertIn("scripts/release_control_plane_guard.py", function_text("control_plane_guard"))
        self.assertTrue(GUARD.is_file())

    def test_the_flag_is_refused_with_a_rollback(self) -> None:
        result = subprocess.run(["bash", str(ROOT / "scripts/release.sh"), "staging", "--rollback", "a" * 40,
                                 "--restart-control-plane", "--dry-run"], capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 1)
        self.assertIn("a rollback never recreates control-pg", result.stderr)

    def test_the_dry_run_names_both_guards_and_the_flag(self) -> None:
        for flag, wording in (((), "is refused"), (("--restart-control-plane",), "accepted by --restart-control-plane")):
            with self.subTest(flag=flag):
                result = subprocess.run(["bash", str(ROOT / "scripts/release.sh"), "staging", *flag, "--dry-run"],
                                        capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, 0, result.stderr)
                preflight = result.stdout.splitlines()[0]
                for text in ("ClickHouse guard", "control-pg guard", wording, "PostgreSQL major change is refused"):
                    self.assertIn(text, preflight)

    def test_the_rollback_plan_has_a_caddy_step_and_no_data_step(self) -> None:
        plan = function_text("rollback_plan")
        self.assertIn("edge_back", plan)
        self.assertNotIn("data_services", plan)


if __name__ == "__main__":
    unittest.main()
