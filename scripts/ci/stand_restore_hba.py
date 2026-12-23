#!/usr/bin/env python3
"""Step restore-drill, HBA part (ticket 4-07 S3): restore_roles_refused_from_app_node.

    python3 -I scripts/ci/stand_restore_hba.py --state-dir <staging-up.sh state>

On a running local staging stand, pg_hba of control-pg admits cp_failover and
cp_restore only from the operator's address (deploy/local-staging/
control-pg-start.sh). Each probe logs in with a throwaway wrong password, so
the server's answer names the rule that matched without any real secret:

  1. from the network app-node (an application node's place): both restore
     roles are refused by pg_hba before the password;
  2. from the stand's default network (another container, not the operator):
     refused the same way;
  3. from the host through the published port (the operator): pg_hba matches
     the scram line, so the answer is a failed password, not a refusal;
  4. control: cp_api from app-node reaches the server and fails on the
     password, so the refusals of 1 come from the rule, not from the network.

Production's rule (the WireGuard address) is ticket 4-09. Nothing printed
carries a secret.
"""
from __future__ import annotations

import argparse
import importlib.util
import os
import secrets
import subprocess
import sys
from collections.abc import Mapping
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
RESTORE_ROLES = ("cp_failover", "cp_restore")
POSTGRES_IMAGE = ("postgres:18.6-bookworm"
                  "@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5")
DATABASE = "metrilark"
COMMAND_TIMEOUT = 120
REFUSED = "refused"
PASSWORD = "password"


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

def verdict(returncode: int, stderr: str) -> str:
    """Which pg_hba rule answered a login with a wrong password."""
    if returncode == 0:
        return "logged in"
    if "pg_hba.conf rejects connection" in stderr:
        return REFUSED
    if "password authentication failed" in stderr:
        return PASSWORD
    return "unexpected: " + (stderr.strip().splitlines() or ["no answer"])[-1][:200]


def problems_of(outcomes: Mapping[str, str], expected: Mapping[str, str]) -> list[str]:
    return [f"{probe}: expected {expected[probe]}, got {outcomes.get(probe, 'no probe')}"
            for probe in expected if outcomes.get(probe) != expected[probe]]


def expected_outcomes() -> dict[str, str]:
    expected = {}
    for role in RESTORE_ROLES:
        expected[f"{role} from app-node"] = REFUSED
        expected[f"{role} from the default network"] = REFUSED
        expected[f"{role} from the operator's host"] = PASSWORD
    expected["cp_api from app-node"] = PASSWORD
    return expected


# --- probes on the stand --------------------------------------------------------------

def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, timeout=COMMAND_TIMEOUT, **kwargs)


def container_probe(network: str, role: str, password: str) -> str:
    result = run(["docker", "run", "--rm", "--network", network, "--cpus", "0.5", "--memory", "128m",
                  "-e", f"PGPASSWORD={password}", "-e", "PGCONNECT_TIMEOUT=10",
                  POSTGRES_IMAGE, "psql", "-X", "-h", "control-pg", "-U", role, "-d", DATABASE,
                  "-Atc", "SELECT 1"])
    return verdict(result.returncode, result.stderr)


def host_probe(port: int, role: str, password: str) -> str:
    env = {**os.environ, "PGPASSWORD": password, "PGCONNECT_TIMEOUT": "10"}
    result = run(["psql", "-X", "-h", "127.0.0.1", "-p", str(port), "-U", role, "-d", DATABASE,
                  "-Atc", "SELECT 1"], env=env)
    return verdict(result.returncode, result.stderr)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    module = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
    services = module.read_services(args.state_dir.resolve() / "services.env")
    project = services["STAND_PROJECT"]
    published = run([*module.compose_command(services), "port", "control-pg", "5432"], cwd=ROOT)
    if published.returncode:
        print(f"restore-drill: control-pg port: {published.stderr.strip()[-300:]}", file=sys.stderr)
        return 1
    port = int(published.stdout.strip().rsplit(":", 1)[1])
    # A fresh value per run: no role on the stand has it, so no probe can log in.
    wrong = secrets.token_hex(16)
    outcomes = {}
    for role in RESTORE_ROLES:
        outcomes[f"{role} from app-node"] = container_probe(f"{project}_app-node", role, wrong)
        outcomes[f"{role} from the default network"] = container_probe(f"{project}_default", role, wrong)
        outcomes[f"{role} from the operator's host"] = host_probe(port, role, wrong)
    outcomes["cp_api from app-node"] = container_probe(f"{project}_app-node", "cp_api", wrong)
    problems = problems_of(outcomes, expected_outcomes())
    for problem in problems:
        print(f"restore-drill: {problem}", file=sys.stderr)
    print(f"restore-drill: restore_roles_refused_from_app_node {'failed' if problems else 'passed'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
