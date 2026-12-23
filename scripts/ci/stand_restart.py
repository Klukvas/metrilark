#!/usr/bin/env python3
"""Step staging-smoke, phase 3 (ticket 4-14 S7): stop/start keeps the data,
and operator-env reaches no process.

    python3 -I scripts/ci/stand_restart.py --state-dir <staging-up.sh state>

Runs after phase 2, whose demo-site pageview is in getOverview of the demo
project. Then:

  1. getOverview pageviews of the demo project (yesterday and today, UTC,
     the project's timezone) as the demo owner: at least 1, else the check
     would be vacuous;
  2. `staging-up.sh operator-env`: the file is 0600, outside secrets/, and
     carries the three operator secrets (control-pg, journal, ClickHouse
     admin);
  3. `staging-up.sh stop`: no recorded process is still ours, no container
     of the stand runs;
  4. `staging-up.sh start` from an environment that holds every
     METRILARK_OPERATOR_* value, as an operator shell that sourced the file;
  5. every /readyz is 200 again; no process environment (`ps eww`) holds a
     METRILARK_OPERATOR_ name or any of the three operator secrets, and no
     `*_FILE` names operator.env (the B2-5 search of phase 1, for the operator file);
  6. getOverview pageviews again, nothing sent in between: not fewer than
     in step 1.

Nothing printed carries a secret or the owner's password.
"""
from __future__ import annotations

import argparse
import datetime
import http.client
import importlib.util
import os
import stat
import subprocess
import sys
import time
from collections.abc import Mapping
from pathlib import Path
from types import ModuleType
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[2]
STAGING_UP = ROOT / "scripts/dev/staging-up.sh"
STAND_LABEL = "metrilark.stand"
OPERATOR_PREFIX = "METRILARK_OPERATOR_"
OPERATOR_SECRETS = ("METRILARK_OPERATOR_CONTROL_PG_PASSWORD", "METRILARK_OPERATOR_JOURNAL_PG_PASSWORD",
                    "METRILARK_OPERATOR_JOURNAL_READER_PASSWORD", "METRILARK_OPERATOR_CLICKHOUSE_PASSWORD")
# The worker's first processing cycle after start may take a moment to serve reports.
OVERVIEW_TIMEOUT = 60.0
COMMAND_TIMEOUT = 600


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


# --- pure checks (offline-tested) ---------------------------------------------------

def operator_file_problems(path: Path, secrets_dir: Path, values: Mapping[str, str]) -> list[str]:
    problems = []
    if stat.S_IMODE(path.stat().st_mode) != 0o600:
        problems.append("operator-env: the file is not 0600")
    if path.resolve().parent == secrets_dir.resolve():
        problems.append("operator-env: the file is inside secrets/, which holds exactly the manifest")
    missing = [key for key in OPERATOR_SECRETS if len(values.get(key, "")) < 32]
    if missing:
        problems.append(f"operator-env: missing operator secrets {', '.join(missing)}")
    return problems


def operator_problems(role: str, listing: str, values: Mapping[str, str], operator_path: Path,
                      smoke: ModuleType) -> list[str]:
    """One `ps eww` line against operator.env. Messages never carry a value."""
    if role == "WEB" and smoke.NEXT_TITLE.fullmatch(listing.strip()):
        # Next hides its environment; stand_services_test checks web_env.
        return []
    problems = []
    if f"{smoke.VISIBLE_KEY[role]}=" not in listing:
        problems.append(f"{role}: environment not visible to ps, the check would be vacuous")
    if OPERATOR_PREFIX in listing:
        problems.append(f"{role}: a {OPERATOR_PREFIX}* name is in the process environment")
    # Names, ports and paths (metrilark_journal, the compose file) are shared
    # with the services by design; the secrets are what must never be there.
    problems += [f"{role}: the value of {key} is in the process environment"
                 for key in OPERATOR_SECRETS if values.get(key) and values[key] in listing]
    for key, value in smoke.SECRET_FILE.findall(listing):
        if Path(value).resolve() == operator_path.resolve():
            problems.append(f"{role}: {key} names operator.env")
    return problems


def persistence_problems(before: int, after: int) -> list[str]:
    if before < 1:
        return ["restart: no pageview before stop, the check would be vacuous"]
    if after < before:
        return [f"restart: {before} pageviews before stop, {after} after start; the stand lost data"]
    return []


# --- the live stand -------------------------------------------------------------------

def staging_up(command: str, state_dir: Path, env: Mapping[str, str] | None = None) -> str:
    result = subprocess.run([str(STAGING_UP), command, "--state-dir", str(state_dir)], env=env,
                            capture_output=True, text=True, timeout=COMMAND_TIMEOUT)
    if result.returncode:
        raise RuntimeError(f"staging-up.sh {command} failed ({result.returncode}):\n{result.stdout}{result.stderr}")
    if command != "operator-env":
        print(result.stdout, end="")
    return result.stdout


