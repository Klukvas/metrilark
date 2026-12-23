#!/usr/bin/env python3
"""Live Metrilark stack for a manual Playwright `e2e:live` run of the dashboard.

    python3 -I live_stack.py up --repo <worktree> --frontend <worktree>/frontend
    python3 -I live_stack.py status --state-dir <printed directory>
    python3 -I live_stack.py down --state-dir <printed directory>
    python3 -I live_stack.py build --repo <worktree>
    python3 -I live_stack.py unpaid --state-dir <directory> --organization org_... [--days N]
    python3 -I live_stack.py registry-run --state-dir <directory>
    python3 -I live_stack.py registry-hold|registry-release --state-dir <directory> --project prj_... --key K
    python3 -I live_stack.py registry-hold|registry-release --state-dir <directory> --project prj_... | --organization org_...
    python3 -I live_stack.py export-expire --state-dir <directory> --export exp_...
    python3 -I live_stack.py export-pause|export-resume --state-dir <directory>

`up` starts detached containers (PostgreSQL, ClickHouse, Mailpit, Garage, Caddy)
and three host processes in their own sessions (the `fake-provider`, the Rust
API and the Next standalone server), then exits. The API is built with
`test-hooks,fake-providers` in its own target/live-fake (4-04 S15), so the
normal target/debug/api stays a build without them; `build` makes both
binaries and the CLI that migrates ClickHouse, for `up --no-build`. The fake's
signing key is generated per `up` into a 0600 file of the state directory and
reaches the two processes as a `__FILE` path, never as a value. The API calls
the fake on loopback; the browser opens its checkout page at
https://fake-provider.metrilark.localhost:<port> through the stack's Caddy
(deploy/local-staging/stand.Caddyfile), the one provider origin Next allows.

`unpaid` is the stand's lever for an organization without the right to
ingest (4-05 B3): a harness write as the PostgreSQL superuser, on either
profile, that moves a fresh trial into the past so its trial ended and
`unpaid_since` is N days ago, the way the subscription timer would leave it.
`registry-run` runs the worker's registry pass now (4-13 B1, staging-local
only), `registry-hold` / `registry-release` add and remove a `property_key`
hold (4-13 B2) or a whole project's or organization's (4-13 S9),
`export-expire` moves a ready export past its week (4-13 B4), and
`export-pause` / `export-resume` hold and free both export runner slots, so
jobs stay `queued` (4-13 B3); the levers live in stand_levers.py.
`deletion-run` is the operator's break-glass fence on the stand's build
(4-10 F-2, staging-local only; stand_breakglass.py).
Everything it owns is written to `stack.env` in --state-dir (or
METRILARK_LIVE_STATE_DIR, otherwise a unique TMPDIR directory) as it goes,
so `down` also cleans up after a failed `up`.
Host upstreams require Docker Desktop on macOS; Linux support is ticket 5-04.
State, host processes and probes are in stack_processes.py; this file holds
the CLI and the containers of the light stack. `up --profile staging-local
--services-file F` starts only the host processes of the local staging stand
(stand_services.py); scripts/dev/staging-up.sh owns its containers.

The browser opens https://<app host>:<port> through the real Caddyfile
(`tls internal`): the `__Host-mlk_session` cookie is `Secure`, and the
Caddyfile serves the dashboard host only over HTTPS (plain HTTP is a 308).
Playwright needs `ignoreHTTPSErrors: true`.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import os
import re
import runpy
import secrets
import shlex
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from types import ModuleType

STATE = Path()  # Configured by main; importing this module creates no resources.
LOGS = Path()
LABEL = "metrilark.live.stack"
APP_HOST = "app.metrilark.localhost"
CADDY_IMAGE = "caddy:2.11.9-alpine@sha256:0bbb055bda6793c999bde78b1b5ce3e89f829fb031af2cf50056ea1246559fee"
MAILPIT_IMAGE = "axllent/mailpit:v1.33.1@sha256:aef2aacc11f075ec0fb6874275ee4a421e688e11a96ebb296134d1735c7761ce"
CLICKHOUSE_IMAGE = "clickhouse/clickhouse-server:26.8@sha256:d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7"
POSTGRES_IMAGE = "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5"
DATABASE = "metrilark"
EXPORTS_BUCKET = "exports"
FIXTURE_SECRET = "owned-fixture-only"
# Roles of config/clickhouse/users.xml whose passwords it reads from the environment.
CLICKHOUSE_ROLES = ("MIGRATION", "WORKER", "BUILDER", "QUERY_RO", "MAINT", "REPROCESS", "BACKUP")
RUST_PATH = "/opt/homebrew/opt/rustup/bin:{home}/.cargo/bin:/opt/homebrew/bin:{path}"


def load_sibling(name: str, file: str) -> ModuleType:
    """One shared instance per interpreter, so every profile of the stack uses
    the same state file and the same port reservations."""
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(file))
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {file} next to live_stack.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        try:
            spec.loader.exec_module(module)
        except BaseException:
            del sys.modules[name]  # Never leave a half-initialised module behind.
            raise
    return sys.modules[name]


def load_processes() -> ModuleType:
    return load_sibling("metrilark_stack_processes", "stack_processes.py")


PROCESSES = load_processes()
LEVERS = load_sibling("metrilark_stand_levers", "stand_levers.py")
organization_uuid = LEVERS.organization_uuid
USED_PORTS, RESERVED_PORTS = PROCESSES.USED_PORTS, PROCESSES.RESERVED_PORTS
read_state, remember = PROCESSES.read_state, PROCESSES.remember
report, tail, docker = PROCESSES.report, PROCESSES.tail, PROCESSES.docker
free_port, mapping, published = PROCESSES.free_port, PROCESSES.mapping, PROCESSES.published
wait_for, http_status, via_caddy = PROCESSES.wait_for, PROCESSES.http_status, PROCESSES.via_caddy
start_ready_process, BindCollision = PROCESSES.start_ready_process, PROCESSES.BindCollision
is_ours, stop_process = PROCESSES.is_ours, PROCESSES.stop_process
recorded_process, recorded_roles = PROCESSES.recorded_process, PROCESSES.recorded_roles
# The stage-1 gate harness reaches the stack's Caddy through this namespace.
LoopbackTLS = PROCESSES.LoopbackTLS
# The dashboard stops first, so no browser request reaches a backend that is
# already stopping; the other processes stop newest first.
FRONT_ROLES = ("WEB",)
# Host process logs of both profiles; the staging-local stand adds the others.
LOG_FILES = ("api.log", "web.log", "ingest.log", "ingest-b.log", "worker.log", "salt-rotator.log",
             "fake-provider.log", "registry-run.log", "export-pause.log")
# The API with test hooks and the fake provider never shares the normal target.
LIVE_FAKE_TARGET = "target/live-fake"
LIVE_FAKE_FEATURES = "metrilark-api/test-hooks,metrilark-api/fake-providers,metrilark-testkit/fake-provider"
FAKE_PROVIDER_HOST = "fake-provider.metrilark.localhost"
FAKE_WEBHOOK_PATH = "/api/v1/billing/webhooks/fake"
FAKE_SIGNING_KEY_FILE = "fake-signing-key"
STAND_CADDYFILE = "deploy/local-staging/stand.Caddyfile"
# Typeid of an organization (api dto): 26 Crockford base32 letters of its UUID.


# --- containers ------------------------------------------------------------

def run_container(stack: str, role: str, *args: str) -> str:
    name = f"metrilark-live-{stack}-{role}"
    ports = [int(args[index + 1].rsplit(":", 1)[1])
             for index, value in enumerate(args) if value == "-p"]
    for attempt in range(3):
        docker("run", "-d", "--name", name, "--label", f"{LABEL}={stack}", *args)
        allocated = [published(name, port) for port in ports]
        if all(port not in RESERVED_PORTS and port not in USED_PORTS for port in allocated) and len(set(allocated)) == len(allocated):
            USED_PORTS.update(allocated)
            return name
        if attempt == 2:
            # up's failure cleanup collects this final attempt's diagnostics
            # through the exact stack label before removing it.
            raise RuntimeError(f"Docker allocated forbidden or reused ports for {role} in three attempts")
        # This exact container was just created by this invocation, never a
        # pre-existing name. Docker chooses again after its bindings are freed.
        docker("rm", "-f", "-v", name)
    raise AssertionError("unreachable")


# --- up --------------------------------------------------------------------

def start_postgres(repo: Path, stack: str, state: dict[str, str]) -> tuple[dict[str, str], object]:
    name = run_container(
        stack, "pg", "--cpus", "1", "--memory", "512m", "-p", mapping(5432),
        "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", f"POSTGRES_DB={DATABASE}", POSTGRES_IMAGE,
        "-c", "log_statement=none", "-c", "log_parameter_max_length=0",
        "-c", "log_parameter_max_length_on_error=0",
    )
    state = remember(state, METRILARK_LIVE_PG_CONTAINER=name)
    postgres = runpy.run_path(str(repo / "scripts/ci/cp_postgres.py"))["Postgres"](existing=name)
    postgres.__enter__()  # existing= : waits for readiness, never removes the container
    for migration in sorted((repo / "migrations/postgres").glob("*.up.sql")):
        result = subprocess.run(
            postgres.command(database=DATABASE) + ["-1"],
            input=migration.read_text(), text=True, capture_output=True,
        )
        if result.returncode:
            raise RuntimeError(f"migration {migration.name} failed: {result.stderr.strip()}")
    return remember(state, METRILARK_LIVE_PG_PORT=str(postgres.port)), postgres


def start_mailpit(stack: str, state: dict[str, str]) -> dict[str, str]:
    name = run_container(
        stack, "mail", "--cpus", "0.25", "--memory", "96m",
        "-p", mapping(1025), "-p", mapping(8025), MAILPIT_IMAGE,
    )
    state = remember(state, METRILARK_LIVE_MAIL_CONTAINER=name)
    web = published(name, 8025)
    wait_for("Mailpit", lambda: http_status(web, "/api/v1/messages") == 200)
    return remember(
        state, METRILARK_LIVE_SMTP_PORT=str(published(name, 1025)),
        METRILARK_LIVE_MAILPIT_URL=f"http://127.0.0.1:{web}",
    )


def start_garage(repo: Path, stack: str, state: dict[str, str]) -> dict[str, str]:
    fixture = runpy.run_path(str(repo / "scripts/ci/garage_fixture.py"))
    name = run_container(
        stack, "garage", "--cpus", "0.5", "--memory", "256m", "-p", mapping(3900),
        "-e", "GARAGE_RPC_SECRET=" + secrets.token_hex(32),
        "-e", "GARAGE_ADMIN_TOKEN=" + secrets.token_hex(32),
        "-v", f"{repo / 'config/garage/garage.toml'}:/etc/garage.toml:ro", fixture["IMAGE"],
    )
    state = remember(state, METRILARK_LIVE_GARAGE_CONTAINER=name)
    garage = fixture["_garage"]
    fixture["_wait"](name)
    node = garage(name, "node", "id", "-q").strip().split("@", 1)[0]
    garage(name, "layout", "assign", "-z", "dev", "-c", "1G", node)
    garage(name, "layout", "apply", "--version", "1")
    key_id, secret = "GK" + secrets.token_hex(12), secrets.token_hex(32)
    garage(name, "key", "import", "--yes", "-n", "metrilark-copy", key_id, secret)
    garage(name, "bucket", "create", fixture["BUCKET"])
    garage(name, "bucket", "allow", "--read", "--write", "--owner", fixture["BUCKET"], "--key", key_id)
    garage(name, "bucket", "create", EXPORTS_BUCKET)
    garage(name, "bucket", "allow", "--read", "--write", "--owner", EXPORTS_BUCKET, "--key", key_id)
    return remember(
        state, METRILARK_LIVE_GARAGE_ENDPOINT=f"http://127.0.0.1:{published(name, 3900)}",
        METRILARK_LIVE_GARAGE_BUCKET=fixture["BUCKET"], METRILARK_LIVE_GARAGE_REGION=fixture["REGION"],
        METRILARK_LIVE_GARAGE_KEY_ID=key_id, METRILARK_LIVE_GARAGE_SECRET=secret,
    )


def start_clickhouse(repo: Path, stack: str, state: dict[str, str]) -> dict[str, str]:
    """The API's /readyz probes ClickHouse, and Caddy routes /api only to a ready API.

    The repository's users.xml gives the report path its real `query_ro` role,
    each role with the owned fixture password, as in docker-compose.dev.yml.
    """
    passwords = [arg for role in CLICKHOUSE_ROLES
                 for arg in ("-e", f"METRILARK_DEV_CLICKHOUSE_{role}_PASSWORD={FIXTURE_SECRET}")]
    name = run_container(
        stack, "ch", "--cpus", "1", "--memory", "1g", "--ulimit", "nofile=262144:262144",
        "-p", mapping(8123), "-e", "CLICKHOUSE_SKIP_USER_SETUP=1", "-e", "CLICKHOUSE_USER=metrilark",
        "-e", f"CLICKHOUSE_PASSWORD={FIXTURE_SECRET}", "-e", f"CLICKHOUSE_DB={DATABASE}",
        "-e", "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=0", *passwords,
        "-v", f"{repo / 'config/clickhouse/users.xml'}:/etc/clickhouse-server/users.xml:ro", CLICKHOUSE_IMAGE,
    )
    state = remember(state, METRILARK_LIVE_CH_CONTAINER=name)
    port = published(name, 8123)
    wait_for("ClickHouse", lambda: http_status(port, "/ping") == 200)
    migrate_clickhouse(repo, port)
    return remember(state, METRILARK_LIVE_CH_PORT=str(port))


def migrate_clickhouse(repo: Path, port: int) -> None:
    """The analytics schema the report operations read, by the product's own migrator."""
    settings = {"URL": f"http://127.0.0.1:{port}", "USER": "metrilark",
                "PASSWORD": FIXTURE_SECRET, "DATABASE": DATABASE}
    env = {**{k: v for k, v in os.environ.items() if not k.startswith("METRILARK__")},
           **{"METRILARK__CLICKHOUSE__" + key: value for key, value in settings.items()}}
    result = subprocess.run([str(repo / "target/debug/metrilark"), "migrate-clickhouse"],
                            cwd=repo, env=env, text=True, capture_output=True, timeout=180)
    if result.returncode:
        raise RuntimeError(f"ClickHouse migrations failed: {result.stderr.strip() or result.stdout.strip()}")


