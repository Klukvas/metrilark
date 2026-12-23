#!/usr/bin/env python3
"""CI step `restore-live`: the restore runners of scripts/dev, one mode after another.

The step-9 live tests need what `integration` cannot give them: a
`metrilark-ops/test-hooks` build (the operator finds the `ssh` fixture
through PATH only there; a release build runs `/usr/bin/ssh`), disposable
PostgreSQL pairs and, for some, an isolated Linux runner where they are root.
The runners in scripts/dev build what each mode needs and start their own
containers. This step runs every mode below, reports each one, and fails when
any of them fails, overruns its budget, leaves a container behind, lacks a
locally built image, or never starts a child process it claims (the step-9
test prints `child <name> started` at each start; the step reads the
runner's output for it). A docker failure of the step itself fails that mode
and the step goes on with the next.

MODES is the one table of what the step runs. OWNED (the tests the modes run,
directly or as child processes of the step-9 test) is what `integration`
excludes: `--integration-filter` prints the nextest filter steps.sh uses, and
scripts/ci/tests/integration_orphans_test.py proves every owned name is really
invoked by the runner of a mode that claims it.

    python3 -I scripts/ci/restore_live.py                  every mode
    python3 -I scripts/ci/restore_live.py --modes a,b      these modes only
    python3 -I scripts/ci/restore_live.py --list           the table
    python3 -I scripts/ci/restore_live.py --integration-filter | --owned-count
"""
from __future__ import annotations

import argparse
import os
import secrets
import signal
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import IO

ROOT = Path(__file__).resolve().parents[2]
DEV = ROOT / "scripts/dev"
# restore_step9_live.detached() labels every container of the runners with
# this when the variable is set; the step removes what a mode left behind.
LABEL = "metrilark.restore-live"
LABEL_ENV = "METRILARK_RESTORE_LIVE_LABEL"
# A runner that overruns gets SIGINT first, so its `finally` stops its containers.
GRACE_SECONDS = 60
DOCKER_TIMEOUT = 60

STEP9 = "held::remote::process::step_nine_across_process_exits"
PAIR = "held::remote::process::hours::pair::supervised::live_pair_across_service_restarts"
WRITER = "archive_run::handoff::writer_process"
ISOLATED = (
    "archive_run::isolated::children::publish",
    "archive_run::isolated::children::read_back",
    "archive_run::isolated::children::write_days",
)

STEP9_RUNNER = "restore_step9_live.py"
HOURS_RUNNER = "restore_hours_host.py"
SERVICES_RUNNER = "restore_services_live.py"
# IMAGE of scripts/dev/restore_openssh.py, which says how to build it.
OPENSSH_IMAGE = "metrilark-restore-ssh:bookworm"


@dataclass(frozen=True)
class Child:
    """A test the step-9 test starts as its own process, never a runner.

    `spawned_in` is the file under crates/ops/tests/restore_step9_live that
    passes the name to `--exact`; `gates` maps each runner that reaches the
    spawn to the literal it passes to get there.
    """
    name: str
    spawned_in: str
    gates: tuple[tuple[str, str], ...]


CHILDREN = (
    # archive_run::check -> handoff::exercise, only in the `selected` case.
    Child(WRITER, "archive_handoff.rs", (
        (STEP9_RUNNER, 'exercise("selected"'),
        (HOURS_RUNNER, '"METRILARK_TEST_STEP9_CASE": "selected"'),
    )),
    # archive_run::check -> isolated::exercise, only with the isolated archive.
    *(Child(name, "archive_isolated.rs", (
        (HOURS_RUNNER, '"METRILARK_TEST_ISOLATED_ARCHIVE": "yes"'),
    )) for name in ISOLATED),
)


@dataclass(frozen=True)
class Mode:
    name: str
    runner: str
    args: tuple[str, ...]
    # Seconds before SIGINT. Container modes are capped by the runner's own
    # `sleep 1500` anyway; host modes include the first test-hooks build.
    budget: int
    # Run with `--exact` by the runner itself (its TEST or restore_step9_live's).
    direct: tuple[str, ...]
    # Started by `direct` tests as child processes (see CHILDREN). The test
    # prints `child_marker(name)` at each start; a green mode without it fails.
    children: tuple[str, ...] = ()
    # Built locally by hand, never pulled: missing fails the mode up front.
    images: tuple[str, ...] = ()


