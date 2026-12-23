"""Break-glass lever of the local staging stand (4-10 F-2): the operator's
`metrilark deletion run --now --skip-grace` on the stand's own build, so the
stage 4 gate can fence a requested deletion without waiting out its window.

    python3 -I scripts/dev/live_stack.py deletion-run --state-dir <stand>/live \
        --project prj_... | --organization org_... --request-ref gate-4-10

The stand keeps no password for `cp_operator_cli`. For this one child process
the lever does what `stand_secrets.py probe` does at start-up: it gives the
role a fresh random password that PostgreSQL itself forgets after
`PASSWORD_LIFETIME` (only the SCRAM verifier goes into the container, on
psql's stdin), hands the password to the CLI as a 0600 file in a private
temporary directory outside the state dir (`METRILARK__OPERATOR_DB__PASSWORD_FILE`),
then removes the file and the password, also when the CLI fails. The
password is never in an argument list, on stdout or stderr, or in a log.

It refuses a stand it cannot prove local: the state must name the
staging-local services file, the control-plane container must be that
compose project's own (by name, and by `docker inspect`: its compose label,
and 5432 published only on 127.0.0.1 at the services file's port), and the
operator connects to 127.0.0.1 only. Docker runs with `--context default`
and without an inherited DOCKER_HOST, DOCKER_CONTEXT or DOCKER_CONFIG.

A `kill -9` skips the cleanup: the role keeps its password until
PostgreSQL drops it (at most `PASSWORD_LIFETIME`), and later runs refuse with
"already set" until the stand's superuser clears it (docs/reviews/stage-4-gate.md,
runbook). Output scrubbing removes the exact password string only.
"""
from __future__ import annotations

import json
import os
import re
import secrets
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Mapping

DATABASE = "metrilark"
PASSWORD_LIFETIME = "2 minutes"
CLI_TIMEOUT_SECONDS = 90
SQL_TIMEOUT_SECONDS = 30
CROCKFORD = "0123456789abcdefghjkmnpqrstvwxyz"
TARGET = re.compile(r"(prj|org)_[0-7][0-9a-hjkmnp-tv-z]{25}")
REQUEST_REF = re.compile(r"[A-Za-z0-9._:-]{1,64}")
PROJECT_NAME = re.compile(r"metrilark-stand-[0-9a-f]{12}")
PORT = re.compile(r"[0-9]{2,5}")
FENCED = re.compile(r"deletion fenced: registry_seq=[0-9]+")
# Refuse to replace a password someone else set; PostgreSQL drops this one by itself.
GRANT_SQL = """BEGIN;
SET LOCAL log_statement = 'none';
SET LOCAL log_min_error_statement = 'panic';
SET LOCAL log_min_duration_statement = -1;
DO $$ BEGIN
 IF EXISTS (SELECT FROM pg_authid WHERE rolname='cp_operator_cli' AND rolpassword IS NOT NULL)
 THEN RAISE EXCEPTION 'operator already configured'; END IF;
 EXECUTE format('ALTER ROLE cp_operator_cli PASSWORD %L VALID UNTIL %L', '{verifier}', now() + interval '{lifetime}');
END $$;
COMMIT;
"""
REVOKE_SQL = "ALTER ROLE cp_operator_cli PASSWORD NULL VALID UNTIL 'infinity';\n"
# The local daemon only: an inherited DOCKER_HOST, context or config could point docker elsewhere.
DOCKER = ("docker", "--context", "default")
DOCKER_REDIRECTS = frozenset({"DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"})
INSPECT_FORMAT = "[{{json .Config.Labels}},{{json .NetworkSettings.Ports}}]"

SqlRunner = Callable[[list[str], str], int]
CliRunner = Callable[[list[str], Mapping[str, str]], subprocess.CompletedProcess[str]]


@dataclass(frozen=True)
class LocalStand:
    project: str
    container: str
    port: str
    cli: Path


def target_uuid(value: str) -> str:
    """The canonical UUID of a prj_/org_ TypeID (the CLI takes the UUID)."""
    if not TARGET.fullmatch(value):
        raise RuntimeError(f"not a project or organization id: {value!r}")
    number = 0
    for character in value.split("_", 1)[1]:
        number = number * 32 + CROCKFORD.index(character)
    hexed = f"{number:032x}"
    return f"{hexed[:8]}-{hexed[8:12]}-{hexed[12:16]}-{hexed[16:20]}-{hexed[20:]}"


def local_stand(state: Mapping[str, str], services: Mapping[str, str], state_dir: Path) -> LocalStand:
    """The stand this state dir belongs to, or a refusal."""
    services_file = state.get("METRILARK_LIVE_SERVICES_FILE", "")
    if not services_file:
        raise RuntimeError("deletion-run needs the staging-local stand of scripts/dev/staging-up.sh")
    if Path(services_file).resolve().parent != state_dir.resolve().parent:
        raise RuntimeError("the services file is not this stand's own")
    project = services.get("STAND_PROJECT", "")
    if not PROJECT_NAME.fullmatch(project):
        raise RuntimeError(f"not a stand compose project: {project!r}")
    container = state.get("METRILARK_LIVE_PG_CONTAINER", "")
    if container != f"{project}-control-pg-1":
        raise RuntimeError("the control-plane container is not the stand's own")
    port = services.get("STAND_CONTROL_PG_PORT", "")
    if not PORT.fullmatch(port):
        raise RuntimeError("no loopback port of the stand's control plane")
    cli = Path(services.get("STAND_BIN_DIR", "")) / "metrilark"
    if not os.access(cli, os.X_OK):
        raise RuntimeError(f"no stand build of the CLI at {cli}; run staging-up.sh without --no-build")
    return LocalStand(project, container, port, cli)


