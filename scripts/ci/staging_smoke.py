#!/usr/bin/env python3
"""Step staging-smoke of the local staging stand (ticket 4-14): phase 1.

    python3 -I scripts/ci/staging_smoke.py --state-dir <staging-up.sh state>

Phase 1 (4-14 S1): /readyz is 200 on the ops port of api, ingest, worker
and salt-rotator, and on the fake-provider's listener (S7); through the stand's Caddy GET app./api/session is 401 and
OPTIONS ingest./v1/events is 204; then the test
`staging_local_services_have_no_clickhouse_admin_password` (finding B2-5):

  (a) the environment of every host process (`ps eww`) holds no inline
      secret and nowhere the admin password; a known key must be visible,
      so an empty listing cannot pass. Next alone hides its environment
      behind its renamed title; its env builder is tested offline;
  (b) no `*_FILE` of a process points at secrets/clickhouse-admin, and no
      file it names has the admin password as its content;
  (c) `docker inspect` of every stand container but clickhouse lacks the
      admin password, and the same search finds it in clickhouse: the
      positive control that the search works.

Then the stand's artifact and environment (4-14 S4), from the same `ps eww`
listings and each process's log:

  - api, ingest, worker and salt-rotator run with METRILARK__ENV=staging-local
    and their logs carry the `fake-providers` build marker; no log of the
    stand carries the `test-hooks` marker;
  - only the fake-provider process has METRILARK__FAKE_PROVIDER__* settings,
    and it has no other METRILARK__ setting but the signing key file;
  - the worker logged the WARN journal_maint_forward_only_temporary: its
    forward_only is the stand's temporary allowance until its worker runs
    in the slot containers (4-14, after 4-07 S19b), and it must never be
    silent.

The environment is read from the process, not the log: the log allowlist
has no environment field, and the process environment is what it ran with.

Last, the worker's ledger task: from the worker's start until at least
LEDGER_WINDOW seconds into this phase its log holds no `ledger_cycle_failed`
(the stand bootstraps the control plane's ledger cursor before the worker
starts, so a failed cycle is a defect, not a warm-up).

The password is read from the stand's secret file and never printed.

Then the journal (4-14 S6): pg_stat_replication on the primary has exactly
one walsender, the standby `journal_standby`, streaming with sync_state
`sync`; on a `--journal full` stand both journal-guard containers (primary
and standby node) are healthy, and a light stand has none. After that, one
event through the stand's Caddy to ingest with the demo PublicId gets 202
and its one result `accepted`: a synchronous commit went through the
replica the guards watch.

Then the mail path of decision D-3: the demo owner's registration letter
reached Mailpit over an SMTP session authenticated with the stand's
smtp-username (Mailpit records the login of the session), so the API sends
AUTH without STARTTLS to the loopback relay. The login is never printed.
Phase 2 (4-14 S2) is the Playwright spec
frontend/e2e-live/staging-smoke.live.spec.ts, run by the step after this:
the demo site's event through Caddy, ingest, journal, worker and ClickHouse
into getOverview of the demo project.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import re
import shlex
import ssl
import subprocess
import sys
import time
import uuid
from collections.abc import Iterable
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
STAND_LABEL = "metrilark.stand"
READY_PORTS = {"fake-provider": "FAKE_PROVIDER", "api": "API_OPS", "ingest": "INGEST_OPS", "worker": "WORKER_OPS",
               "salt-rotator": "SALT_ROTATOR_OPS"}
# Every host process of the stand and a key its environment must show.
VISIBLE_KEY = {"API": "METRILARK__ENV", "INGEST": "METRILARK__ENV", "INGEST_B": "METRILARK__ENV",
               "WORKER": "METRILARK__ENV",
               "SALT_ROTATOR": "METRILARK__ENV", "WEB": "NODE_ENV",
               "FAKE_PROVIDER": "METRILARK__FAKE_PROVIDER__LISTEN"}
# The services of the stand's artifact: staging-local, built with fake providers.
SERVICE_ROLES = ("API", "INGEST", "WORKER", "SALT_ROTATOR")
# The second ingest replica of `staging-up.sh up --ingest-replicas 2`.
REPLICA_ROLE = "INGEST_B"
STAND_ENV = "staging-local"
FAKE_MARKER = "MLK_FAKE_PROVIDERS_BUILD"
TEST_HOOKS_MARKER = "MLK_TEST_HOOKS_BUILD"
FAKE_PROVIDER_PREFIX = "METRILARK__FAKE_PROVIDER__"
# All the fake-provider may see of METRILARK__ (crates/testkit/src/fake_provider/config.rs).
FAKE_PROVIDER_KEYS = frozenset({"METRILARK__FAKE_PROVIDER__LISTEN", "METRILARK__FAKE_PROVIDER__WEBHOOK_URL",
                                "METRILARK__BILLING__FAKE__SIGNING_KEY__FILE"})
SETTING = re.compile(r"(?:^|\s)(METRILARK__[A-Z0-9_]+)=(\S*)")
FORWARD_ONLY_TEMPORARY = "journal_maint_forward_only_temporary"
INLINE_SECRET = re.compile(r"(?:^|\s)(METRILARK__[A-Z0-9_]*(?:PASSWORD|__VALUE))=")
SECRET_FILE = re.compile(r"(?:^|\s)(METRILARK__[A-Z0-9_]*(?:_FILE|__FILE))=(\S+)")
PID_KEY = re.compile(r"METRILARK_LIVE_([A-Z_]+)_PID")
NEXT_TITLE = re.compile(r"next-server \(v[0-9.]+\)")
# Five periods of the worker's 2 s ledger loop.
LEDGER_WINDOW = 10.0
LEDGER_FAILURE = "ledger_cycle_failed"
# The full journal's guards (docker-compose.dev.yml) and its one synchronous standby.
GUARDS = ("journal-guard", "journal-guard-standby")
STANDBY_NAME = "journal_standby"
REPLICATION = ("SELECT application_name, state, sync_state FROM pg_stat_replication "
               "ORDER BY application_name")
# A fresh ingest answers 503 (budget_snapshot_missing) until a budget snapshot
# covers the request; only a 503 is asked again, within this window.
INGEST_WAIT_SECONDS = 60
INGEST_RETRY_SECONDS = 2


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def read_env_file(path: Path) -> dict[str, str]:
    values = {}
    for line in path.read_text().splitlines():
        key, _, raw = line.partition("=")
        tokens = shlex.split(raw)
        if len(tokens) != 1:
            raise RuntimeError(f"{path}: invalid line for {key}")
        values[key] = tokens[0]
    return values


# --- B2-5 checks (pure, offline-tested) -----------------------------------------

def process_problems(role: str, listing: str, admin: str, admin_path: Path) -> list[str]:
    """(a) and (b) for one `ps eww` line. Messages never contain the password."""
    problems = []
    if role == "WEB" and NEXT_TITLE.fullmatch(listing.strip()):
        # Next rewrites its process title over argv and environ, so ps shows
        # neither; stand_services_test checks web_env, which builds it.
        return []
    if f"{VISIBLE_KEY[role]}=" not in listing:
        problems.append(f"{role}: environment not visible to ps, the check would be vacuous")
    if admin in listing:
        problems.append(f"{role}: the ClickHouse admin password is in the process environment")
    problems += [f"{role}: inline secret {key}; secrets reach services only as files"
                 for key in INLINE_SECRET.findall(listing)]
    for key, value in SECRET_FILE.findall(listing):
        path = Path(value)
        try:
            if path.resolve() == admin_path.resolve():
                problems.append(f"{role}: {key} names the ClickHouse admin secret")
            elif path.read_bytes() == admin.encode():
                problems.append(f"{role}: {key} names a file holding the ClickHouse admin password")
        except OSError as error:
            problems.append(f"{role}: {key} is not readable: {error.strerror}")
    return problems


def container_problems(inspected: Iterable[tuple[str, str]], admin: str) -> list[str]:
    """(c): `inspected` is (compose service, `docker inspect` JSON) per container."""
    problems, services = [], set()
    for service, document in inspected:
        services.add(service)
        found = admin in document
        if service == "clickhouse" and not found:
            problems.append("control: the admin password was not found in clickhouse; the search is broken")
        elif service != "clickhouse" and found:
            problems.append(f"{service}: the ClickHouse admin password is in its container configuration")
    if "clickhouse" not in services:
        problems.append("control: no clickhouse container to search")
    return problems


def smtp_auth_problems(messages: Iterable[dict[str, object]], recipient: str, username: str) -> list[str]:
    """D-3: every letter to `recipient` came in a session logged in as
    `username`. No letter at all proves nothing. Messages never contain the login."""
    letters = [message for message in messages
               if any(isinstance(item, dict) and str(item.get("Address", "")).lower() == recipient.lower()
                      for item in message.get("To") or [])]
    if not letters:
        return ["mail: no letter to the demo owner in Mailpit, the SMTP AUTH check would be vacuous"]
    anonymous = sum(1 for message in letters if message.get("Username") != username)
    if anonymous:
        return [f"mail: {anonymous} of {len(letters)} letters to the demo owner came without the stand's "
                "SMTP login; the API does not send AUTH"]
    return []


def settings_of(listing: str) -> dict[str, str]:
    return dict(SETTING.findall(listing))


def service_roles(present: Iterable[str]) -> tuple[str, ...]:
    """The stand's service roles, with the second ingest replica if it runs."""
    return SERVICE_ROLES + ((REPLICA_ROLE,) if REPLICA_ROLE in present else ())


