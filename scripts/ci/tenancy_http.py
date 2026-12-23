#!/usr/bin/env python3
"""Tenancy HTTP scenarios (ticket 1-05) against the owned auth fixture.

Run by auth_ci.py after the auth scenarios, on the same API and database. Every
response is checked against its operation, status and schema when the harness
validates schemas. Part A1 adds members through the fixture owner; the
invitation scenarios of part A2 live in tenancy_invitations_http.py.
"""
from __future__ import annotations

import json
import re
import runpy
import subprocess
import time
import urllib.parse
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
AUTH = runpy.run_path(str(Path(__file__).with_name("auth_http.py")))
MAIL_MESSAGES = runpy.run_path(str(Path(__file__).with_name("mailpit_pages.py")))["messages"]
OPERATIONS = {
    "listOrganizations",
    "createOrganization",
    "getOrganization",
    "updateOrganization",
    "transferOwnership",
    "listMembers",
    "updateMemberRole",
    "removeMember",
    "listAuditEvents",
    "listInvitations",
    "createInvitation",
    "revokeInvitation",
    "resendInvitation",
    "requestOrganizationDeletion",
    "getOrganizationDeletion",
    "cancelOrganizationDeletion",
    "keepOrganizationData",
}
# deleteMe: ticket 1-05 on /api/me, admitted by session and step-up, no matrix row.
ACCOUNT_OPERATIONS = {"deleteMe"}
# The anonymous invitation token routes (auth area, no matrix row).
TOKEN_OPERATIONS = {"lookupInvitation", "acceptInvitation"}
# Auth operations the scenarios use to make and step up their users.
AUTH_USED = {"register", "confirmRegistration", "reauthenticate", "getSession", "getMe"}
PASSWORD = "a-tenancy-password-unique-2026!"
LETTER_SUBJECT = "Your Metrilark organization access changed"


class Templates(dict):
    """Operation lookup by (method, path) that also matches `{param}` templates."""

    def __missing__(self, key: tuple[str, str]) -> Any:
        method, path = key
        for (known_method, template), operation in self.items():
            pattern = re.sub(r"\{[^/]+\}", "[^/]+", template)
            if known_method == method and re.fullmatch(pattern, path):
                return operation
        raise KeyError(key)


class Harness(AUTH["Harness"]):  # type: ignore[misc]
    """One signed-in user; requests come from their own forwarded /24."""

    def __init__(self, base: str, mailpit: str, schema: bool, forwarded: str) -> None:
        super().__init__(base, mailpit, False)
        self.forwarded = forwarded
        self.email = ""
        self.user_id = ""
        if schema:
            import yaml  # type: ignore[import-untyped]
            from jsonschema import Draft202012Validator, FormatChecker

            self.contract = yaml.safe_load(
                (ROOT / "docs/contracts/api.openapi.yaml").read_text()
            )
            wanted = OPERATIONS | TOKEN_OPERATIONS | ACCOUNT_OPERATIONS | AUTH_USED
            self.operations = Templates(
                {
                    (method.upper(), "/api" + path): op
                    for path, methods in self.contract["paths"].items()
                    for method, op in methods.items()
                    if isinstance(op, dict) and op.get("operationId") in wanted
                }
            )
            assert len(self.operations) == len(wanted)
            self.validator = Draft202012Validator
            self.formats = FormatChecker()

    def request(self, method: str, path: str, expected: int, operation: str, body: Any = None, headers: dict[str, str] | None = None, **kwargs: Any) -> Any:  # noqa: E501
        sent = {"X-Forwarded-For": self.forwarded, **(headers or {})}
        return super().request(method, path, expected, operation, body, sent, **kwargs)


def sql(container: str, statement: str) -> str:
    """Fixture owner SQL in the API database; values here are fixture ids only."""
    return subprocess.check_output(
        ["docker", "exec", container, "psql", "-U", "postgres", "-d", "metrilark104",
         "-v", "ON_ERROR_STOP=1", "-Atc", statement],
        text=True,
    ).strip()


def uuid_of(typeid: str) -> str:
    alphabet = "0123456789abcdefghjkmnpqrstvwxyz"
    value = 0
    for char in typeid.split("_", 1)[1]:
        value = value * 32 + alphabet.index(char)
    raw = f"{value:032x}"
    return f"{raw[:8]}-{raw[8:12]}-{raw[12:16]}-{raw[16:20]}-{raw[20:]}"


