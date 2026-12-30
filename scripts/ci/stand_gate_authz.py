#!/usr/bin/env python3
"""Authorization matrix of the stage 4 gate (ticket 4-10) on the local staging stand.

    python3 -I scripts/ci/stand_gate_authz.py --state-dir <staging-up.sh state> [--output FILE]
                                              [--extra-org org_…] [--list]

Every protected operation of tests/stage1_gate/inventory.json (scope org,
project, env, member, invite, key or session) is called as each role —
owner, admin, viewer (crates/control/src/authz.rs `Role`), an outsider with
an organization of their own and an anonymous caller — and the answer is
compared with the role the inventory requires:

- allowed: anything but 401 and 403 `not_member`/`insufficient_role`
  (a 404 of a placeholder id, a 422 of the probe body and a 403
  `reauth_required` of a step-up all come after `authz::admit`);
- denied: 403 `insufficient_role` below the role, 403 `not_member` for the
  outsider, 401 for the anonymous caller.

Then, card 4-10: the owner calls every organization route on a foreign, a
nonexistent and each `--extra-org` (for instance a deleted) organization;
all must answer the same 403 `not_member`, never a fallback 404.

Nothing is changed on the stand by design: mutating requests carry a body
with an unknown field (422 after admission) or placeholder ids that do not
exist (404 after admission); a mutation without a body on a real target
(organization deletion, keep-data, logout, …) is sent only to roles that
must be refused and is reported `skipped` for the roles that may call it.
Anonymous callers get only safe reads. The matrix needs only loopback:
any base URL other than localhost, *.localhost, 127.0.0.1 or [::1] is
refused before a request.

Budgets (docs/reviews/4-13-qa.md): one login of the demo owner, one step-up
if the admin invitation asks for it, one registration letter (the outsider)
and two invitations; the admin and the viewer are removed at the end.
`--list` prints the plan offline.

Exit codes: 0 every probe passed; 1 a probe failed or the inventory's roles
drifted from authz.rs; 2 the run could not start (arguments, a non-loopback
stand, a login); 3 nothing failed, but some answers were 429 or 5xx, which
say nothing about authorization — wait out the budget and run again.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import re
import secrets
import shlex
import ssl
import sys
import time
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
INVENTORY = ROOT / "tests/stage1_gate/inventory.json"
PRODUCT_MATRIX = ROOT / "crates/control/src/authz.rs"
ROLES = ("owner", "admin", "viewer", "outsider", "anonymous")
RANK = {"viewer": 1, "admin": 2, "owner": 3}
PROTECTED_SCOPES = frozenset({"org", "project", "env", "member", "invite", "key", "session"})
LOOPBACK_HOSTS = frozenset({"localhost", "127.0.0.1", "::1"})
EXIT_FAIL, EXIT_ERROR, EXIT_INCONCLUSIVE = 1, 2, 3
SESSION_COOKIE = "__Host-mlk_session="
REQUEST_TIMEOUT = 35.0
MAIL_TIMEOUT = 35.0
# A field no schema has (additionalProperties: false): 422 after admission, never a write.
PROBE_BODY = {"gate_authz_probe": True}
# Syntactically valid TypeIDs (OpenAPI patterns) that no stand row has.
PLACEHOLDER_SUFFIX = "0" * 26
PLACEHOLDERS = {
    "user_id": "usr_", "invitation_id": "inv_", "key_id": "key_", "token_id": "rtk_", "goal_id": "goal_", "funnel_id": "fnl_",
    "export_id": "exp_", "property_deletion_id": "pdl_", "session_id": "ses_", "checkout_id": "chk_",
}
UNKNOWN_ORG = "org_" + PLACEHOLDER_SUFFIX
UNKNOWN_PROJECT = "prj_" + PLACEHOLDER_SUFFIX
# Without a body these change a real target: only roles that must be refused call them.
BODILESS_REAL_TARGET = frozenset({
    "requestOrganizationDeletion", "cancelOrganizationDeletion", "keepOrganizationData",
    "logout", "deleteMe", "cancelEmailChange", "revokeOtherSessions", "disconnectGoogle",
})
# A password check may count against the login budget (10 per 10 minutes) even when the body is refused.
SPENDS_LOGIN = frozenset({"reauthenticate", "changePassword"})
TOKEN_LINK = r"{path}#t=([A-Za-z0-9_-]{{43}})"
ROLE_RULE = re.compile(r'rule\(\s*"(\w+)",\s*Requirement::(?:AtLeast\(Role::(\w+)\)|(OwnerOrSelf|Authenticated))')


# --- pure parts (offline-tested) ---------------------------------------------

@dataclass(frozen=True)
class Operation:
    operation_id: str
    method: str
    path: str
    required_role: str
    scope: str
    has_body: bool

    @property
    def is_mutating(self) -> bool:
        return self.method not in ("GET", "HEAD", "OPTIONS")

    @property
    def is_org_scoped(self) -> bool:
        return self.path.startswith("/v1/orgs/{org_id}")


@dataclass(frozen=True)
class Probe:
    operation: Operation
    role: str
    method: str
    path: str
    body: dict[str, Any] | None
    expected: str  # "allow" or "deny:<status>:<code>"


@dataclass(frozen=True)
class Skip:
    operation: Operation
    role: str
    reason: str


def require_loopback(url: str) -> urllib.parse.SplitResult:
    """Only the stand on this machine: the matrix sends hundreds of requests."""
    parsed = urllib.parse.urlsplit(url)
    host = (parsed.hostname or "").lower()
    if parsed.scheme not in ("http", "https") or parsed.username or parsed.password:
        raise ValueError(f"refusing {url!r}: only a plain http(s) loopback origin is accepted")
    if host not in LOOPBACK_HOSTS and not host.endswith(".localhost"):
        raise ValueError(f"refusing {url!r}: not a loopback host (localhost, *.localhost, 127.0.0.1, [::1])")
    return parsed


def load_operations(inventory: dict[str, Any]) -> list[Operation]:
    operations = []
    for item in inventory["operations"]:
        if not item.get("implemented") or item.get("scope") not in PROTECTED_SCOPES:
            continue
        operations.append(Operation(item["operationId"], item["method"], item["path"], item["required_role"],
                                    item["scope"], bool((item.get("request_body") or {}).get("required"))))
    if not operations:
        raise ValueError("the inventory lists no implemented protected operation")
    return operations


def product_roles(source: str) -> dict[str, str]:
    """operationId → required role of the product's own matrix (authz.rs `MATRIX`)."""
    roles = {}
    for name, role, other in ROLE_RULE.findall(source):
        roles[name] = role.lower() if role else {"OwnerOrSelf": "owner-or-self", "Authenticated": "authenticated"}[other]
    for name, role in re.findall(r'deletion_rule\(\s*"(\w+)",\s*Role::(\w+)', source):
        roles[name] = role.lower()
    return roles