# Measured on 2026-12-21 (host step-9 modes after the build, hours on a warm
# Docker cache): step-9 modes 25-64 s each, hours --selected 138 s. The
# container modes build the CLI and the test inside their runner first.
MODES = (
    Mode("step9", STEP9_RUNNER, (), 900, (STEP9,)),
    Mode("step9-retained", STEP9_RUNNER, ("--retained",), 600, (STEP9,)),
    Mode("step9-hourly", STEP9_RUNNER, ("--hourly",), 600, (STEP9,)),
    Mode("step9-selected", STEP9_RUNNER, ("--selected",), 600, (STEP9,), (WRITER,)),
    Mode("step9-pitr", STEP9_RUNNER, ("--pitr",), 900, (STEP9,), (WRITER,)),
    Mode("step9-physical", STEP9_RUNNER, ("--physical",), 600, (STEP9,)),
    Mode("hours-selected", HOURS_RUNNER, ("--selected",), 1560, (STEP9,), (WRITER, *ISOLATED)),
    Mode("services", SERVICES_RUNNER, (), 1560, (STEP9, PAIR)),
    Mode("services-installed", SERVICES_RUNNER, ("--installed",), 1560, (STEP9,)),
    Mode("services-openssh", SERVICES_RUNNER, ("--installed", "--openssh"), 1560, (STEP9,),
         images=(OPENSSH_IMAGE,)),
)


def owned(modes: tuple[Mode, ...] = MODES) -> tuple[str, ...]:
    """Every test the modes run, in a stable order."""
    names = {name for mode in modes for name in (*mode.direct, *mode.children)}
    return tuple(sorted(names))


def integration_filter(names: tuple[str, ...]) -> str:
    """One exact nextest term per test, the shape of INTEGRATION_ORPHANS."""
    return " | ".join(f"test(={name})" for name in names)


@dataclass(frozen=True)
class Outcome:
    mode: str
    seconds: int
    failure: str | None


class DockerError(Exception):
    """A docker command of the step itself failed; it fails the mode, not the step."""


def docker(*args: str) -> str:
    try:
        result = subprocess.run(["docker", *args], capture_output=True, text=True,
                                timeout=DOCKER_TIMEOUT, check=True)
    except subprocess.CalledProcessError as error:
        tail = (error.stderr or "").strip().splitlines()[-3:]
        raise DockerError(f"docker {args[0]} exit {error.returncode}: {' / '.join(tail)}") from error
    except (subprocess.TimeoutExpired, OSError) as error:
        raise DockerError(f"docker {args[0]}: {error}") from error
    return result.stdout


def missing_images(mode: Mode) -> list[str]:
    """Locally built images the mode needs; never built or pulled here."""
    missing = []
    for image in mode.images:
        try:
            docker("image", "inspect", "--format", "{{.Id}}", image)
        except DockerError:
            missing.append(image)
    return missing


def remove_labelled(value: str) -> int:
    """Remove the containers this mode left; they carry its unique label."""
    leaked = docker("ps", "-aq", "--filter", f"label={LABEL}={value}").split()
    if leaked:
        docker("rm", "-f", *leaked)
    return len(leaked)


def child_marker(name: str) -> str:
    """The line the step-9 test prints when it starts this child process."""
    return f"child {name} started"


def pump(stream: IO[str], seen: set[str]) -> None:
    """Echo the runner's output and keep the child markers it printed."""
    for line in stream:
        sys.stdout.write(line)
        sys.stdout.flush()
        if line.startswith("child ") and line.rstrip("\n").endswith(" started"):
            seen.add(line.rstrip("\n"))


def wait_bounded(process: subprocess.Popen[str], budget: int) -> int | None:
    """The exit code, or None when the runner overran its budget."""
    try:
        return process.wait(timeout=budget)
    except subprocess.TimeoutExpired:
        process.send_signal(signal.SIGINT)
        try:
            process.wait(timeout=GRACE_SECONDS)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        return None


