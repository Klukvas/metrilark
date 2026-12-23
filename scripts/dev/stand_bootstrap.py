#!/usr/bin/env python3
"""Demo account and demo site of the local staging stand (ticket 4-14 S2).

    python3 -I stand_bootstrap.py --state-dir <staging-up.sh state> [--reattach]

Only through the stand's public API behind its Caddy, as a customer would:
register the demo owner (the confirmation link from the stand's Mailpit),
create an organization, a project with the domain demo.metrilark.localhost
(the hostname filter of production really applies, decision D-17) and read
the production PublicId. Then <state>/demo/demo-config.js gets the PublicId
and the ingest endpoint and is copied into the `demo` container, and
live/stack.env gets METRILARK_LIVE_DEMO_* for Playwright, once ingest has
published the new organization's quota window (until then it answers 503;
event-less probe requests make the sampler read that window early).

The owner's password is the stand's generated local test secret
`demo-owner-password`; stack.env names its file, nothing prints it.

The demo's ids are also kept in <state>/demo/demo.env. `--reattach` (after
`staging-up.sh start`, 4-14 S7) creates nothing: it writes the same
METRILARK_LIVE_DEMO_* into the new stack.env, with the demo site's port of
this start.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import re
import ssl
import subprocess
import sys
import time
import urllib.request
from collections.abc import Mapping
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
PASSWORD_SECRET = "demo-owner-password"
SESSION_COOKIE = "__Host-mlk_session="
ORGANIZATION_NAME = "Demo"
PROJECT_NAME = "Demo site"
PROJECT_TIMEZONE = "Etc/UTC"
DEMO_ENVIRONMENT = "production"
PUBLIC_ID = re.compile(r"mlk_prod_pk_[0-9a-hjkmnp-tv-z]{33}")
TYPE_ID = re.compile(r"(org|prj)_[0-9a-z]{26}")
CONFIRM_TOKEN = re.compile(r"/confirm-email#t=([A-Za-z0-9_-]{43})")
MAIL_TIMEOUT = 35.0
REQUEST_TIMEOUT = 35.0
# Until the new organization's quota rows are published ingest answers 503
# budget_snapshot_missing. That refusal itself makes the ingest budget sampler
# read the organization's window early, within seconds
# (budget_sampler/unpublished.rs), so each poll first sends one ingest request
# without events; the timeout is only a guard.
ADMISSION_TIMEOUT = 30.0
ADMISSION_POLL = 1.0
# A JSON body with no events: refused before or after admission, never written.
ADMISSION_PROBE = b"{}"
QUOTA_ROWS = "SELECT count(*) FROM journal.budget_snapshot WHERE scope = 'quota'"
# What survives stop/start in <state>/demo/demo.env: ids only, never a secret.
DEMO_IDS = ("METRILARK_LIVE_DEMO_EMAIL", "METRILARK_LIVE_DEMO_ORG_ID", "METRILARK_LIVE_DEMO_PROJECT_ID",
            "METRILARK_LIVE_DEMO_PUBLIC_ID")


def load(name: str, file: str) -> ModuleType:
    """The instance live_stack.py and stand_services.py share, if loaded."""
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(file))
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {file} next to stand_bootstrap.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        try:
            spec.loader.exec_module(module)
        except BaseException:
            del sys.modules[name]
            raise
    return sys.modules[name]


def mailpit_messages() -> Any:
    spec = importlib.util.spec_from_file_location("metrilark_mailpit_pages", ROOT / "scripts/ci/mailpit_pages.py")
    if spec is None or spec.loader is None:
        raise RuntimeError("Cannot load scripts/ci/mailpit_pages.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.messages


# --- pure parts (offline-tested) ----------------------------------------------

def demo_email(stand_id: str) -> str:
    if not re.fullmatch(r"[0-9a-f]{12}", stand_id):
        raise RuntimeError("stand id must be 12 hex digits")
    return f"demo-owner-{stand_id}@example.test"


def project_input(domain: str) -> dict[str, Any]:
    return {"name": PROJECT_NAME, "timezone": PROJECT_TIMEZONE, "domains": [domain]}


def production_public_id(environments: Any) -> str:
    items = environments.get("items") if isinstance(environments, dict) else None
    matches = [item for item in items or [] if isinstance(item, dict) and item.get("name") == DEMO_ENVIRONMENT]
    if len(matches) != 1:
        raise RuntimeError("listEnvironments: expected exactly one production environment")
    public_id = matches[0].get("public_id")
    if not isinstance(public_id, str) or not PUBLIC_ID.fullmatch(public_id):
        raise RuntimeError("listEnvironments: production public_id has an unexpected form")
    if matches[0].get("hostname_filter_enabled") is not True:
        raise RuntimeError("listEnvironments: the production hostname filter must be on (D-17)")
    return public_id


def type_id(payload: Any, prefix: str) -> str:
    value = payload.get("id") if isinstance(payload, dict) else None
    if not isinstance(value, str) or not TYPE_ID.fullmatch(value) or not value.startswith(f"{prefix}_"):
        raise RuntimeError(f"expected a {prefix}_ TypeID in the response")
    return value


def demo_config(public_id: str, endpoint: str) -> str:
    if not PUBLIC_ID.fullmatch(public_id):
        raise RuntimeError("demo-config: invalid PublicId")
    if not re.fullmatch(r"https://ingest\.metrilark\.localhost:[1-9][0-9]{0,4}/v1/events", endpoint):
        raise RuntimeError("demo-config: the endpoint must be the stand's ingest /v1/events")
    config = json.dumps({"project": public_id, "endpoint": endpoint}, sort_keys=True)
    return f"window.metrilarkDemo = Object.freeze({config});\n"


def demo_state(services: Mapping[str, str], email: str, organization: str, project: str,
               public_id: str) -> dict[str, str]:
    return {
        "METRILARK_LIVE_DEMO_EMAIL": email,
        "METRILARK_LIVE_DEMO_PASSWORD_FILE": str(Path(services["STAND_SECRETS_DIR"]) / PASSWORD_SECRET),
        "METRILARK_LIVE_DEMO_ORG_ID": organization,
        "METRILARK_LIVE_DEMO_PROJECT_ID": project,
        "METRILARK_LIVE_DEMO_PUBLIC_ID": public_id,
        "METRILARK_LIVE_DEMO_URL": f"http://{services['STAND_DEMO_HOST']}:{services['STAND_DEMO_PORT']}/",
    }


def confirmation_token(letter_text: str) -> str | None:
    match = CONFIRM_TOKEN.search(letter_text)
    return match[1] if match else None


# --- the stand's API ----------------------------------------------------------

class StandApi:
    """HTTPS to the stand's Caddy with the session cookie and CSRF token of
    one user; errors carry the status and the API's code, never a body."""

    def __init__(self, processes: ModuleType, host: str, port: int) -> None:
        self.processes = processes
        self.host, self.port = host, port
        self.origin = f"https://{host}:{port}"
        self.cookie = ""
        self.csrf = ""
        # Of the last answer: a caller that meets a 429 honours its Retry-After.
        self.status = 0
        self.retry_after: str | None = None

    def call(self, method: str, path: str, expected: int, body: Any = None,
             extra: Mapping[str, str] | None = None) -> Any:
        headers = {"Origin": self.origin, "Accept": "application/json", **(extra or {})}
        if self.cookie:
            headers["Cookie"] = self.cookie
            if method != "GET":
                headers["X-CSRF-Token"] = self.csrf
        raw = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            raw = json.dumps(body).encode()
        context = ssl.create_default_context()
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stand is loopback-only.
        connection = self.processes.LoopbackTLS(self.host, self.port, timeout=REQUEST_TIMEOUT, context=context)
        try:
            connection.request(method, path, body=raw, headers=headers)
            response = connection.getresponse()
            data = response.read()
            self.status, self.retry_after = response.status, response.getheader("Retry-After")
            for key, value in response.getheaders():
                if key.lower() == "set-cookie" and value.startswith(SESSION_COOKIE):
                    self.cookie = value.split(";", 1)[0]
        finally:
            connection.close()
        payload = json.loads(data) if data else None
        if response.status != expected:
            code = payload.get("code") if isinstance(payload, dict) else None
            raise RuntimeError(f"{method} {path}: HTTP {response.status} code={code}, expected {expected}")
        if isinstance(payload, dict) and isinstance(payload.get("csrf_token"), str):
            self.csrf = payload["csrf_token"]
        return payload