def api_env(state: dict[str, str], origin: str, public: int, ops: int) -> dict[str, str]:
    """auth_ci.py settings: fake test keys, owned fixtures, exact origin."""
    settings = {
        "ENV": "test",
        "LOG__FORMAT": "json",
        "API__LISTEN_ADDR": f"127.0.0.1:{public}",
        "API__OPS_LISTEN_ADDR": f"127.0.0.1:{ops}",
        "CONTROL_DB__HOST": "127.0.0.1",
        "CONTROL_DB__PORT": state["METRILARK_LIVE_PG_PORT"],
        "CONTROL_DB__DATABASE": DATABASE,
        "CONTROL_DB__USER": "cp_api",
        "CONTROL_DB__PASSWORD": FIXTURE_SECRET,
        "CLICKHOUSE__URL": f"http://127.0.0.1:{state['METRILARK_LIVE_CH_PORT']}",
        "CLICKHOUSE__PASSWORD": FIXTURE_SECRET,
        "CLICKHOUSE_QUERY__URL": f"http://127.0.0.1:{state['METRILARK_LIVE_CH_PORT']}",
        "CLICKHOUSE_QUERY__PASSWORD": FIXTURE_SECRET,
        "AUTH__ORIGIN": origin,
        # Docker Desktop delivers Caddy's connections from 127.0.0.1; the
        # client address then comes from Caddy's X-Forwarded-For.
        "AUTH__TRUSTED_PROXIES": '["127.0.0.1"]',
        "AUTH__MASTER_KID": "1",
        "AUTH__MASTER__VALUE": "fake-test-master-key-32-characters-minimum",
        "AUTH__PEPPER_KID": "1",
        "AUTH__PEPPER__VALUE": "fake-test-pepper-key-32-characters-minimum",
        "AUTH__SUPPRESSION_KEY__VALUE": "fake-test-suppression-key-32-characters",
        "AUTH__SMTP__HOST": "127.0.0.1",
        "AUTH__SMTP__PORT": state["METRILARK_LIVE_SMTP_PORT"],
        "AUTH__SMTP__FROM": "robot@example.test",
        "AUTH__SMTP__STARTTLS": "false",
        "LIFECYCLE_COPY__ENDPOINT": state["METRILARK_LIVE_GARAGE_ENDPOINT"],
        "LIFECYCLE_COPY__BUCKET": state["METRILARK_LIVE_GARAGE_BUCKET"],
        "LIFECYCLE_COPY__REGION": state["METRILARK_LIVE_GARAGE_REGION"],
        "LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": state["METRILARK_LIVE_GARAGE_KEY_ID"],
        "LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": state["METRILARK_LIVE_GARAGE_SECRET"],
        # Export files (4-06): the API's export jobs build them in this stack.
        "EXPORTS__ENDPOINT": state["METRILARK_LIVE_GARAGE_ENDPOINT"],
        "EXPORTS__BUCKET": EXPORTS_BUCKET,
        "EXPORTS__REGION": state["METRILARK_LIVE_GARAGE_REGION"],
        "EXPORTS__ACCESS_KEY_ID__VALUE": state["METRILARK_LIVE_GARAGE_KEY_ID"],
        "EXPORTS__SECRET_ACCESS_KEY__VALUE": state["METRILARK_LIVE_GARAGE_SECRET"],
        **billing_settings(state),
    }
    inherited = {k: v for k, v in os.environ.items() if not k.startswith("METRILARK__")}
    return {**inherited, "RUST_LOG": "info", **{"METRILARK__" + key: value for key, value in settings.items()}}