def role_drift(operations: list[Operation], product: dict[str, str]) -> list[str]:
    """Inventory rows whose role differs from the product matrix, and org routes it lacks."""
    drift = []
    for operation in operations:
        actual = product.get(operation.operation_id)
        if operation.is_org_scoped and actual is None:
            drift.append(f"{operation.operation_id}: org route without a row in authz.rs MATRIX")
        elif actual is not None and actual != operation.required_role:
            drift.append(f"{operation.operation_id}: inventory {operation.required_role}, product {actual}")
    return drift


def expectation(operation: Operation, role: str) -> str:
    if role == "anonymous":
        return "deny:401:"
    if operation.required_role == "authenticated":
        return "allow"
    if role == "outsider":
        return "deny:403:not_member"
    # owner-or-self: the probe acts on a placeholder member, never on oneself.
    required = "owner" if operation.required_role == "owner-or-self" else operation.required_role
    return "allow" if RANK[role] >= RANK[required] else "deny:403:insufficient_role"


def fill_path(operation: Operation, org: str, project: str) -> str:
    """Real org and project for reads; a placeholder project for every project mutation."""
    target_project = UNKNOWN_PROJECT if operation.is_mutating else project
    values = {"org_id": org, "project_id": target_project, "environment": "staging", "dimension": "path",
              "property_key": "gate_authz_absent_key", "provider": "fake"}
    values.update({name: prefix + PLACEHOLDER_SUFFIX for name, prefix in PLACEHOLDERS.items()})
    path = operation.path
    for name in re.findall(r"\{(\w+)\}", path):
        if name not in values:
            raise ValueError(f"{operation.operation_id}: no probe value for path id {name}")
        path = path.replace("{" + name + "}", urllib.parse.quote(values[name], safe=""))
    return "/api" + path


