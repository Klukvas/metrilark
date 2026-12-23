#!/usr/bin/env python3
"""4-04 S15: an upgrade at the stop point, end to end on the local staging stand.

    python3 -I scripts/ci/stand_billing.py --state-dir <staging-up.sh state>

`billing_upgrade_at_stop_point_accepts_within_60s`, on the stand of the
live-e2e step (its own release build with `fake-providers`, its ingest,
journal, worker and Caddy), as a customer meets it:

1. a new owner registers through Caddy (the letter from the stand's Mailpit)
   and creates an organization on a trial and a project; one event with its
   PublicId reaches ingest (202);
2. a harness write as the stand's PostgreSQL superuser shrinks the trial's
   plan versions to one included event, the fixture of the real-path quota
   tests; ingest refuses the organization with 429 `scope: organization`
   once its cached record refreshes (at most 60 s);
3. createCheckout for `paid_100k` answers a `Checkout.url` on the fake
   page's https origin behind Caddy (4-05 B1), and the payer presses
   «Оплатить» there, through Caddy;
4. the fake's signed webhook reaches the API, which writes the paid plan
   version; from the press, an event of the organization must get 202 within
   60 s (card 4-04, «сквозной с ingestion ≤ 60 с»).

Nothing here prints a secret: the owner's password lives in memory only.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import secrets
import ssl
import subprocess
import sys
import time
import uuid
from collections.abc import Callable, Mapping
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
TEST = "billing_upgrade_at_stop_point_accepts_within_60s"
PAID_PLAN = "paid_100k"
ACCEPT_BUDGET_SECONDS = 60.0
# The cached plan record of ingest refreshes within 60 s; the sampler's
# first window of a new organization within seconds of a refusal.
ADMISSION_SECONDS = 90.0
STOP_POINT_SECONDS = 120.0
POLL_SECONDS = 0.5
REQUEST_TIMEOUT = 35.0
# Refusals ingest may answer while the stand catches up; anything else fails.
WAITING = {429, 503}
STOP_POINT_SQL = "UPDATE public.plan_version SET included_events=1 WHERE organization_id=:'org'"


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def loopback_tls(processes: ModuleType, host: str, port: int) -> http.client.HTTPSConnection:
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stand is loopback-only.
    return processes.LoopbackTLS(host, port, timeout=REQUEST_TIMEOUT, context=context)


def event_body(name: str) -> bytes:
    return json.dumps({"schema_version": 1, "event_id": str(uuid.uuid4()), "name": name,
                       "occurred_at": datetime.now(timezone.utc).isoformat(timespec="milliseconds")}).encode()


def is_organization_stop(status: int, body: bytes) -> bool:
    if status != 429:
        return False
    try:
        return json.loads(body).get("scope") == "organization"
    except (ValueError, AttributeError):
        return False


def checkout_page_path(url: str, page_origin: str) -> str:
    """The path of `Checkout.url` on the fake page's https origin, or an error."""
    prefix = f"{page_origin}/checkout/"
    reference = url[len(prefix):] if url.startswith(prefix) else ""
    if not reference or not all(c.isalnum() or c in "_-" for c in reference):
        raise RuntimeError(f"Checkout.url is not on the fake page origin {page_origin}")
    return f"/checkout/{reference}"


class Stand:
    """The stand's Caddy for ingest and the fake page, and its control plane."""

    def __init__(self, services: Mapping[str, str], stand: ModuleType, processes: ModuleType) -> None:
        self.services, self.stand, self.processes = services, stand, processes
        self.https = int(services["STAND_HTTPS_PORT"])

    def post_event(self, public_id: str) -> tuple[int, bytes]:
        connection = loopback_tls(self.processes, self.services["STAND_INGEST_HOST"], self.https)
        try:
            connection.request("POST", "/v1/events", body=event_body("billing_upgrade"),
                               headers={"Content-Type": "application/json", "X-Metrilark-Project": public_id})
            response = connection.getresponse()
            return response.status, response.read()
        finally:
            connection.close()

    def press_pay(self, path: str) -> int:
        connection = loopback_tls(self.processes, self.stand.FAKE_PROVIDER_HOST, self.https)
        try:
            connection.request("POST", f"{path}/pay", body=b"", headers={"Content-Length": "0"})
            response = connection.getresponse()
            response.read()
            return response.status
        finally:
            connection.close()

    def superuser_sql(self, organization: str, sql: str) -> None:
        command = [*self.stand.compose_command(self.services), "exec", "-T", "control-pg", "psql", "-X", "-q",
                   "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", self.stand.CONTROL_DATABASE,
                   "-v", f"org={organization}"]
        subprocess.run(command, input=sql + ";\n", check=True, capture_output=True, text=True, timeout=60)