def billing_settings(state: dict[str, str]) -> dict[str, str]:
    """The `fake` provider: the API calls the process on loopback, the payer
    opens its page through Caddy; the key is the per-run file."""
    return {
        "BILLING__PROVIDERS": '["fake"]',
        "BILLING__FAKE__URL": f"http://127.0.0.1:{state['METRILARK_LIVE_FAKE_PROVIDER_PORT']}",
        "BILLING__FAKE__PAGE_URL": fake_page_origin(state),
        "BILLING__FAKE__SIGNING_KEY__FILE": state["METRILARK_LIVE_FAKE_SIGNING_KEY_FILE"],
    }


def fake_page_origin(state: dict[str, str]) -> str:
    return f"https://{FAKE_PROVIDER_HOST}:{state['METRILARK_LIVE_HTTPS_PORT']}"


def build_api(repo: Path) -> Path:
    """The CLI in the normal target; the API and the fake in target/live-fake."""
    env = {k: v for k, v in os.environ.items() if k != "CARGO_TARGET_DIR"}
    env["PATH"] = RUST_PATH.format(home=Path.home(), path=env.get("PATH", ""))
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"],
                   cwd=repo, env=env, check=True)
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "metrilark-api", "--bin", "api",
         "-p", "metrilark-testkit", "--bin", "fake-provider", "--features", LIVE_FAKE_FEATURES],
        cwd=repo, env={**env, "CARGO_TARGET_DIR": str(repo / LIVE_FAKE_TARGET)}, check=True,
    )
    return live_binary(repo, "api")