def plan(operations: list[Operation], org: str, project: str) -> tuple[list[Probe], list[Skip]]:
    probes: list[Probe] = []
    skips: list[Skip] = []
    for operation in operations:
        for role in ROLES:
            if operation.scope == "session" and role == "outsider":
                continue  # the same as any other session
            expected = expectation(operation, role)
            if role == "anonymous" and operation.is_mutating:
                skips.append(Skip(operation, role, "anonymous callers get safe reads only (CSRF answers first)"))
                continue
            if expected == "allow" and operation.operation_id in BODILESS_REAL_TARGET:
                skips.append(Skip(operation, role, "allowed role: the call would change a real target"))
                continue
            if expected == "allow" and operation.operation_id in SPENDS_LOGIN:
                skips.append(Skip(operation, role, "allowed role: the call may spend the login budget"))
                continue
            body = PROBE_BODY if operation.has_body else None
            probes.append(Probe(operation, role, operation.method, fill_path(operation, org, project), body, expected))
    return probes, skips


def not_member_probes(operations: list[Operation], orgs: list[str], project: str) -> list[Probe]:
    """The owner on organizations that are not theirs: one answer for all of them."""
    return [Probe(operation, "owner", operation.method, fill_path(operation, org, project),
                  PROBE_BODY if operation.has_body else None, "deny:403:not_member")
            for org in orgs for operation in operations if operation.is_org_scoped]


def verdict(expected: str, status: int, code: str | None) -> str:
    """pass, fail or inconclusive (429/5xx say nothing about authorization)."""
    if status == 429 or status >= 500:
        return "inconclusive"
    denied = status == 401 or (status == 403 and code in ("not_member", "insufficient_role"))
    if expected == "allow":
        return "fail" if denied else "pass"
    _, want_status, want_code = expected.split(":", 2)
    if status != int(want_status):
        return "fail"
    return "pass" if not want_code or code == want_code else "fail"


def token_from(text: str, path: str) -> str | None:
    match = re.search(TOKEN_LINK.format(path=re.escape(path)), text)
    return match[1] if match else None


def read_stack_env(text: str) -> dict[str, str]:
    values = {}
    for line in text.splitlines():
        if "=" not in line:
            continue
        key, raw = line.split("=", 1)
        tokens = shlex.split(raw)
        if re.fullmatch(r"METRILARK_LIVE_[A-Z_]+", key) and len(tokens) == 1:
            values[key] = tokens[0]
    return values


def summary(results: list[dict[str, Any]]) -> dict[str, int]:
    counts = {"pass": 0, "fail": 0, "inconclusive": 0, "skipped": 0}
    for row in results:
        counts[row["verdict"]] += 1
    return counts


def exit_code(counts: dict[str, int], drift: list[str]) -> int:
    """A failed probe or role drift beats an inconclusive one; an inconclusive run never passes."""
    if counts["fail"] or drift:
        return EXIT_FAIL
    return EXIT_INCONCLUSIVE if counts["inconclusive"] else 0


# --- the stand -----------------------------------------------------------------

def load_loopback_tls() -> type[http.client.HTTPSConnection]:
    spec = importlib.util.spec_from_file_location("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load scripts/dev/stack_processes.py")
    module: ModuleType = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.LoopbackTLS