def person(base: str, mailpit: str, schema: bool, name: str, index: int) -> Harness:
    h = Harness(base, mailpit, schema, f"100.64.{40 + index}.1")
    h.email = f"tenancy-{name}-{time.time_ns()}@example.test"
    session = h.register(h.email, PASSWORD)
    h.user_id = session["user"]["id"]
    return h


def code(payload: Any) -> str:
    return str(payload["code"])


def snapshot(container: str) -> str:
    return sql(
        container,
        """SELECT md5(string_agg(x, '' ORDER BY x)) FROM (
          SELECT to_jsonb(o)::text AS x FROM public.organization o UNION ALL
          SELECT to_jsonb(m)::text FROM public.membership m UNION ALL
          SELECT to_jsonb(a)::text FROM public.audit_event a UNION ALL
          SELECT to_jsonb(u)::text FROM public.\"user\" u) t""",
    )


def join(container: str, org: str, user: str, role: str) -> None:
    sql(
        container,
        f"INSERT INTO public.membership (organization_id,user_id,role) "
        f"VALUES ('{uuid_of(org)}','{uuid_of(user)}','{role}')",
    )


def letter(h: Harness, recipient: str, count: int) -> None:
    """Waits until the owned Mailpit holds `count` membership letters for one address."""
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        messages = MAIL_MESSAGES(h.mailpit, deadline)
        found = [
            m for m in messages
            if m["Subject"] == LETTER_SUBJECT
            and any(t["Address"].lower() == recipient.lower() for t in m["To"])
        ]
        if len(found) >= count:
            return
        time.sleep(0.2)
    raise AssertionError("membership letter was not delivered to Mailpit")


def creation(owner: Harness) -> tuple[str, str]:
    assert owner.request("GET", "/api/v1/orgs", 200, "listOrganizations")["items"] == []
    owner.request("POST", "/api/v1/orgs", 400, "createOrganization", raw=b"{", headers={"Content-Type": "application/json"})
    for bad in ["https://evil.example", "rtl‮txt", "zero​width"]:
        failed = owner.request("POST", "/api/v1/orgs", 422, "createOrganization", {"name": bad})
        assert failed["details"]["fields"][0]["code"] == "name_forbidden_chars", failed
    owner.request("POST", "/api/v1/orgs", 422, "createOrganization", {"name": "x", "extra": 1})
    owner.request("POST", "/api/v1/orgs", 403, "createOrganization", {"name": "x"}, {"X-CSRF-Token": "bad"})
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Ａｃｍｅ team"})
    assert org["name"] == "Acme team", "NFKC on save"
    solo = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Solo"})
    owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Third"})
    owner.request("POST", "/api/v1/orgs", 429, "createOrganization", {"name": "Fourth"})
    session = owner.request("GET", "/api/session", 200, "getSession")
    assert {o["id"] for o in session["organizations"]} >= {org["id"], solo["id"]}
    return org["id"], solo["id"]


# Expected status per caller (owner, admin, viewer, outsider) and request.
MATRIX = [
    ("GET", "", None, "getOrganization", (200, 200, 200, 403)),
    ("GET", "/members", None, "listMembers", (200, 200, 200, 403)),
    ("GET", "/audit", None, "listAuditEvents", (200, 403, 403, 403)),
    ("PATCH", "", {"name": "Acme team"}, "updateOrganization", (200, 403, 403, 403)),
    ("PATCH", "/members/{viewer}", {"role": "viewer"}, "updateMemberRole", (200, 403, 403, 403)),
    ("DELETE", "/members/{outsider}", None, "removeMember", (404, 403, 403, 403)),
    ("POST", "/transfer-ownership", {"user_id": "{viewer}"}, "transferOwnership", (403, 403, 403, 403)),
]