def wait_for_token(mailpit: str, recipient: str) -> str:
    messages = mailpit_messages()
    deadline = time.monotonic() + MAIL_TIMEOUT
    while time.monotonic() < deadline:
        for message in messages(mailpit, deadline):
            if not any(item.get("Address", "").lower() == recipient for item in message.get("To") or []):
                continue
            with urllib.request.urlopen(f"{mailpit}/api/v1/message/{message['ID']}", timeout=5) as response:
                token = confirmation_token(json.load(response).get("Text", ""))
            if token:
                return token
        time.sleep(0.3)
    raise RuntimeError("the registration letter did not reach the stand's Mailpit in time")


def create_demo(api: StandApi, mailpit: str, email: str, password: str, domain: str) -> tuple[str, str, str]:
    api.call("POST", "/api/auth/register", 202, {"email": email})
    token = wait_for_token(mailpit, email)
    api.call("POST", "/api/auth/register/confirm", 200, {"token": token, "password": password})
    if not api.cookie or not api.csrf:
        raise RuntimeError("confirmRegistration did not open a session")
    organization = type_id(api.call("POST", "/api/v1/orgs", 201, {"name": ORGANIZATION_NAME}), "org")
    project = type_id(api.call("POST", f"/api/v1/orgs/{organization}/projects", 201, project_input(domain)), "prj")
    environments = api.call("GET", f"/api/v1/orgs/{organization}/projects/{project}/environments", 200)
    return organization, project, production_public_id(environments)