class Session:
    """One caller's cookie and CSRF token; errors carry status and code, never a body."""

    def __init__(self, origin: urllib.parse.SplitResult, tls: type[http.client.HTTPSConnection]) -> None:
        self.origin = origin
        self.tls = tls
        self.cookie = ""
        self.csrf = ""

    def send(self, method: str, path: str, body: Any = None) -> tuple[int, Any]:
        headers = {"Origin": f"{self.origin.scheme}://{self.origin.netloc}", "Accept": "application/json"}
        if self.cookie:
            headers["Cookie"] = self.cookie
            if method not in ("GET", "HEAD"):
                headers["X-CSRF-Token"] = self.csrf
        raw = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            raw = json.dumps(body).encode()
        context = ssl.create_default_context()
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; loopback only (require_loopback).
        connection = self.tls(self.origin.hostname, self.origin.port or 443, timeout=REQUEST_TIMEOUT, context=context)
        try:
            connection.request(method, path, body=raw, headers=headers)
            response = connection.getresponse()
            data = response.read()
            for key, value in response.getheaders():
                if key.lower() == "set-cookie" and value.startswith(SESSION_COOKIE):
                    self.cookie = value.split(";", 1)[0]
        finally:
            connection.close()
        try:
            payload = json.loads(data) if data else None
        except ValueError:
            payload = None
        if isinstance(payload, dict) and isinstance(payload.get("csrf_token"), str):
            self.csrf = payload["csrf_token"]
        return response.status, payload

    def call(self, method: str, path: str, expected: int, body: Any = None) -> Any:
        status, payload = self.send(method, path, body)
        if status != expected:
            code = payload.get("code") if isinstance(payload, dict) else None
            raise RuntimeError(f"{method} {path}: HTTP {status} code={code}, expected {expected}")
        return payload


def mail_token(mailpit: str, recipient: str, path: str) -> str:
    spec = importlib.util.spec_from_file_location("metrilark_mailpit_pages", ROOT / "scripts/ci/mailpit_pages.py")
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load scripts/ci/mailpit_pages.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    deadline = time.monotonic() + MAIL_TIMEOUT
    while time.monotonic() < deadline:
        for message in module.messages(mailpit, deadline):
            if not any(item.get("Address", "").lower() == recipient for item in message.get("To") or []):
                continue
            with urllib.request.urlopen(f"{mailpit}/api/v1/message/{message['ID']}", timeout=5) as response:
                token = token_from(json.load(response).get("Text", ""), path)
            if token:
                return token
        time.sleep(0.5)
    raise RuntimeError(f"no {path} letter for the gate caller reached Mailpit in time")


@dataclass
class Callers:
    sessions: dict[str, Session]
    foreign_org: str
    member_emails: tuple[str, ...]
    password_checks: int


def setup_callers(origin: urllib.parse.SplitResult, mailpit: str, stand: dict[str, str]) -> Callers:
    tls = load_loopback_tls()
    run = secrets.token_hex(4)
    password = secrets.token_urlsafe(24)
    owner_password = Path(stand["METRILARK_LIVE_DEMO_PASSWORD_FILE"]).read_text()
    org = stand["METRILARK_LIVE_DEMO_ORG_ID"]
    owner = Session(origin, tls)
    owner.call("POST", "/api/auth/login", 200, {"email": stand["METRILARK_LIVE_DEMO_EMAIL"], "password": owner_password})
    outsider = Session(origin, tls)
    outsider_email = f"gate-outsider-{run}@example.test"
    outsider.call("POST", "/api/auth/register", 202, {"email": outsider_email})
    outsider.call("POST", "/api/auth/register/confirm", 200,
                  {"token": mail_token(mailpit, outsider_email, "/confirm-email"), "password": password})
    foreign = outsider.call("POST", "/api/v1/orgs", 201, {"name": f"Gate foreign {run}"})["id"]
    sessions = {"owner": owner, "outsider": outsider, "anonymous": Session(origin, tls)}
    emails = []
    password_checks = 1
    for role in ("admin", "viewer"):
        email = f"gate-{role}-{run}@example.test"
        invitation = {"email": email, "role": role}
        status, payload = owner.send("POST", f"/api/v1/orgs/{org}/invitations", invitation)
        if status == 403 and isinstance(payload, dict) and payload.get("code") == "reauth_required":
            owner.call("POST", "/api/auth/reauth", 200, {"password": owner_password})
            password_checks += 1
            status, payload = owner.send("POST", f"/api/v1/orgs/{org}/invitations", invitation)
        if status != 201:
            raise RuntimeError(f"createInvitation {role}: HTTP {status}")
        emails.append(email)
        member = Session(origin, tls)
        member.call("POST", "/api/auth/invitations/accept", 200,
                    {"token": mail_token(mailpit, email, "/invite"), "password": password})
        if not member.csrf:
            member.call("GET", "/api/session", 200)
        sessions[role] = member
    print(f"stand_gate_authz: callers ready; login budget spent: {password_checks}, registration letters: 1, "
          f"invitations: {len(emails)}")
    return Callers(sessions, foreign, tuple(emails), password_checks)