def matrix(users: dict[str, Harness], org: str) -> None:
    """Role × operation over HTTP. The owner's transfer stops at step-up, last."""
    ids = {name: h.user_id for name, h in users.items()}
    for method, suffix, body, operation, statuses in MATRIX:
        path = f"/api/v1/orgs/{org}" + suffix.format(**ids)
        payload = json.loads(json.dumps(body).replace("{viewer}", ids["viewer"])) if body else None
        for caller, status in zip(["owner", "admin", "viewer", "outsider"], statuses):
            answer = users[caller].request(method, path, status, operation, payload)
            if status == 403:
                expected = {"outsider": "not_member", "owner": "reauth_required"}.get(caller, "insufficient_role")
                assert code(answer) == expected, (operation, caller, answer)
                if expected == "insufficient_role":
                    assert answer["details"]["required_role"] == "owner"


def roles(users: dict[str, Harness], org: str, container: str) -> None:
    owner, viewer = users["owner"], users["viewer"]
    member = f"/api/v1/orgs/{org}/members/{viewer.user_id}"
    answer = owner.request("PATCH", member, 403, "updateMemberRole", {"role": "admin"})
    assert code(answer) == "reauth_required"
    owner.request("PATCH", member, 422, "updateMemberRole", {"role": "root"})
    owner.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": PASSWORD})
    assert owner.request("PATCH", member, 200, "updateMemberRole", {"role": "admin"})["role"] == "admin"
    owner.request("PATCH", member, 200, "updateMemberRole", {"role": "viewer"})
    letter(owner, viewer.email, 1)
    transfer = f"/api/v1/orgs/{org}/transfer-ownership"
    owner.request("POST", transfer, 422, "transferOwnership", {"user_id": "usr_bad"})
    owner.request("POST", transfer, 422, "transferOwnership", {"user_id": owner.user_id})
    owner.request("POST", transfer, 404, "transferOwnership", {"user_id": users["outsider"].user_id})
    after = owner.request("POST", transfer, 200, "transferOwnership", {"user_id": users["admin"].user_id, "keep_owner_role": True})
    assert sorted(m["role"] for m in after["items"]) == ["owner", "owner", "viewer"]
    held = sql(container, "SELECT coalesce(max(registry_seq),0)+1000 FROM public.registry_hold")
    sql(container, f"INSERT INTO public.registry_hold (registry_seq,kind,user_id) VALUES ({held},'user','{uuid_of(viewer.user_id)}')")
    listed = owner.request("GET", f"/api/v1/orgs/{org}/members", 200, "listMembers")
    tomb = next(m for m in listed["items"] if m["user_id"] == viewer.user_id)
    assert tomb["user_deleted"] and tomb["email"] is None and tomb["name"] is None
    sql(container, f"DELETE FROM public.registry_hold WHERE registry_seq={held}")


def last_owner(owner: Harness, solo: str) -> None:
    me = f"/api/v1/orgs/{solo}/members/{owner.user_id}"
    assert code(owner.request("PATCH", me, 409, "updateMemberRole", {"role": "admin"})) == "last_owner"
    assert code(owner.request("DELETE", me, 409, "removeMember")) == "last_owner"


def idor(users: dict[str, Harness], org: str) -> None:
    owner, outsider = users["owner"], users["outsider"]
    foreign = outsider.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Other"})["id"]
    # A second entry in the foreign audit, so it has a page cursor to misuse.
    outsider.request("PATCH", f"/api/v1/orgs/{foreign}", 200, "updateOrganization", {"name": "Other renamed"})
    unknown = "org_01jcz9b3x4f7m2k8q6r5t0v9wy"
    for target in [foreign, unknown, "org_malformed"]:
        answer = owner.request("GET", f"/api/v1/orgs/{target}", 403, "getOrganization")
        assert code(answer) == "not_member"
        member = f"/api/v1/orgs/{target}/members/{outsider.user_id}"
        assert code(owner.request("PATCH", member, 403, "updateMemberRole", {"role": "viewer"})) == "not_member"
        assert code(owner.request("DELETE", member, 403, "removeMember")) == "not_member"
    for user in [outsider.user_id, "usr_malformed"]:
        owner.request("PATCH", f"/api/v1/orgs/{org}/members/{user}", 404, "updateMemberRole", {"role": "viewer"})
    owner.request("GET", f"/api/v1/orgs/{foreign}/audit", 403, "listAuditEvents")