def wait_for_event(stand: Stand, public_id: str, accepted: Callable[[int, bytes], bool],
                   budget: float, what: str) -> float:
    """Sends one event per poll until `accepted`; returns the seconds taken."""
    started = time.monotonic()
    while True:
        status, body = stand.post_event(public_id)
        if accepted(status, body):
            return time.monotonic() - started
        if status not in WAITING and status != 202:
            raise RuntimeError(f"{what}: ingest answered {status}: {body[:200]!r}")
        if time.monotonic() - started > budget:
            raise RuntimeError(f"{what}: still {status} after {budget:.0f}s: {body[:200]!r}")
        time.sleep(POLL_SECONDS)


def billing_upgrade_at_stop_point_accepts_within_60s(state_dir: Path) -> float:
    stand_module = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    bootstrap = load("metrilark_stand_bootstrap", ROOT / "scripts/dev/stand_bootstrap.py")
    services = stand_module.read_services(state_dir / "services.env")
    bootstrap.running_state(state_dir, processes)
    stand = Stand(services, stand_module, processes)
    api = bootstrap.StandApi(processes, services["STAND_APP_HOST"], stand.https)
    email = f"billing-{services['STAND_ID']}-{secrets.token_hex(4)}@example.test"
    mailpit = f"http://127.0.0.1:{services['STAND_MAILPIT_PORT']}"
    organization, _, public_id = bootstrap.create_demo(api, mailpit, email, secrets.token_urlsafe(24),
                                                      services["STAND_DEMO_HOST"])
    first = wait_for_event(stand, public_id, lambda status, _: status == 202, ADMISSION_SECONDS, "admission")
    print(f"{TEST}: the new trial is admitted after {first:.1f}s")
    stand.superuser_sql(load_uuid(organization), STOP_POINT_SQL)
    stop = wait_for_event(stand, public_id, is_organization_stop, STOP_POINT_SECONDS, "stop point")
    print(f"{TEST}: the organization is at its stop point after {stop:.1f}s")
    checkout = api.call("POST", f"/api/v1/orgs/{organization}/subscription/checkout", 201,
                        {"plan_id": PAID_PLAN}, {"Idempotency-Key": str(uuid.uuid4())})
    path = checkout_page_path(str(checkout.get("url")), stand_module.fake_page_origin(services))
    pressed = time.monotonic()
    status = stand.press_pay(path)
    if status != 200:
        raise RuntimeError(f"the fake page through Caddy answered {status} to «Оплатить»")
    accepted = wait_for_event(stand, public_id, lambda status, _: status == 202,
                              ACCEPT_BUDGET_SECONDS, "after the upgrade")
    elapsed = time.monotonic() - pressed
    subscription = api.call("GET", f"/api/v1/orgs/{organization}/subscription", 200)
    if subscription.get("state") != "active" or subscription.get("plan_id") != PAID_PLAN:
        raise RuntimeError(f"subscription after the webhook: {subscription.get('state')}/{subscription.get('plan_id')}")
    if elapsed > ACCEPT_BUDGET_SECONDS:
        raise RuntimeError(f"202 only {elapsed:.1f}s after the payment (budget {ACCEPT_BUDGET_SECONDS:.0f}s)")
    print(f"{TEST}: 202 {elapsed:.1f}s after «Оплатить» ({accepted:.1f}s of polling), {PAID_PLAN} active")
    return elapsed


def load_uuid(organization: str) -> str:
    live = load("metrilark_live_stack", ROOT / "scripts/dev/live_stack.py")
    return live.organization_uuid(organization)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        billing_upgrade_at_stop_point_accepts_within_60s(args.state_dir.resolve())
    except (OSError, KeyError, ValueError, RuntimeError, http.client.HTTPException,
            subprocess.SubprocessError) as error:
        print(f"{TEST}: FAIL: {error}", file=sys.stderr)
        return 1
    print(f"{TEST}: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