def environment_problems(listings: dict[str, str]) -> list[str]:
    """`listings` is role -> `ps eww` line. The stand's services run as
    staging-local; FAKE_PROVIDER__ settings reach the fake alone, and the
    fake nothing else."""
    problems = []
    for role in service_roles(listings):
        env = settings_of(listings.get(role, "")).get("METRILARK__ENV")
        if env != STAND_ENV:
            problems.append(f"{role}: METRILARK__ENV is {env or 'unset'}, expected {STAND_ENV}")
    for role, listing in listings.items():
        settings = settings_of(listing)
        if role == "FAKE_PROVIDER":
            if not settings:
                problems.append("FAKE_PROVIDER: no METRILARK__ setting visible, the check would be vacuous")
            foreign = sorted(set(settings) - FAKE_PROVIDER_KEYS)
            if foreign:
                problems.append(f"FAKE_PROVIDER: settings of other processes: {', '.join(foreign)}")
        else:
            leaked = sorted(key for key in settings if key.startswith(FAKE_PROVIDER_PREFIX))
            if leaked:
                problems.append(f"{role}: the fake-provider's settings: {', '.join(leaked)}")
    if "FAKE_PROVIDER" not in listings:
        problems.append("FAKE_PROVIDER: no fake-provider process on the stand")
    return problems