def audit(users: dict[str, Harness], org: str) -> None:
    owner, outsider = users["owner"], users["outsider"]
    base = f"/api/v1/orgs/{org}/audit"
    seen: list[str] = []
    page = owner.request("GET", base + "?limit=2", 200, "listAuditEvents")
    while True:
        seen += [e["id"] for e in page["items"]]
        assert all("details" not in e for e in page["items"] if e["action"] in ("organization.created", "organization.renamed"))
        if not page["next_cursor"]:
            break
        page = owner.request("GET", base + "?limit=2&cursor=" + urllib.parse.quote(page["next_cursor"]), 200, "listAuditEvents")
    assert len(seen) == len(set(seen)) >= 4
    for query in ["?cursor=bad", "?limit=0", "?limit=101", "?other=1"]:
        owner.request("GET", base + query, 422, "listAuditEvents")
    foreign = outsider.request("GET", "/api/v1/orgs", 200, "listOrganizations")["items"][0]["id"]
    theirs = outsider.request("GET", f"/api/v1/orgs/{foreign}/audit?limit=1", 200, "listAuditEvents")
    if theirs["next_cursor"]:
        owner.request("GET", base + "?cursor=" + urllib.parse.quote(theirs["next_cursor"]), 422, "listAuditEvents")


def deleting(users: dict[str, Harness], org: str, container: str) -> None:
    owner, outsider = users["owner"], users["outsider"]
    raw = uuid_of(org)
    sql(container, f"UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id='{raw}'")
    sql(container, f"INSERT INTO public.deletion_job (kind,organization_id,state,lifecycle_seq,purge_after) VALUES ('organization','{raw}','deleting.scheduled',1,now()+interval '7 days')")
    try:
        for method, suffix, body, operation in [("GET", "", None, "getOrganization"), ("GET", "/members", None, "listMembers"), ("GET", "/audit", None, "listAuditEvents"), ("PATCH", "", {"name": "Frozen"}, "updateOrganization"), ("PATCH", f"/members/{users['admin'].user_id}", {"role": "viewer"}, "updateMemberRole")]:
            answer = owner.request(method, f"/api/v1/orgs/{org}{suffix}", 409, operation, body)
            assert code(answer) == "organization_deleting"
        assert code(outsider.request("GET", f"/api/v1/orgs/{org}", 403, "getOrganization")) == "not_member"
        listed = owner.request("GET", "/api/v1/orgs", 200, "listOrganizations")["items"]
        summary = next(o for o in listed if o["id"] == org)
        assert summary["deletion"]["state"] == "deleting.scheduled"
    finally:
        sql(container, f"DELETE FROM public.deletion_job WHERE organization_id='{raw}'")
        sql(container, f"UPDATE public.organization SET lifecycle_state='active' WHERE id='{raw}'")


def removal(users: dict[str, Harness], org: str) -> None:
    owner, admin, viewer = users["owner"], users["admin"], users["viewer"]
    owner.request("DELETE", f"/api/v1/orgs/{org}/members/{viewer.user_id}", 204, "removeMember")
    letter(owner, viewer.email, 2)
    assert code(viewer.request("GET", f"/api/v1/orgs/{org}", 403, "getOrganization")) == "not_member"
    admin.request("DELETE", f"/api/v1/orgs/{org}/members/{admin.user_id}", 204, "removeMember")
    remaining = owner.request("GET", f"/api/v1/orgs/{org}/members", 200, "listMembers")["items"]
    assert [m["user_id"] for m in remaining] == [owner.user_id]


def safe_reads(users: dict[str, Harness], org: str, container: str) -> None:
    owner = users["owner"]
    before = snapshot(container)
    for _ in range(2):
        owner.request("GET", "/api/v1/orgs", 200, "listOrganizations")
        owner.request("GET", f"/api/v1/orgs/{org}", 200, "getOrganization")
        owner.request("GET", f"/api/v1/orgs/{org}/members", 200, "listMembers")
        owner.request("GET", f"/api/v1/orgs/{org}/audit", 200, "listAuditEvents")
        owner.request("GET", "/api/session", 200, "getSession")
    assert before == snapshot(container), "safe methods changed tenancy state"