# --- demo site ------------------------------------------------------------------

def install_config(services: Mapping[str, str], stand: ModuleType, processes: ModuleType, config: Path) -> None:
    """Copy demo-config.js into the demo container and read it back over HTTP."""
    subprocess.run([*stand.compose_command(services), "cp", str(config), "demo:/srv/demo-config.js"],
                   check=True, capture_output=True, timeout=60)
    expected = config.read_bytes()

    def served() -> bool:
        connection = http.client.HTTPConnection("127.0.0.1", int(services["STAND_DEMO_PORT"]), timeout=5)
        try:
            connection.request("GET", "/demo-config.js", headers={"Host": services["STAND_DEMO_HOST"]})
            response = connection.getresponse()
            return response.status == 200 and response.read() == expected
        finally:
            connection.close()

    processes.wait_for("demo site serves demo-config.js", served, timeout=30)


def probe_ingest(services: Mapping[str, str], processes: ModuleType, public_id: str) -> int:
    """One event-less request with the demo PublicId through the stand's Caddy."""
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stand is loopback-only.
    connection = processes.LoopbackTLS(services["STAND_INGEST_HOST"], int(services["STAND_HTTPS_PORT"]),
                                       timeout=REQUEST_TIMEOUT, context=context)
    try:
        connection.request("POST", "/v1/events", body=ADMISSION_PROBE,
                           headers={"Content-Type": "application/json", "X-Metrilark-Project": public_id})
        response = connection.getresponse()
        response.read()
        return response.status
    finally:
        connection.close()


def wait_for_admission(services: Mapping[str, str], stand: ModuleType, processes: ModuleType,
                       public_id: str) -> None:
    """The only organization of the stand has its quota rows."""
    query = [*stand.compose_command(services), "exec", "-T", "journal-pg", "psql", "-X", "-q", "-At",
             "-U", "postgres", "-d", "metrilark_journal", "-c", QUOTA_ROWS]
    started = time.monotonic()

    def published() -> bool:
        status = probe_ingest(services, processes, public_id)
        result = subprocess.run(query, check=True, capture_output=True, text=True, timeout=30)
        if status < 500 and int(result.stdout.strip() or "0") > 0:
            return True
        time.sleep(ADMISSION_POLL)  # one docker exec per poll is enough
        return False

    processes.wait_for("ingest publishes the demo organization's quota window", published,
                       timeout=ADMISSION_TIMEOUT)
    print(f"stand_bootstrap: ingest admits the demo organization after {time.monotonic() - started:.1f}s")