def build_marker_problems(logs: dict[str, str]) -> list[str]:
    """`logs` is role -> log text. Each service announces the fake-providers
    build; no process of the stand is a test-hooks build."""
    problems = []
    for role in service_roles(logs):
        log = logs.get(role, "")
        if not log.strip():
            problems.append(f"{role}: empty log, the build marker check would be vacuous")
        elif FAKE_MARKER not in log:
            problems.append(f"{role}: no `fake-providers` build marker in its log; not the stand's artifact")
    problems += [f"{role}: the `test-hooks` build marker is in its log" for role, log in logs.items()
                 if TEST_HOOKS_MARKER in log]
    return problems


def forward_only_warning_problems(worker_log: str) -> list[str]:
    """The worker said at WARN that forward_only is the stand's temporary allowance."""
    for line in worker_log.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        nested = event.get("fields")
        code = event.get("code") or (nested.get("code") if isinstance(nested, dict) else None)
        if code == FORWARD_ONLY_TEMPORARY and event.get("level") == "WARN":
            return []
    return [f"worker: no WARN {FORWARD_ONLY_TEMPORARY}; forward_only on the stand must be announced"]


def ledger_problems(worker_log: str) -> list[str]:
    """An empty log proves nothing; every failed ledger cycle is one line."""
    if not worker_log.strip():
        return ["worker: empty log, the ledger check would be vacuous"]
    failures = worker_log.count(LEDGER_FAILURE)
    if failures:
        return [f"worker: {failures} {LEDGER_FAILURE} lines; the ledger task does not account usage"]
    return []