def live_binary(repo: Path, name: str) -> Path:
    return repo / LIVE_FAKE_TARGET / "debug" / name


def write_signing_key(state: dict[str, str]) -> dict[str, str]:
    """A fresh key for this run only, readable by its owner alone."""
    path = STATE.parent / FAKE_SIGNING_KEY_FILE
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w") as sink:
        sink.write(secrets.token_hex(32))
    return remember(state, METRILARK_LIVE_FAKE_SIGNING_KEY_FILE=str(path))


def reserve_fake_port(state: dict[str, str]) -> dict[str, str]:
    """Chosen before the API, whose billing.fake.url names it."""
    return remember(state, METRILARK_LIVE_FAKE_PROVIDER_PORT=str(free_port()))


def start_fake_provider(binary: Path, repo: Path, state: dict[str, str]) -> dict[str, str]:
    """After the API: its webhooks go to the API's port of this run. The port
    is fixed by the API's settings, so a collision fails `up`."""
    port = int(state["METRILARK_LIVE_FAKE_PROVIDER_PORT"])
    settings = {
        "FAKE_PROVIDER__LISTEN": f"127.0.0.1:{port}",
        "FAKE_PROVIDER__WEBHOOK_URL": f"http://127.0.0.1:{state['METRILARK_LIVE_API_PORT']}{FAKE_WEBHOOK_PATH}",
        "BILLING__FAKE__SIGNING_KEY__FILE": state["METRILARK_LIVE_FAKE_SIGNING_KEY_FILE"],
    }
    inherited = {k: v for k, v in os.environ.items() if not k.startswith("METRILARK__")}
    env = {**inherited, "RUST_LOG": "info", **{"METRILARK__" + key: value for key, value in settings.items()}}
    try:
        return start_ready_process(
            [str(binary)], env, repo, LOGS / "fake-provider.log", state, "FAKE_PROVIDER", str(binary),
            lambda: http_status(port, "/readyz") == 200, 30, bind_ports=(port,),
            METRILARK_LIVE_FAKE_PROVIDER_PORT=str(port),
            METRILARK_LIVE_FAKE_PROVIDER_URL=f"http://127.0.0.1:{port}",
            METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL=fake_page_origin(state),
        )
    except BindCollision as error:
        raise RuntimeError(f"fake-provider port {port} was taken after the API started: {error}") from error