def demo_ids_text(values: Mapping[str, str]) -> str:
    return "".join(f"{key}={values[key]}\n" for key in DEMO_IDS)


def parse_demo_ids(text: str) -> dict[str, str]:
    values = dict(line.split("=", 1) for line in text.splitlines() if "=" in line)
    if set(values) != set(DEMO_IDS):
        raise RuntimeError("demo.env: expected exactly the demo ids")
    type_id({"id": values["METRILARK_LIVE_DEMO_ORG_ID"]}, "org")
    type_id({"id": values["METRILARK_LIVE_DEMO_PROJECT_ID"]}, "prj")
    if not PUBLIC_ID.fullmatch(values["METRILARK_LIVE_DEMO_PUBLIC_ID"]):
        raise RuntimeError("demo.env: invalid PublicId")
    return values


def running_state(state_dir: Path, processes: ModuleType) -> dict[str, str]:
    live = state_dir / "live"
    processes.configure(live / "stack.env", live / "logs")
    state = processes.read_state()
    if not state:
        raise RuntimeError(f"no running stand processes in {live}")
    return state


def reattach(state_dir: Path) -> dict[str, str]:
    """The existing demo account into the stack.env of this start."""
    stand = load("metrilark_stand_services", "stand_services.py")
    processes = load("metrilark_stack_processes", "stack_processes.py")
    services = stand.read_services(state_dir / "services.env")
    state = running_state(state_dir, processes)
    ids = parse_demo_ids((state_dir / "demo/demo.env").read_text())
    values = demo_state(services, ids["METRILARK_LIVE_DEMO_EMAIL"], ids["METRILARK_LIVE_DEMO_ORG_ID"],
                        ids["METRILARK_LIVE_DEMO_PROJECT_ID"], ids["METRILARK_LIVE_DEMO_PUBLIC_ID"])
    processes.remember(state, **values)
    return values


def bootstrap(state_dir: Path) -> dict[str, str]:
    stand = load("metrilark_stand_services", "stand_services.py")
    processes = load("metrilark_stack_processes", "stack_processes.py")
    services = stand.read_services(state_dir / "services.env")
    state = running_state(state_dir, processes)
    email = demo_email(services["STAND_ID"])
    password = Path(stand.secret_path(services, PASSWORD_SECRET)).read_text()
    https = int(services["STAND_HTTPS_PORT"])
    api = StandApi(processes, services["STAND_APP_HOST"], https)
    mailpit = f"http://127.0.0.1:{services['STAND_MAILPIT_PORT']}"
    organization, project, public_id = create_demo(api, mailpit, email, password, services["STAND_DEMO_HOST"])
    demo_dir = state_dir / "demo"
    demo_dir.mkdir(mode=0o700, exist_ok=True)
    config = demo_dir / "demo-config.js"
    endpoint = f"https://{services['STAND_INGEST_HOST']}:{https}/v1/events"
    config.write_text(demo_config(public_id, endpoint))
    install_config(services, stand, processes, config)
    wait_for_admission(services, stand, processes, public_id)
    values = demo_state(services, email, organization, project, public_id)
    (demo_dir / "demo.env").write_text(demo_ids_text(values))
    processes.remember(state, **values)
    return values


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    parser.add_argument("--reattach", action="store_true", help="the existing demo, after staging-up.sh start")
    args = parser.parse_args(argv)
    try:
        values = (reattach if args.reattach else bootstrap)(args.state_dir.resolve())
    except (OSError, KeyError, ValueError, RuntimeError, http.client.HTTPException,
            subprocess.SubprocessError) as error:
        print(f"stand_bootstrap: {error}", file=sys.stderr)
        return 1
    print(f"stand_bootstrap: demo project {values['METRILARK_LIVE_DEMO_PROJECT_ID']} "
          f"for {values['METRILARK_LIVE_DEMO_EMAIL']}, site {values['METRILARK_LIVE_DEMO_URL']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