def run(base: str, mailpit: str, schema: bool, container: str, garage: str) -> set[str]:
    """Runs every tenancy scenario; returns the open tokens it saw in letters."""
    users = {name: person(base, mailpit, schema, name, i) for i, name in enumerate(["owner", "admin", "viewer", "outsider"])}
    users["owner"].request("GET", "/api/v1/orgs", 401, "listOrganizations", authenticated=False)
    org, solo = creation(users["owner"])
    join(container, org, users["admin"].user_id, "admin")
    join(container, org, users["viewer"].user_id, "viewer")
    matrix(users, org)
    safe_reads(users, org, container)
    roles(users, org, container)
    last_owner(users["owner"], solo)
    idor(users, org)
    audit(users, org)
    deleting(users, org, container)
    removal(users, org)
    invitations = runpy.run_path(str(Path(__file__).with_name("tenancy_invitations_http.py")))
    harnesses = list(users.values()) + invitations["run"](base, mailpit, schema, container, users["owner"])
    deletion = runpy.run_path(str(Path(__file__).with_name("tenancy_deletion_http.py")))
    harnesses += deletion["run"](base, mailpit, schema, container, garage)
    seen = set().union(*(h.seen for h in harnesses))
    covered = OPERATIONS | TOKEN_OPERATIONS | ACCOUNT_OPERATIONS
    assert covered <= seen, f"missing operations: {sorted(covered - seen)}"
    count = sum(h.count for h in harnesses)
    print(f"tenancy-http PASS requests={count} operations={len(covered)} schema={schema}")
    return set().union(*(h.tokens for h in harnesses))


def inventory() -> list[str]:
    """Routes, matrix and contract agree on every organization operation, role
    and step-up; the token routes are anonymous auth routes."""
    import yaml  # type: ignore[import-untyped]

    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    found = re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",\s*MethodFilter::(\w+),', (ROOT / "crates/api/src/tenancy/routes.rs").read_text())
    account = [r for r in found if r[0] in ACCOUNT_OPERATIONS]
    routes = [r for r in found if r[0] in OPERATIONS]
    matrix_source = (ROOT / "crates/control/src/authz.rs").read_text()
    rows = {name: (requirement, step) for name, requirement, step in re.findall(r'\brule\(\s*"(\w+)",\s*Requirement::(\w+(?:\(Role::\w+\))?),\s*StepUp::(\w+)', matrix_source)}
    rows |= {name: (f"AtLeast(Role::{role})", step) for name, role, step in re.findall(r'deletion_rule\(\s*"(\w+)",\s*Role::(\w+),\s*StepUp::(\w+)', matrix_source)}
    assert {name for name, *_ in routes} == OPERATIONS == set(rows) & OPERATIONS, (routes, rows)
    for name, path, method in routes:
        op = contract["paths"][path.removeprefix("/api")][method.lower()]
        assert op["operationId"] == name
        requirement, step = rows[name]
        role = {"Authenticated": "authenticated", "OwnerOrSelf": "owner-or-self"}.get(requirement) or requirement.split("::")[1].rstrip(")").lower()
        assert op["x-required-role"] == role, (name, role)
        expected_step = {"Never": (None, None), "Always": (True, None), "WhenGranting": (True, "granting-admin-or-owner")}[step]
        assert (op.get("x-step-up"), op.get("x-step-up-condition")) == expected_step, name
    source = (ROOT / "crates/api/src/tenancy/routes.rs").read_text()
    anonymous = dict(re.findall(r'anonymous\("(\w+)", "([^"]+)"\)', source))
    assert set(anonymous) == TOKEN_OPERATIONS, anonymous
    for name, path in anonymous.items():
        op = contract["paths"][path.removeprefix("/api")]["post"]
        assert op["operationId"] == name and op["x-required-role"] == "anonymous", name
    assert [(n, p, m) for n, p, m in account] == [("deleteMe", "/api/me", "DELETE")], account
    delete_me = contract["paths"]["/me"]["delete"]
    assert delete_me["operationId"] == "deleteMe" and delete_me["x-required-role"] == "authenticated"
    assert delete_me.get("x-step-up") is True
    print(f"tenancy-inventory PASS operations={len(routes)} token={len(anonymous)} account={len(account)}")
    return sorted(OPERATIONS | TOKEN_OPERATIONS)


if __name__ == "__main__":
    inventory()
