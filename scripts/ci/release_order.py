"""CI step release-order (4-09 S14): scripts/release.sh --dry-run against the
rollout order of docs/operations/README.md «Выкат, откат и совместимость
версий».

  1. paragraph  the order after «Выкат:» maps item by item onto release
                steps (ROLLOUT_ITEMS); an item the map does not know fails,
                so a change of the paragraph needs a change here;
  2. release    every rollout step once, in that order, one after another;
                the preparation steps all before it, `record` after it;
  3. rollback   the rollout steps in reverse without any migration (the schema
                is never rolled back), after preflight and restore, `record`
                last;
  4. offline    both dry-runs of both environments run with stubs of every
                tool that leaves this machine (ssh, docker, sops, …) first on
                PATH; a stub that ran fails the step;
  5. data       the data step brings services up with --no-deps only, so it
                never starts or recreates an application before migrate;
  6. ingest     the ingest step and its rollback ask both nodes' /readyz first,
                put a node that is not ready first, and recreate one ingest
                at a time through ingest_on, which runs the ingest gate
                (/readyz, then the routed check) before the next;
  7. app gates  the api and web steps restart their service, then wait for
                it (api_gate: /readyz; web_gate: a page answer) and stop the
                release when it never answers.
  8. host       scripts/deploy/host-deploy.sh (stage 6, the single host) the
                same way: `--dry-run <sha>` and `--dry-run --rollback <sha>`,
                on an empty host state (the first run) and on a host that ran
                a release before, with the stubs first on PATH: its own
                preparation (HOST_PREPARE) before the same rollout, `record`
                last, its rollback as in 3, its data step with --no-deps only
                as in 5, and one closing `result: ok release=<sha>` line.

    python3 -I scripts/ci/release_order.py
"""
from __future__ import annotations

import os
import re
import stat
import subprocess
import sys
import tempfile
from collections.abc import Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OPERATIONS = ROOT / "docs/operations/README.md"
RELEASE = ROOT / "scripts/release.sh"
ENVIRONMENTS = ("staging", "production")
# Each item of the paragraph, without its parentheses, and its release steps.
ROLLOUT_ITEMS = {
    "`metrilark migrate` и `metrilark migrate-journal`": ("migrate",),
    "`metrilark migrate-clickhouse`": ("migrate-clickhouse",),
    "worker": ("worker",),
    "api и ingestion по одному экземпляру": ("api", "ingest"),
    "Next.js": ("web",),
    "Caddy": ("caddy",),
    "алиас `/js/script.js`": ("tracker-alias",),
}
# The data step brings services up before migrate: without --no-deps Compose
# would recreate the applications they depend on too (5).
DATA_FUNCTION = "data_services"
NO_DEPS_UP = re.compile(r"compose\.sh\"? up [^\n]*--no-deps")
# The ingest step and its rollback, node by node, and the functions of the gate.
INGEST_ORDER = {"ingest": ("main", "secondary"), "ingest_back": ("secondary", "main")}
INGEST_FUNCTIONS = (*INGEST_ORDER, "ingest_walk", "ingest_ready", "ingest_on", "ingest_gate")
# ingest_walk: both asked, then the swapped order (second not ready), then the fixed one.
WALK_CALLS = [("ingest_ready", "first"), ("ingest_ready", "second"), ("ingest_on", "second"), ("ingest_on", "first"),
              ("ingest_on", "first"), ("ingest_on", "second")]
APP_GATES = ("api", "web")
PREPARE = ("preflight", "build", "render", "evidence", "secrets", "ship-node", "ship-images", "data")
ROLLBACK_PREPARE = ("preflight", "restore")
CLOSE = "record"
MIGRATIONS = frozenset({"migrate", "migrate-clickhouse"})
# What a dry-run must never start: anything that reaches a node, a registry,
# a secret or the network, or builds.
STUBBED = ("ssh", "scp", "rsync", "docker", "sops", "zstd", "pnpm", "npm", "curl", "wget", "nc")
STEP_LINE = re.compile(r"^step (?P<name>[a-z-]+): .+$")
DRY_RUN_TIMEOUT_S = 60
# The single host's deploy script (stage 6, docs/plans/stage-6/single-host.md п. 6).
HOST_DEPLOY = ROOT / "scripts/deploy/host-deploy.sh"
# The files host-deploy.sh sources; the source checks read them with it.
HOST_DEPLOY_PARTS = tuple(ROOT / "scripts/deploy/host-deploy.d" / f"{name}.sh"
                          for name in ("common", "preflight", "prepare", "journal", "rollout"))