def remove_members(owner: Session, org: str, emails: tuple[str, ...]) -> None:
    members = owner.call("GET", f"/api/v1/orgs/{org}/members", 200)
    for member in members["items"]:
        if member.get("email") in emails:
            owner.call("DELETE", f"/api/v1/orgs/{org}/members/{member['user_id']}", 204)


def execute(probe: Probe, session: Session) -> dict[str, Any]:
    status, payload = session.send(probe.method, probe.path, probe.body)
    code = payload.get("code") if isinstance(payload, dict) else None
    return {"operation": probe.operation.operation_id, "role": probe.role, "method": probe.method,
            "path": probe.path, "expected": probe.expected, "status": status, "code": code,
            "verdict": verdict(probe.expected, status, code)}


def run(args: argparse.Namespace) -> int:
    inventory = json.loads(INVENTORY.read_text())
    operations = load_operations(inventory)
    drift = role_drift(operations, product_roles(PRODUCT_MATRIX.read_text()))
    stand = read_stack_env((args.state_dir / "live/stack.env").read_text()) if args.state_dir else {}
    org = stand.get("METRILARK_LIVE_DEMO_ORG_ID", "org_<demo>")
    project = stand.get("METRILARK_LIVE_DEMO_PROJECT_ID", "prj_<demo>")
    probes, skips = plan(operations, org, project)
    if args.list:
        for probe in probes:
            print(f"{probe.operation.operation_id:28} {probe.role:9} {probe.method:6} {probe.expected}")
        for skip in skips:
            print(f"{skip.operation.operation_id:28} {skip.role:9} skipped: {skip.reason}")
        print(f"{len(probes)} probes, {len(skips)} skipped, {len(drift)} inventory/product role differences")
        return 0
    if not stand:
        raise ValueError("--state-dir is required to run against the stand")
    origin = require_loopback(stand["METRILARK_LIVE_BASE_URL"])
    mailpit = stand["METRILARK_LIVE_MAILPIT_URL"]
    require_loopback(mailpit)
    for extra in args.extra_org:
        if not re.fullmatch(r"org_[0-7][0-9a-hjkmnp-tv-z]{25}", extra):
            raise ValueError(f"--extra-org {extra!r} is not an organization id")
    callers = setup_callers(origin, mailpit, stand)
    results: list[dict[str, Any]] = []
    try:
        for probe in probes:
            results.append(execute(probe, callers.sessions[probe.role]))
        orgs = [callers.foreign_org, UNKNOWN_ORG, *args.extra_org]
        for probe in not_member_probes(operations, orgs, project):
            results.append({**execute(probe, callers.sessions["owner"]), "sweep": "not_member"})
    finally:
        remove_members(callers.sessions["owner"], org, callers.member_emails)
    results += [{"operation": skip.operation.operation_id, "role": skip.role, "verdict": "skipped", "reason": skip.reason}
                for skip in skips]
    counts = summary(results)
    report = {"kind": "stage-4-gate-authz", "inventory_role_drift": drift, "counts": counts, "results": results}
    if args.output:
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    for row in results:
        if row["verdict"] in ("fail", "inconclusive"):
            print(f"{row['verdict'].upper()}: {row['operation']} as {row['role']}: expected {row['expected']}, "
                  f"HTTP {row['status']} code={row['code']} ({row['method']} {row['path']})")
    for line in drift:
        print(f"DRIFT: {line}")
    print("stand_gate_authz: " + ", ".join(f"{key} {value}" for key, value in counts.items()))
    return exit_code(counts, drift)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", type=Path, help="the staging-up.sh state directory of a running stand")
    parser.add_argument("--output", type=Path, help="write every row as JSON here")
    parser.add_argument("--extra-org", action="append", default=[],
                        help="another organization that must answer 403 not_member (e.g. a deleted one)")
    parser.add_argument("--list", action="store_true", help="print the plan offline and exit")
    args = parser.parse_args(argv)
    try:
        return run(args)
    except (OSError, KeyError, ValueError, RuntimeError, http.client.HTTPException) as error:
        print(f"stand_gate_authz: {error}", file=sys.stderr)
        return EXIT_ERROR


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