# --- the live stand -----------------------------------------------------------------

def request(port: int, host: str, method: str, path: str, headers: dict[str, str] | None = None) -> int:
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stand is loopback-only.
    connection = processes.LoopbackTLS(host, port, timeout=10, context=context)
    try:
        connection.request(method, path, headers=headers or {})
        response = connection.getresponse()
        response.read()
        return response.status
    finally:
        connection.close()


def ready_ports(services: dict[str, str]) -> dict[str, str]:
    """name -> services.env port key of every /readyz on this stand."""
    replica = {"ingest-b": "INGEST_B_OPS"} if services.get("STAND_INGEST_REPLICAS") == "2" else {}
    return {**READY_PORTS, **replica}


def check_readiness(services: dict[str, str]) -> list[str]:
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    problems = []
    for name, key in ready_ports(services).items():
        status = processes.http_status(int(services[f"STAND_{key}_PORT"]), "/readyz")
        print(f"staging-smoke: {name} /readyz -> {status}")
        if status != 200:
            problems.append(f"{name}: /readyz {status}")
    https = int(services["STAND_HTTPS_PORT"])
    session = request(https, services["STAND_APP_HOST"], "GET", "/api/session")
    preflight = request(https, services["STAND_INGEST_HOST"], "OPTIONS", "/v1/events",
                        {"Origin": "https://demo.metrilark.localhost", "Access-Control-Request-Method": "POST"})
    print(f"staging-smoke: Caddy GET app./api/session -> {session}, OPTIONS ingest./v1/events -> {preflight}")
    if session != 401:
        problems.append(f"Caddy -> api: /api/session {session}, expected 401")
    if preflight != 204:
        problems.append(f"Caddy -> ingest: OPTIONS /v1/events {preflight}, expected 204")
    return problems


def expected_roles(services: dict[str, str]) -> set[str]:
    replica = {REPLICA_ROLE} if services.get("STAND_INGEST_REPLICAS") == "2" else set()
    return set(VISIBLE_KEY) - {REPLICA_ROLE} | replica


def host_processes(stack: dict[str, str], expected: set[str]) -> list[tuple[str, int]]:
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    found = []
    for key in stack:
        match = PID_KEY.fullmatch(key)
        if match:
            role = match[1]
            pid, marker, started = processes.recorded_process(stack, role)
            if not processes.is_ours(pid, marker, started):
                raise RuntimeError(f"{role} (pid {pid}) is not running")
            found.append((role, pid))
    missing = expected - {role for role, _ in found}
    if missing:
        raise RuntimeError(f"stand processes missing from stack.env: {sorted(missing)}")
    return found


def stand_containers(stand_id: str) -> list[tuple[str, str]]:
    ids = subprocess.run(["docker", "ps", "-q", "--filter", f"label={STAND_LABEL}={stand_id}"],
                         capture_output=True, text=True, check=True, timeout=60).stdout.split()
    inspected = []
    for container in ids:
        document = subprocess.run(["docker", "inspect", container], capture_output=True, text=True,
                                  check=True, timeout=60).stdout
        service = subprocess.run(["docker", "inspect", "--format",
                                  '{{index .Config.Labels "com.docker.compose.service"}}', container],
                                 capture_output=True, text=True, check=True, timeout=60).stdout.strip()
        inspected.append((service, document))
    return inspected


def process_listings(stack: dict[str, str], services: dict[str, str]) -> dict[str, str]:
    """role -> `ps eww` line (command and environment) of each stand process."""
    return {role: subprocess.run(["ps", "eww", "-p", str(pid), "-o", "command="], capture_output=True,
                                 text=True, check=True, timeout=30).stdout
            for role, pid in host_processes(stack, expected_roles(services))}