HOST_PREPARE = ("preflight", "pull", "secrets", "install", "backup", "data")
HOST_SHA = "0" * 40
HOST_RESULT = f"result: ok release={HOST_SHA}"
# Its dry run reads host state only under this directory.
HOST_ROOT_VARIABLE = "METRILARK_DEPLOY_DRY_ROOT"
# Files of a host that ran a release before: the later-run wording of each step.
HOST_LATER_STATE = ("var/lib/metrilark/releases.log", "srv/control-pg/PG_VERSION", "srv/journal/slot_a/host.record",
                    "srv/journal/slot_b/pgdata/PG_VERSION", "var/lib/metrilark/backups/pgbackrest-detached",
                    "etc/metrilark/store/generated.env")


def without_parentheses(text: str) -> str:
    result, depth = [], 0
    for character in text:
        if character == "(":
            depth += 1
        elif character == ")":
            depth = max(depth - 1, 0)
        elif depth == 0:
            result.append(character)
    return re.sub(r"\s+", " ", "".join(result)).strip()


def paragraph_items(text: str) -> list[str]:
    line = next((line for line in text.splitlines() if line.startswith("**Порядок.** Выкат:")), None)
    if line is None:
        raise ValueError(f"{OPERATIONS.name}: no «**Порядок.** Выкат:» paragraph")
    items = line.removeprefix("**Порядок.** Выкат:").split("→")
    # The last item ends with the sentence.
    items[-1] = items[-1].split(". ", 1)[0].rstrip(".")
    return [without_parentheses(item) for item in items]


def rollout_steps(items: Sequence[str]) -> tuple[list[str], list[str]]:
    steps, problems = [], []
    for item in items:
        if item not in ROLLOUT_ITEMS:
            problems.append(f"operations: «{item}» maps onto no release step (ROLLOUT_ITEMS)")
            continue
        steps.extend(ROLLOUT_ITEMS[item])
    return steps, problems


def check_release(steps: Sequence[str], rollout: Sequence[str], prepare: Sequence[str] = PREPARE) -> list[str]:
    problems = []
    for name in (*rollout, *prepare, CLOSE):
        if steps.count(name) != 1:
            problems.append(f"release: step {name} appears {steps.count(name)} times, not once")
    if problems:
        return problems
    first = steps.index(rollout[0])
    if list(steps[first:first + len(rollout)]) != list(rollout):
        problems.append(f"release: rollout {list(steps[first:first + len(rollout)])} differs from operations {list(rollout)}")
    if list(steps[:first]) != list(prepare):
        problems.append(f"release: before the rollout only {list(prepare)}, not {list(steps[:first])}")
    if list(steps[first + len(rollout):]) != [CLOSE]:
        problems.append(f"release: after the rollout only {CLOSE}, not {list(steps[first + len(rollout):])}")
    return problems


def check_rollback(steps: Sequence[str], rollout: Sequence[str]) -> list[str]:
    problems = [f"rollback: {name} would roll the schema back or forward" for name in steps if name in MIGRATIONS]
    expected = [*ROLLBACK_PREPARE, *[name for name in reversed(rollout) if name not in MIGRATIONS], CLOSE]
    if list(steps) != expected:
        problems.append(f"rollback: steps {list(steps)}, operations want {expected}")
    return problems


def check_data_step(script: str, label: str = "release.sh") -> list[str]:
    """Every `compose.sh up` of the data step carries --no-deps."""
    match = re.search(rf"^{DATA_FUNCTION}\(\) \{{\n(?P<body>.*?)^\}}\n", script, re.M | re.S)
    if match is None:
        return [f"{label}: no {DATA_FUNCTION}() function"]
    ups = re.findall(r"compose\.sh\"? up [^\n]*", without_comments(match.group("body")))
    if not ups or any(NO_DEPS_UP.search(up) is None for up in ups):
        return [f"{label}: {DATA_FUNCTION} brings services up without --no-deps: {ups}"]
    return []


def function_body(script: str, name: str) -> str | None:
    """The body of a shell function, one-line (`f() { …; }`) or multi-line."""
    one_line = re.search(rf"^{name}\(\) \{{ (?P<body>.*) \}}$", script, re.M)
    if one_line:
        return one_line.group("body")
    match = re.search(rf"^{name}\(\) \{{\n(?P<body>.*?)^\}}\n", script, re.M | re.S)
    return match.group("body") if match else None


def without_comments(body: str) -> str:
    """A shell body without comment lines and trailing comments, so a
    commented-out call does not count."""
    lines = (code_of(line) for line in body.splitlines())
    return "\n".join(line for line in lines if line.strip())