def run_runner(mode: Mode, label: str) -> tuple[int | None, set[str]]:
    command = [sys.executable, "-I", str(DEV / mode.runner), *mode.args]
    process = subprocess.Popen(command, cwd=ROOT, env=dict(os.environ, **{LABEL_ENV: label}),
                               stdout=subprocess.PIPE, text=True)
    assert process.stdout is not None
    seen: set[str] = set()
    reader = threading.Thread(target=pump, args=(process.stdout, seen), daemon=True)
    reader.start()
    code = wait_bounded(process, mode.budget)
    reader.join(timeout=GRACE_SECONDS)
    return code, seen


def mode_failures(mode: Mode, label: str) -> list[str]:
    missing = missing_images(mode)
    if missing:
        return [f"image {', '.join(missing)} missing: build it as scripts/dev/restore_openssh.py says"]
    code, seen = run_runner(mode, label)
    failures = []
    if code is None:
        failures.append(f"over its budget of {mode.budget} s")
    elif code != 0:
        failures.append(f"exit {code}")
    else:
        silent = [name for name in mode.children if child_marker(name) not in seen]
        if silent:
            failures.append(f"never started child {', '.join(silent)}")
    return failures


def run_mode(mode: Mode, run_id: str) -> Outcome:
    label = f"{run_id}-{mode.name}"
    print(f"\n--- restore-live {mode.name}: {mode.runner} {' '.join(mode.args)} (budget {mode.budget} s)",
          flush=True)
    started = time.monotonic()
    failures = mode_failures(mode, label)
    seconds = round(time.monotonic() - started)
    try:
        leaked = remove_labelled(label)
        if leaked:
            failures.append(f"left {leaked} container(s), removed")
    except DockerError as error:
        failures.append(f"leftover check failed: {error}")
    return Outcome(mode.name, seconds, "; ".join(failures) or None)


def report(outcomes: list[Outcome]) -> bool:
    print("\n==== restore-live", flush=True)
    for outcome in outcomes:
        verdict = f"FAILED ({outcome.failure})" if outcome.failure else "ok"
        print(f"restore-live {outcome.mode}: {verdict} ({outcome.seconds} s)", flush=True)
    failed = [outcome.mode for outcome in outcomes if outcome.failure]
    print(f"restore-live: {len(outcomes) - len(failed)}/{len(outcomes)} modes passed", flush=True)
    return not failed


def select(names: str | None) -> tuple[Mode, ...]:
    if names is None:
        return MODES
    wanted = names.split(",")
    known = {mode.name for mode in MODES}
    unknown = [name for name in wanted if name not in known]
    if unknown:
        raise SystemExit(f"restore-live: unknown mode(s) {', '.join(unknown)} (see --list)")
    return tuple(mode for mode in MODES if mode.name in wanted)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    actions = parser.add_mutually_exclusive_group()
    actions.add_argument("--list", action="store_true", help="print the mode table")
    actions.add_argument("--integration-filter", action="store_true",
                         help="print the nextest filter of the owned tests")
    actions.add_argument("--owned-count", action="store_true", help="print the number of owned tests")
    actions.add_argument("--modes", help="comma-separated mode names; default every mode")
    args = parser.parse_args()
    if args.list:
        for mode in MODES:
            print(f"{mode.name:20} {mode.runner:26} {' '.join(mode.args):22} {mode.budget:5} s")
        return 0
    if args.integration_filter:
        print(integration_filter(owned()))
        return 0
    if args.owned_count:
        print(len(owned()))
        return 0
    modes = select(args.modes)
    bound = sum(mode.budget + GRACE_SECONDS for mode in modes)
    print(f"restore-live: {len(modes)} modes, worst case {bound // 60} min", flush=True)
    run_id = secrets.token_hex(6)
    outcomes = [run_mode(mode, run_id) for mode in modes]
    return 0 if report(outcomes) else 1


if __name__ == "__main__":
    sys.exit(main())