def start_api(binary: Path, repo: Path, state: dict[str, str]) -> dict[str, str]:
    for attempt in range(3):
        public, ops = free_port(), free_port()
        try:
            return start_ready_process(
                [str(binary)], api_env(state, state["METRILARK_LIVE_BASE_URL"], public, ops),
                repo, LOGS / "api.log", state, "API", str(binary),
                lambda: http_status(ops, "/readyz") == 200, 30, bind_ports=(public, ops),
                METRILARK_LIVE_API_PORT=str(public), METRILARK_LIVE_API_OPS_PORT=str(ops),
            )
        except BindCollision:
            if attempt == 2:
                raise
            print("API bind collision; retrying on fresh ports", file=sys.stderr)
    raise AssertionError("unreachable")


def start_web(args: argparse.Namespace, state: dict[str, str]) -> dict[str, str]:
    log = LOGS / "web.log"
    frontend = Path(args.frontend).resolve()
    server = frontend / ".next/standalone/frontend/server.js"
    if not server.exists():
        raise RuntimeError(f"No Next standalone build at {server}; run `pnpm build` in {frontend} first.")
    subprocess.run(["node", "scripts/prepare-standalone.mjs"], cwd=frontend, check=True)
    command = ["node", str(server)]
    # Mock builds refuse to start without their opt-in environment; the
    # provider origin is this stack's fake page, never the operator's.
    env = {k: v for k, v in os.environ.items()
           if k not in ("METRILARK_ENV", "METRILARK_MOCK_API", "METRILARK_BILLING_PROVIDER_ORIGINS")}
    env["METRILARK_BILLING_PROVIDER_ORIGINS"] = fake_page_origin(state)
    for attempt in range(3):
        port = free_port()
        configured = {**env, "PORT": str(port), "HOSTNAME": "127.0.0.1", "NODE_ENV": "production"}
        try:
            return start_ready_process(
                command, configured, server.parent, log, state, "WEB", str(server),
                lambda: http_status(port, "/login") < 500, 60,
                METRILARK_LIVE_WEB_PORT=str(port),
            )
        except BindCollision:
            if attempt == 2:
                raise
            print("Next bind collision; retrying on a fresh port", file=sys.stderr)
    raise AssertionError("unreachable")


def prepare_caddy(repo: Path, stack: str, state: dict[str, str]) -> dict[str, str]:
    # Reserve the real Docker port before computing AUTH__ORIGIN. PID 1 waits
    # inside the container until the final host upstream ports are known, then
    # execs Caddy so docker logs retains all of its startup diagnostics.
    name = run_container(
        stack, "caddy", "--cpus", "0.5", "--memory", "128m",
        "-p", mapping(443),
        "--add-host", "host.docker.internal:host-gateway",
        "-v", f"{repo / 'config/caddy/Caddyfile'}:/etc/caddy/Caddyfile:ro",
        "-v", f"{repo / STAND_CADDYFILE}:/etc/caddy/stand.Caddyfile:ro",
        "--entrypoint", "/bin/sh", CADDY_IMAGE, "-ec",
        "while [ ! -f /tmp/live-caddy.env ]; do sleep 0.1; done; "
        ". /tmp/live-caddy.env; exec caddy run --config /etc/caddy/stand.Caddyfile --adapter caddyfile",
    )
    state = remember(state, METRILARK_LIVE_CADDY_CONTAINER=name)
    https = published(name, 443)
    return remember(state, METRILARK_LIVE_HTTPS_PORT=str(https),
                    METRILARK_LIVE_BASE_URL=f"https://{state['METRILARK_LIVE_APP_HOST']}:{https}")