def code_of(line: str) -> str:
    """The line up to a `#` that starts a comment: at the line's start or
    after a blank, outside quotes."""
    for match in re.finditer(r"(?:^|\s)#", line):
        before = line[:match.start()]
        if before.count("'") % 2 == 0 and before.count('"') % 2 == 0:
            return before.rstrip()
    return line


def check_ingest_gate(script: str) -> list[str]:
    """The ingest step stops one ingest at a time and waits for it (5): a
    started ingest is not a ready one, and both out of Caddy at once is 503.
    Both nodes are asked first, and one that is not ready goes first, so a
    ready ingest is never restarted while the other is not."""
    found = {name: function_body(script, name) for name in INGEST_FUNCTIONS}
    missing = [name for name, body in found.items() if body is None]
    if missing:
        return [f"release.sh: no {', '.join(missing)}() function"]
    bodies = {name: without_comments(body or "") for name, body in found.items()}
    problems = []
    for name, nodes in INGEST_ORDER.items():
        calls = re.findall(r"\b(ingest_walk|ingest_on|restart)\b([^;\n]*)", bodies[name])
        if [(call, arguments.split()) for call, arguments in calls] != [("ingest_walk", list(nodes))]:
            problems.append(f"release.sh: {name}() is not `ingest_walk {' '.join(nodes)}`")
    walk = re.findall(r'\b(ingest_ready|ingest_on) "\$(first|second)"', bodies["ingest_walk"])
    if walk != WALK_CALLS or '"$first_state" == 200 && "$second_state" != 200' not in bodies["ingest_walk"]:
        problems.append(f"release.sh: ingest_walk() does not ask both nodes first and put a node that is not "
                        f"ready first: {walk}")
    if re.fullmatch(r'\s*restart "\$1" ingest\n\s*ingest_gate "\$@"', bodies["ingest_on"]) is None:
        problems.append('release.sh: ingest_on() is not `restart "$1" ingest` then `ingest_gate "$@"`')
    gate, ready = bodies["ingest_gate"], bodies["ingest_ready"]
    if not all(re.search(pattern, gate) for pattern in (r'\bingest_ready "\$node"', r"\bdie\b", r"\bedge_gate\b")):
        problems.append("release.sh: ingest_gate() lacks the /readyz wait, its die or the routed check (edge_gate)")
    if "/readyz" not in ready or "--noproxy '*'" not in ready:
        problems.append("release.sh: ingest_ready() does not ask /readyz directly (--noproxy '*')")
    return problems


def check_app_gates(script: str) -> list[str]:
    """The api and web steps wait for their service after the restart (5): a
    started api or web is not a ready one, and the release must stop at the
    one that never gets ready instead of rolling on."""
    problems = []
    for name in APP_GATES:
        step = without_comments(function_body(script, name) or "")
        if re.fullmatch(rf'\s*restart main {name}\n\s*{name}_gate\s*', step) is None:
            problems.append(f"release.sh: {name}() is not `restart main {name}` then `{name}_gate`")
        gate = without_comments(function_body(script, f"{name}_gate") or "")
        if not all(re.search(pattern, gate) for pattern in (r"\bpoll_until main\b", r"\bdie\b")):
            problems.append(f"release.sh: {name}_gate() lacks its wait (poll_until main) or its die")
    api_gate = without_comments(function_body(script, "api_gate") or "")
    if "/readyz" not in api_gate or "--noproxy '*'" not in api_gate:
        problems.append("release.sh: api_gate() does not ask /readyz directly (--noproxy '*')")
    return problems


def make_stubs(directory: Path, log: Path) -> None:
    for tool in STUBBED:
        path = directory / tool
        path.write_text(f"#!/bin/sh\necho \"{tool} $*\" >> '{log}'\nexit 97\n")
        path.chmod(stat.S_IRWXU)


def dry_run(arguments: Sequence[str], stubs: Path, script: Path = RELEASE) -> tuple[list[str], str]:
    env = {**os.environ, "PATH": f"{stubs}{os.pathsep}{os.environ.get('PATH', '')}"}
    result = subprocess.run(["bash", str(script), *arguments, "--dry-run"], capture_output=True, text=True,
                            env=env, timeout=DRY_RUN_TIMEOUT_S, check=False)
    if result.returncode != 0:
        return [], f"release.sh {' '.join(arguments)} --dry-run exited {result.returncode}: {result.stderr.strip()[-300:]}"
    names = []
    for line in result.stdout.splitlines():
        match = STEP_LINE.fullmatch(line)
        if match is None:
            return [], f"release.sh {' '.join(arguments)} --dry-run printed a line that is not a step: {line!r}"
        names.append(match.group("name"))
    return names, ""