def staging_local_services_have_no_clickhouse_admin_password(services: dict[str, str],
                                                             listings: dict[str, str]) -> list[str]:
    admin_path = Path(services["STAND_SECRETS_DIR"]) / "clickhouse-admin"
    admin = admin_path.read_text()
    if len(admin) < 32:
        return ["the stand's ClickHouse admin secret is missing or short"]
    problems = [problem for role, listing in listings.items()
                for problem in process_problems(role, listing, admin, admin_path)]
    containers = stand_containers(services["STAND_ID"])
    problems += container_problems(containers, admin)
    print(f"staging-smoke: B2-5 searched {len(listings)} host processes and {len(containers)} containers "
          "(clickhouse is the positive control)")
    return problems


def check_stand_artifact(state_dir: Path, listings: dict[str, str]) -> list[str]:
    logs_dir = state_dir / "live/logs"
    logs = {role: (logs_dir / f"{role.lower().replace('_', '-')}.log").read_text(errors="replace")
            for role in listings if role != "WEB"}
    problems = environment_problems(listings)
    problems += build_marker_problems(logs)
    problems += forward_only_warning_problems(logs.get("WORKER", ""))
    print(f"staging-smoke: {STAND_ENV} environment, build markers and the forward_only warning checked "
          f"for {len(logs)} processes")
    return problems


def registration_letter_used_smtp_auth(services: dict[str, str], stack: dict[str, str]) -> list[str]:
    username = (Path(services["STAND_SECRETS_DIR"]) / "smtp-username").read_text()
    if not username:
        return ["the stand's smtp-username secret is empty"]
    mailpit = load("metrilark_mailpit_pages", ROOT / "scripts/ci/mailpit_pages.py")
    found = mailpit.messages(f"http://127.0.0.1:{services['STAND_MAILPIT_PORT']}")
    problems = smtp_auth_problems(found, stack["METRILARK_LIVE_DEMO_EMAIL"], username)
    print(f"staging-smoke: SMTP AUTH checked on the demo owner's letters ({len(found)} letters in Mailpit)")
    return problems


def replication_problems(rows: str) -> list[str]:
    """`application_name|state|sync_state` lines of pg_stat_replication on the primary."""
    expected = f"{STANDBY_NAME}|streaming|sync"
    lines = [line for line in rows.splitlines() if line]
    if lines != [expected]:
        return [f"journal replication is {lines or 'empty'}, expected exactly [{expected!r}]"]
    return []


def guard_problems(journal: str, health: dict[str, str]) -> list[str]:
    """service -> health of the stand's guard containers, by journal mode."""
    if journal != "full":
        return [f"the {journal} journal runs guards: {sorted(health)}"] if health else []
    return [f"{guard}: {health.get(guard, 'no container')}, expected healthy"
            for guard in GUARDS if health.get(guard) != "healthy"]


def ingest_problems(status: int, body: bytes, event_id: str) -> list[str]:
    if status != 202:
        return [f"ingest answered {status} to one event, expected 202"]
    try:
        rows = json.loads(body).get("results")
    except (ValueError, AttributeError):
        return ["ingest's 202 body is not the results object"]
    if not (isinstance(rows, list) and len(rows) == 1 and isinstance(rows[0], dict)
            and rows[0].get("event_id") == event_id and rows[0].get("status") == "accepted"):
        return [f"ingest's 202 results are {rows!r}, expected one accepted {event_id}"]
    return []


def journal_query(services: dict[str, str], stand: ModuleType, sql: str) -> str:
    command = [*stand.compose_command(services), "exec", "-T", "journal-pg", "psql", "-X", "-q", "-At",
               "-U", stand.JOURNAL_SUPERUSER, "-d", stand.JOURNAL_DATABASE, "-c", sql]
    return subprocess.run(command, capture_output=True, text=True, check=True, timeout=60).stdout