def docker_env(inherited: Mapping[str, str]) -> dict[str, str]:
    """No inherited endpoint, context or config may point docker at another daemon."""
    return {key: value for key, value in inherited.items() if key not in DOCKER_REDIRECTS}


def psql_argv(container: str) -> list[str]:
    return [*DOCKER, "exec", "-i", container, "psql", "-X", "-q", "-At", "-v", "ON_ERROR_STOP=1",
            "-U", "postgres", "-d", DATABASE]


def inspect_argv(container: str) -> list[str]:
    return [*DOCKER, "inspect", "--format", INSPECT_FORMAT, container]


def run_sql(argv: list[str], sql: str) -> int:
    return subprocess.run(argv, input=sql, capture_output=True, text=True, timeout=SQL_TIMEOUT_SECONDS,
                          env=docker_env(os.environ)).returncode


def run_inspect(argv: list[str]) -> str:
    result = subprocess.run(argv, capture_output=True, text=True, timeout=SQL_TIMEOUT_SECONDS,
                            env=docker_env(os.environ))
    if result.returncode:
        raise RuntimeError("docker inspect of the stand's control-plane container failed")
    return result.stdout


def require_stand_container(stand: LocalStand, inspect: Callable[[list[str]], str]) -> None:
    """The container must belong to the stand's compose project and publish 5432 on the stand's loopback port only."""
    try:
        labels, ports = json.loads(inspect(inspect_argv(stand.container)))
    except (ValueError, TypeError) as error:
        raise RuntimeError("unreadable docker inspect of the control-plane container") from error
    if not isinstance(labels, dict) or labels.get("com.docker.compose.project") != stand.project:
        raise RuntimeError("the control-plane container is not in the stand's compose project")
    bindings = ports.get("5432/tcp") if isinstance(ports, dict) else None
    if not bindings or any(binding != {"HostIp": "127.0.0.1", "HostPort": stand.port} for binding in bindings):
        raise RuntimeError("the control-plane container does not publish 5432 on the stand's loopback port only")


def run_cli(argv: list[str], env: Mapping[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, env=dict(env), capture_output=True, text=True, timeout=CLI_TIMEOUT_SECONDS)


def child_env(inherited: Mapping[str, str], stand: LocalStand, password_file: Path) -> dict[str, str]:
    env = {key: value for key, value in inherited.items() if not key.startswith(("METRILARK__", "METRILARK_OPERATOR_"))}
    env.update(METRILARK__OPERATOR_DB__HOST="127.0.0.1", METRILARK__OPERATOR_DB__PORT=stand.port,
               METRILARK__OPERATOR_DB__DATABASE=DATABASE, METRILARK__OPERATOR_DB__PASSWORD_FILE=str(password_file))
    return env


def scrub(text: str, secret: str) -> str:
    return text.replace(secret, "[redacted]")


def deletion_run(stand: LocalStand, target: str, request_ref: str, inherited: Mapping[str, str],
                 verifier: Callable[[str], str], sql: SqlRunner = run_sql, cli: CliRunner = run_cli,
                 inspect: Callable[[list[str]], str] = run_inspect) -> str:
    """Fences `target` through the stand's CLI; returns the CLI's summary line."""
    kind = "--project" if target.startswith("prj_") else "--organization"
    identifier = target_uuid(target)
    if not REQUEST_REF.fullmatch(request_ref):
        raise RuntimeError("--request-ref must be 1..64 of [A-Za-z0-9._:-]")
    require_stand_container(stand, inspect)
    password = secrets.token_hex(32)
    if sql(psql_argv(stand.container), GRANT_SQL.format(verifier=verifier(password), lifetime=PASSWORD_LIFETIME)):
        raise RuntimeError("could not give cp_operator_cli a password (already set, or the container refused)")
    private = Path(tempfile.mkdtemp(prefix="metrilark-breakglass-"))
    try:
        password_file = private / "operator"
        descriptor = os.open(password_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "w") as sink:
            sink.write(password)
        result = cli([str(stand.cli), "deletion", "run", "--now", "--skip-grace", kind, identifier,
                      "--request-ref", request_ref], child_env(inherited, stand, password_file))
    finally:
        shutil.rmtree(private, ignore_errors=True)
        revoked = sql(psql_argv(stand.container), REVOKE_SQL) == 0
    if not revoked:
        raise RuntimeError("cp_operator_cli kept its password: it expires by itself within "
                           f"{PASSWORD_LIFETIME}; check the stand")
    out, err = scrub(result.stdout, password).strip(), scrub(result.stderr, password).strip()
    fenced = [line for line in out.splitlines() if FENCED.fullmatch(line)]
    if result.returncode or len(fenced) != 1:
        # The CLI prints a static code on stderr (crates/cli/src/lifecycle.rs).
        raise RuntimeError(f"metrilark deletion run failed: {err.splitlines()[-1] if err else 'no summary'}")
    return fenced[0]