def host_dry_run(arguments: Sequence[str], stubs: Path, root: Path,
                 script: Path = HOST_DEPLOY) -> tuple[list[str], str]:
    """The step names of a host-deploy.sh dry run, which must end with its result line."""
    env = {**os.environ, "PATH": f"{stubs}{os.pathsep}{os.environ.get('PATH', '')}", HOST_ROOT_VARIABLE: str(root)}
    command = ["bash", str(script), "--dry-run", *arguments]
    result = subprocess.run(command, capture_output=True, text=True, env=env, timeout=DRY_RUN_TIMEOUT_S, check=False)
    shown = f"host-deploy.sh --dry-run {' '.join(arguments)}"
    if result.returncode != 0:
        return [], f"{shown} exited {result.returncode}: {result.stderr.strip()[-300:]}"
    lines = result.stdout.splitlines()
    if not lines or lines[-1] != HOST_RESULT:
        return [], f"{shown} did not end with {HOST_RESULT!r}"
    names = []
    for line in lines[:-1]:
        match = STEP_LINE.fullmatch(line)
        if match is None:
            return [], f"{shown} printed a line that is not a step: {line!r}"
        names.append(match.group("name"))
    return names, ""


def host_state(root: Path, later: bool) -> Path:
    """An empty host (first run) or one with the files a recorded release leaves."""
    for relative in HOST_LATER_STATE if later else ():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("repo=2\n" if relative.endswith("pgbackrest-detached") else "18\n")
    return root


def host_source() -> str:
    """host-deploy.sh and every file it sources, as one text; a missing part is an error, not a pass."""
    missing = [str(path.relative_to(ROOT)) for path in HOST_DEPLOY_PARTS if not path.is_file()]
    if missing:
        raise FileNotFoundError(f"host-deploy.sh sources missing files: {', '.join(missing)}")
    return "\n".join(path.read_text() for path in (HOST_DEPLOY, *HOST_DEPLOY_PARTS))


def check_host(rollout: Sequence[str], stubs: Path, scratch: Path) -> list[str]:
    try:
        problems = check_data_step(host_source(), "host-deploy.sh")
    except FileNotFoundError as missing:
        return [str(missing)]
    for later in (False, True):
        root = host_state(scratch / ("later" if later else "first"), later)
        root.mkdir(parents=True, exist_ok=True)
        run = "later run" if later else "first run"
        steps, failure = host_dry_run([HOST_SHA], stubs, root)
        problems += [failure] if failure else [f"host {run} {p}" for p in check_release(steps, rollout, HOST_PREPARE)]
        steps, failure = host_dry_run(["--rollback", HOST_SHA], stubs, root)
        problems += [failure] if failure else [f"host {run} {p}" for p in check_rollback(steps, rollout)]
    return problems


def check_repository() -> list[str]:
    rollout, problems = rollout_steps(paragraph_items(OPERATIONS.read_text()))
    problems += (check_data_step(RELEASE.read_text()) + check_ingest_gate(RELEASE.read_text())
                 + check_app_gates(RELEASE.read_text()))
    if problems:
        return problems
    sha = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True,
                         check=True).stdout.strip()
    with tempfile.TemporaryDirectory() as scratch:
        stubs, log = Path(scratch) / "bin", Path(scratch) / "calls.log"
        stubs.mkdir()
        log.touch()
        make_stubs(stubs, log)
        for environment in ENVIRONMENTS:
            steps, failure = dry_run([environment], stubs)
            problems += [failure] if failure else [f"{environment} {p}" for p in check_release(steps, rollout)]
            steps, failure = dry_run([environment, "--rollback", sha], stubs)
            problems += [failure] if failure else [f"{environment} {p}" for p in check_rollback(steps, rollout)]
        problems += check_host(rollout, stubs, Path(scratch))
        problems += [f"a dry-run ran {call}" for call in log.read_text().splitlines()]
    return problems


def main() -> int:
    try:
        problems = check_repository()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        problems = [f"{type(error).__name__}: {error}"]
    for problem in problems:
        print(f"release-order: {problem}", file=sys.stderr)
    if problems:
        return 1
    print("release-order: dry-runs of staging, production and the single host follow operations; rollback reverses "
          "it without migrations; no tool that leaves the machine ran")
    return 0


if __name__ == "__main__":
    sys.exit(main())