def start_caddy(repo: Path, stack: str, state: dict[str, str]) -> dict[str, str]:
    https = int(state["METRILARK_LIVE_HTTPS_PORT"])
    host = state["METRILARK_LIVE_APP_HOST"]
    settings = {
        "METRILARK_ENV": "local", "METRILARK_APP_HOST": host,
        "METRILARK_HTTPS_PORT_SUFFIX": f":{https}",
        "METRILARK_API_UPSTREAM": f"host.docker.internal:{state['METRILARK_LIVE_API_PORT']}",
        "METRILARK_API_OPS_PORT": state["METRILARK_LIVE_API_OPS_PORT"],
        "METRILARK_WEB_UPSTREAM": f"host.docker.internal:{state['METRILARK_LIVE_WEB_PORT']}",
        "METRILARK_FAKE_PROVIDER_UPSTREAM": f"host.docker.internal:{state['METRILARK_LIVE_FAKE_PROVIDER_PORT']}",
    }
    exports = [f"export {key}={shlex.quote(value)}" for key, value in settings.items()]
    # Atomic rename releases PID 1 only after the entire environment is written.
    docker("exec", state["METRILARK_LIVE_CADDY_CONTAINER"], "/bin/sh", "-ec",
           'printf "%s\n" "$@" > /tmp/live-caddy.tmp; mv /tmp/live-caddy.tmp /tmp/live-caddy.env',
           "live-caddy", *exports)
    wait_for("Caddy -> API", lambda: via_caddy(host, https, "/api/session")[0] == 401, timeout=30)
    return state


def claim_state() -> None:
    if STATE.exists():
        raise RuntimeError(f"{STATE} exists: run `down` first (even if empty).")
    if (STATE.parent / ".metrilark-live-owned").exists():
        raise RuntimeError("State ownership marker already exists; use a fresh directory")
    if LOGS.exists():
        raise RuntimeError(f"{LOGS} already exists; use a fresh state directory")


def up(args: argparse.Namespace) -> None:
    claim_state()
    repo = Path(args.repo).resolve()
    try:
        stack = secrets.token_hex(12)
        state = remember({}, METRILARK_LIVE_STACK=stack, METRILARK_LIVE_APP_HOST=APP_HOST)
        (STATE.parent / ".metrilark-live-owned").write_text(stack)
        binary = live_binary(repo, "api")
        if not args.no_build:
            build_api(repo)
            env = {k: v for k, v in os.environ.items() if k not in ("METRILARK_ENV", "METRILARK_MOCK_API")}
            subprocess.run(["pnpm", "build"], cwd=Path(args.frontend).resolve(), env=env, check=True)
        state = write_signing_key(state)
        state, _ = start_postgres(repo, stack, state)
        state = start_mailpit(stack, state)
        state = start_garage(repo, stack, state)
        state = start_clickhouse(repo, stack, state)
        state = prepare_caddy(repo, stack, state)
        state = reserve_fake_port(state)
        state = start_api(binary, repo, state)
        state = start_fake_provider(live_binary(repo, "fake-provider"), repo, state)
        state = start_web(args, state)
        state = start_caddy(repo, stack, state)
    except BaseException:
        failed_up()
        raise
    print(f"OK: {state['METRILARK_LIVE_BASE_URL']}  (Mailpit {state['METRILARK_LIVE_MAILPIT_URL']}, state {STATE})")


def failed_up() -> None:
    try:
        report("up failed; tearing down what was started", stderr=True)
        for log in (LOGS / name for name in LOG_FILES):
            try:
                if log.exists():
                    report(f"{log.name}:\n{tail(log)}", stderr=True)
            except OSError as error:
                report(f"warning: could not read {log}: {error}", stderr=True)
    finally:
        down(keep_logs=True)


def up_stand(args: argparse.Namespace) -> None:
    """--profile staging-local: only the host processes of the local staging
    stand (stand_services.py). Its containers, secrets and services file
    belong to scripts/dev/staging-up.sh, which calls this after `compose up`."""
    claim_state()
    if not args.services_file:
        raise RuntimeError("--profile staging-local needs --services-file from staging-up.sh")
    try:
        state = remember({}, METRILARK_LIVE_STACK=secrets.token_hex(12), METRILARK_LIVE_APP_HOST=APP_HOST)
        (STATE.parent / ".metrilark-live-owned").write_text(state["METRILARK_LIVE_STACK"])
        stand = load_sibling("metrilark_stand_services", "stand_services.py")
        state = stand.start(PROCESSES, Path(args.frontend).resolve(), Path(args.services_file).resolve(), state, LOGS)
    except BaseException:
        failed_up()
        raise
    print(f"OK: {state['METRILARK_LIVE_BASE_URL']}  (stand processes, state {STATE})")


# --- down / status -----------------------------------------------------------

def owns_directory(stack: str | None) -> bool:
    marker = STATE.parent / ".metrilark-live-owned"
    return bool(stack) and marker.is_file() and marker.read_text(errors="replace") == stack