def guard_health(services: dict[str, str]) -> dict[str, str]:
    """service -> health status of every guard container of this stand."""
    health = {}
    for guard in GUARDS:
        ids = subprocess.run(["docker", "ps", "-aq", "--filter", f"label={STAND_LABEL}={services['STAND_ID']}",
                              "--filter", f"label=com.docker.compose.service={guard}"],
                             capture_output=True, text=True, check=True, timeout=60).stdout.split()
        for container in ids:
            health[guard] = subprocess.run(
                ["docker", "inspect", "--format", "{{if .State.Health}}{{.State.Health.Status}}{{else}}"
                 "{{.State.Status}}{{end}}", container],
                capture_output=True, text=True, check=True, timeout=60).stdout.strip()
    return health


def post_event(services: dict[str, str], public_id: str, body: bytes) -> tuple[int, bytes]:
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stand is loopback-only.
    connection = processes.LoopbackTLS(services["STAND_INGEST_HOST"], int(services["STAND_HTTPS_PORT"]),
                                       timeout=30, context=context)
    try:
        connection.request("POST", "/v1/events", body=body,
                           headers={"Content-Type": "application/json", "X-Metrilark-Project": public_id})
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def check_journal(services: dict[str, str], stack: dict[str, str], stand: ModuleType) -> list[str]:
    journal = stand.journal_mode(services)
    problems = replication_problems(journal_query(services, stand, REPLICATION))
    health = guard_health(services)
    problems += guard_problems(journal, health)
    print(f"staging-smoke: {journal} journal: synchronous standby checked, guards {health or 'none'}")
    if problems:
        return problems
    event_id = f"staging-smoke-{uuid.uuid4().hex}"
    deadline = time.monotonic() + INGEST_WAIT_SECONDS
    attempts = 0
    while True:
        # A 503 wrote nothing: the same event_id again, with a fresh occurred_at.
        body = json.dumps({"schema_version": 1, "event_id": event_id, "name": "staging_smoke",
                           "occurred_at": datetime.now(timezone.utc).isoformat(timespec="milliseconds")}).encode()
        status, answer = post_event(services, stack["METRILARK_LIVE_DEMO_PUBLIC_ID"], body)
        attempts += 1
        if status != 503 or time.monotonic() >= deadline:
            break
        time.sleep(INGEST_RETRY_SECONDS)
    print(f"staging-smoke: one event through Caddy to ingest -> {status} after {attempts} attempt(s)")
    problems = ingest_problems(status, answer, event_id)
    return [f"{problem}: {answer[:200]!r}" for problem in problems] if status != 202 else problems


def check_ledger(state_dir: Path, started: float) -> list[str]:
    remaining = LEDGER_WINDOW - (time.monotonic() - started)
    if remaining > 0:
        time.sleep(remaining)
    problems = ledger_problems((state_dir / "live/logs/worker.log").read_text(errors="replace"))
    print(f"staging-smoke: worker ledger log checked over at least {LEDGER_WINDOW:.0f}s of this phase")
    return problems


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    started = time.monotonic()
    stand = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
    try:
        services = stand.read_services(args.state_dir / "services.env")
        stack = read_env_file(args.state_dir / "live/stack.env")
        problems = check_readiness(services)
        listings = process_listings(stack, services)
        problems += staging_local_services_have_no_clickhouse_admin_password(services, listings)
        problems += check_stand_artifact(args.state_dir, listings)
        problems += registration_letter_used_smtp_auth(services, stack)
        problems += check_journal(services, stack, stand)
        problems += check_ledger(args.state_dir, started)
    except (OSError, RuntimeError, KeyError, AssertionError, http.client.HTTPException,
            subprocess.SubprocessError) as error:
        print(f"staging-smoke: {error}", file=sys.stderr)
        return 1
    for problem in problems:
        print(f"staging-smoke: FAIL {problem}", file=sys.stderr)
    if problems:
        return 1
    print("staging-smoke: phase 1 PASS (readiness, Caddy, staging_local_services_have_no_clickhouse_admin_password, "
          f"{STAND_ENV} artifact, SMTP AUTH, synchronous journal and guards, ingest 202, no ledger_cycle_failed)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