def pageviews(state_dir: Path) -> int:
    """getOverview pageviews of the demo project, as its owner through Caddy."""
    bootstrap = load("metrilark_stand_bootstrap", ROOT / "scripts/dev/stand_bootstrap.py")
    stand = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    smoke = load("metrilark_staging_smoke", ROOT / "scripts/ci/staging_smoke.py")
    services = stand.read_services(state_dir / "services.env")
    stack = smoke.read_env_file(state_dir / "live/stack.env")
    api = bootstrap.StandApi(processes, services["STAND_APP_HOST"], int(services["STAND_HTTPS_PORT"]))
    password = Path(stack["METRILARK_LIVE_DEMO_PASSWORD_FILE"]).read_text()
    api.call("POST", "/api/auth/login", 200, {"email": stack["METRILARK_LIVE_DEMO_EMAIL"], "password": password})
    today = datetime.datetime.now(datetime.timezone.utc).date()
    query = urlencode({"environment": "production", "from": (today - datetime.timedelta(days=1)).isoformat(),
                       "to": today.isoformat()})
    path = (f"/api/v1/orgs/{stack['METRILARK_LIVE_DEMO_ORG_ID']}/projects/"
            f"{stack['METRILARK_LIVE_DEMO_PROJECT_ID']}/reports/overview?{query}")
    deadline = time.monotonic() + OVERVIEW_TIMEOUT
    while True:
        try:
            overview = api.call("GET", path, 200)
            break
        except RuntimeError:
            if time.monotonic() > deadline:
                raise
            time.sleep(2)
    metrics = overview["data"]["metrics"]
    value = next((metric.get("value") for metric in metrics if metric.get("key") == "pageviews"), None)
    return int(value or 0)


def stopped_problems(state_dir: Path, stack: Mapping[str, str], stand_id: str) -> list[str]:
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    smoke = load("metrilark_staging_smoke", ROOT / "scripts/ci/staging_smoke.py")
    problems = []
    for key in stack:
        match = smoke.PID_KEY.fullmatch(key)
        if match and processes.is_ours(*processes.recorded_process(stack, match[1])):
            problems.append(f"stop: {match[1]} still runs")
    running = subprocess.run(["docker", "ps", "-q", "--filter", f"label={STAND_LABEL}={stand_id}"],
                             capture_output=True, text=True, check=True, timeout=60).stdout.split()
    if running:
        problems.append(f"stop: {len(running)} stand containers still run")
    if not (state_dir / ".stopped").exists():
        problems.append("stop: the stand is not marked stopped")
    return problems


def restart(state_dir: Path) -> list[str]:
    stand = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
    operator = load("metrilark_stand_operator", ROOT / "scripts/dev/stand_operator.py")
    smoke = load("metrilark_staging_smoke", ROOT / "scripts/ci/staging_smoke.py")
    services = stand.read_services(state_dir / "services.env")
    before = pageviews(state_dir)
    print(f"staging-smoke: {before} pageviews of the demo project before stop")
    operator_path = Path(staging_up("operator-env", state_dir).strip())
    values = operator.parse(operator_path.read_text())
    problems = operator_file_problems(operator_path, Path(services["STAND_SECRETS_DIR"]), values)
    stack = smoke.read_env_file(state_dir / "live/stack.env")
    staging_up("stop", state_dir)
    problems += stopped_problems(state_dir, stack, services["STAND_ID"])
    if problems:
        return problems
    # As an operator shell that sourced operator.env and runs start.
    staging_up("start", state_dir, env={**os.environ, **values})
    services = stand.read_services(state_dir / "services.env")
    problems += smoke.check_readiness(services)
    listings = smoke.process_listings(smoke.read_env_file(state_dir / "live/stack.env"), services)
    problems += [problem for role, listing in listings.items()
                 for problem in operator_problems(role, listing, values, operator_path, smoke)]
    print(f"staging-smoke: operator-env searched in {len(listings)} processes started from an environment "
          "holding it")
    after = pageviews(state_dir)
    print(f"staging-smoke: {after} pageviews of the demo project after start")
    return problems + persistence_problems(before, after)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        problems = restart(args.state_dir.resolve())
    except (OSError, RuntimeError, KeyError, ValueError, TypeError, http.client.HTTPException,
            subprocess.SubprocessError) as error:
        print(f"staging-smoke: {error}", file=sys.stderr)
        return 1
    for problem in problems:
        print(f"staging-smoke: FAIL {problem}", file=sys.stderr)
    if problems:
        return 1
    print("staging-smoke: phase 3 PASS (stop/start keeps the demo pageviews, operator-env in no process)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