def cleanup_files(stack: str | None, keep_logs: bool = False) -> None:
    owned = owns_directory(stack)
    STATE.unlink(missing_ok=True)
    if not owned:
        return
    if not keep_logs:
        for name in LOG_FILES:
            (LOGS / name).unlink(missing_ok=True)
    STATE.with_suffix(".tmp").unlink(missing_ok=True)
    (STATE.parent / FAKE_SIGNING_KEY_FILE).unlink(missing_ok=True)
    (STATE.parent / ".metrilark-live-owned").unlink()
    if LOGS.exists():
        try:
            LOGS.rmdir()
        except OSError as error:
            report(f"preserving nonempty logs directory {LOGS}: {error}", stderr=True)
    try:
        STATE.parent.rmdir()
    except OSError as error:
        report(f"preserving state directory {STATE.parent}: {error}", stderr=True)


def save_container_logs(names: list[str]) -> None:
    LOGS.mkdir(exist_ok=True)
    for name in names:
        try:
            save_container_log(name)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            report(f"warning: could not collect logs for {name}: {error}", stderr=True)


def save_container_log(name: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", name):
        raise RuntimeError(f"Unexpected container identifier: {name!r}")
    content = docker("logs", name, check=False, combined=True)
    # Never overwrite a foreign diagnostic file placed in the directory.
    for suffix in range(100):
        path = LOGS / f"container-{name}{'-' + str(suffix) if suffix else ''}.log"
        try:
            with path.open("x") as sink:
                sink.write(content)
            return
        except FileExistsError:
            continue
    raise RuntimeError(f"No available diagnostic filename for {name}")


def stop_order(state: dict[str, str]) -> list[str]:
    roles = recorded_roles(state)
    return [role for role in roles if role in FRONT_ROLES] + [role for role in roles if role not in FRONT_ROLES]


def cleanup_stack(keep_logs: bool) -> None:
    try:
        state = read_state()
    except (RuntimeError, OSError) as error:
        report(f"down: {error}; state retained", stderr=True)
        raise RuntimeError(f"Cannot safely clean up {STATE}; state retained") from error
    errors = []
    for role in stop_order(state):
        try:
            stop_process(*recorded_process(state, role))
        except OSError as error:
            errors.append(f"{role}: {error}")
    stack = state.get("METRILARK_LIVE_STACK")
    if stack:
        try:
            # Label lookup also catches a container not yet recorded after docker run.
            names = docker("ps", "-aq", "--filter", f"label={LABEL}={stack}").split()
            if names:
                try:
                    if keep_logs:
                        if owns_directory(stack):
                            save_container_logs(names)
                except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                    report(f"warning: could not collect container logs: {error}", stderr=True)
                finally:
                    docker("rm", "-f", "-v", *names)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            errors.append(f"containers: {error}")
    if errors:
        raise RuntimeError("Cleanup incomplete; state retained for retry: " + "; ".join(errors))
    cleanup_files(stack, keep_logs=keep_logs)
    report("down: stack removed" if stack else "down: nothing recorded")


def down(keep_logs: bool = False) -> None:
    try:
        cleanup_stack(keep_logs)
    finally:
        if keep_logs:
            report(f"Diagnostic logs: {LOGS}", stderr=True)


def status() -> None:
    state = read_state()
    if not state:
        print("no stack")
        return
    for role in reversed(recorded_roles(state)):  # in start order
        pid, marker, started = recorded_process(state, role)
        alive = is_ours(pid, marker, started)
        print(f"{role.lower():12} pid={pid} {'alive' if alive else 'DEAD'}")
    rows = docker("ps", "-a", "--filter", f"label={LABEL}={state['METRILARK_LIVE_STACK']}",
                  "--format", "{{.Names}}\t{{.Status}}")
    print(rows or "no containers")
    try:
        code, body = via_caddy(state["METRILARK_LIVE_APP_HOST"], int(state["METRILARK_LIVE_HTTPS_PORT"]), "/api/session")
        print(f"GET {state['METRILARK_LIVE_BASE_URL']}/api/session -> {code} {body[:80]!r}")
    except (OSError, http.client.HTTPException) as error:
        print(f"Caddy unreachable: {error}")


# --- levers (stand_levers.py) -------------------------------------------------

def unpaid(organization: str, days: int) -> None:
    LEVERS.unpaid(read_state(), organization, days)


def registry_run() -> None:
    LEVERS.registry_run(read_state(), load_sibling("metrilark_stand_services", "stand_services.py"), os.environ,
                        LOGS / "registry-run.log")


def registry_hold(project: str | None, organization: str | None, key: str | None, release: bool) -> None:
    """A key's hold with --project and --key; a whole project's with --project alone; an organization's with --organization (4-13 S9)."""
    if (project is None) == (organization is None) or (key is not None and project is None):
        raise RuntimeError("give --project [--key K] or --organization alone")
    if key is not None:
        (LEVERS.registry_release if release else LEVERS.registry_hold)(read_state(), project, key)
        return
    kind, entity = ("project", project) if project is not None else ("organization", organization)
    (LEVERS.entity_release if release else LEVERS.entity_hold)(read_state(), kind, entity)


def export_expire(export: str) -> None:
    LEVERS.export_expire(read_state(), export)


def export_pause(resume: bool) -> None:
    if resume:
        LEVERS.export_resume(read_state())
    else:
        LEVERS.export_pause(read_state(), LOGS / "export-pause.log")


def deletion_run(target: str, request_ref: str) -> None:
    """`metrilark deletion run --now --skip-grace` with a password that lives for this one call (4-10 F-2)."""
    breakglass = load_sibling("metrilark_stand_breakglass", "stand_breakglass.py")
    services_module = load_sibling("metrilark_stand_services", "stand_services.py")
    secrets_module = load_sibling("metrilark_stand_secrets", "stand_secrets.py")
    state = read_state()
    services_file = state.get("METRILARK_LIVE_SERVICES_FILE")
    services = services_module.read_services(Path(services_file)) if services_file else {}
    stand = breakglass.local_stand(state, services, STATE.parent)
    print(breakglass.deletion_run(stand, target, request_ref, os.environ, secrets_module.scram_verifier))


def interrupted(signum: int, _frame: object) -> None:
    raise SystemExit(128 + signum)


def main() -> None:
    global STATE, LOGS
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("up")
    start.add_argument("--repo", required=True, help="worktree root")
    start.add_argument("--frontend", required=True, help="frontend directory")
    start.add_argument("--no-build", action="store_true", help="reuse normal Next and API builds")
    start.add_argument("--profile", choices=("light", "staging-local"), default="light",
                       help="staging-local: host processes of scripts/dev/staging-up.sh's stand")
    start.add_argument("--services-file", help="services.env of the staging-local stand")
    stop = commands.add_parser("down")
    stop.add_argument("--keep-logs", action="store_true", help="retain diagnostics and collect owned container logs")
    inspect = commands.add_parser("status")
    build = commands.add_parser("build", help="the binaries `up --no-build` starts")
    build.add_argument("--repo", required=True, help="worktree root")
    lever = commands.add_parser("unpaid", help="end a fresh trial: unpaid_since --days ago (4-05 B3)")
    lever.add_argument("--organization", required=True, help="org_... of a trial without a subscription")
    lever.add_argument("--days", type=int, default=1, help="days since the trial ended (0..89)")
    registry = commands.add_parser("registry-run", help="the worker's registry pass now, on the stand (4-13 B1)")
    hold = commands.add_parser("registry-hold", help="hold a property key, a project or an organization (4-13 B2, S9)")
    release = commands.add_parser("registry-release", help="remove that hold again (4-13 B2, S9)")
    expire = commands.add_parser("export-expire", help="a ready export past its week: 410 export_expired (4-13 B4)")
    expire.add_argument("--export", required=True, help="exp_... of a ready export")
    pause = commands.add_parser("export-pause", help="hold both export runner slots: jobs stay queued (4-13 B3)")
    resume = commands.add_parser("export-resume", help="free the export runner slots again (4-13 B3)")
    fence = commands.add_parser("deletion-run", help="the operator's break-glass fence of a requested deletion (4-10)")
    fence_target = fence.add_mutually_exclusive_group(required=True)
    fence_target.add_argument("--project", help="prj_... in deleting.scheduled")
    fence_target.add_argument("--organization", help="org_... in deleting.scheduled")
    fence.add_argument("--request-ref", required=True, help="the owner's written request it stands for")
    for command in (hold, release):
        command.add_argument("--project", help="prj_... of the project (the key's, or the held project)")
        command.add_argument("--organization", help="org_... of the held organization")
        command.add_argument("--key", help="the held property key of --project")
    for command in (start, stop, inspect, lever, registry, hold, release, expire, pause, resume, fence):
        command.add_argument("--state-dir", default=os.environ.get("METRILARK_LIVE_STATE_DIR"))
    args = parser.parse_args()
    if args.command == "build":
        build_api(Path(args.repo).resolve())
        return
    if not args.state_dir and args.command != "up":
        parser.error(f"{args.command} needs --state-dir or METRILARK_LIVE_STATE_DIR from up")
    directory = Path(args.state_dir).resolve() if args.state_dir else Path(tempfile.mkdtemp(prefix="metrilark-live-"))
    if args.command == "up":
        directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    STATE, LOGS = directory / "stack.env", directory / "logs"
    PROCESSES.configure(STATE, LOGS)
    print(f"Live stack state: {directory}", flush=True)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        start_stack = up_stand if getattr(args, "profile", "light") == "staging-local" else up
        {"up": lambda: start_stack(args), "down": lambda: down(keep_logs=args.keep_logs), "status": status,
         "unpaid": lambda: unpaid(args.organization, args.days), "registry-run": registry_run,
         "registry-hold": lambda: registry_hold(args.project, args.organization, args.key, release=False),
         "registry-release": lambda: registry_hold(args.project, args.organization, args.key, release=True),
         "export-expire": lambda: export_expire(args.export),
         "export-pause": lambda: export_pause(resume=False),
         "export-resume": lambda: export_pause(resume=True),
         "deletion-run": lambda: deletion_run(args.project or args.organization, args.request_ref)}[args.command]()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"live_stack: {error}\n")


if __name__ == "__main__":
    main()
