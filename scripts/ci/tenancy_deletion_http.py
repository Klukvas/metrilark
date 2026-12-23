#!/usr/bin/env python3
"""Deletion HTTP scenarios (ticket 1-05 part B) against the owned auth fixture.

Called by tenancy_http.run on the same API, database, Mailpit and Garage.
Covers the four organization deletion operations and deleteMe with OpenAPI
validation: role × operation, IDOR, step-up, the repeated request, the freeze,
letters in Mailpit, a cancel that cannot reach the copy (Garage paused: 503
with Retry-After, `cancel_pending_at`), a cancel after the fence, and account
deletion with sole_owner, the cleared cookie and the letter to the old address.

deleteMe is never fuzzed: it would delete the fuzzer's own account, as logout
would end its session (auth_ci.py); these scenarios cover it instead.
"""
from __future__ import annotations

import runpy
import subprocess
import time
from pathlib import Path
from typing import Any

TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
MAIL_MESSAGES = runpy.run_path(str(Path(__file__).with_name("mailpit_pages.py")))["messages"]
Harness = TENANCY["Harness"]
person, sql, uuid_of, code = TENANCY["person"], TENANCY["sql"], TENANCY["uuid_of"], TENANCY["code"]
PASSWORD = TENANCY["PASSWORD"]
DELETION_SUBJECT = "Metrilark organization deletion"
ACCOUNT_SUBJECT = "Your Metrilark account was deleted"


def mail(h: Harness, subject: str, recipient: str) -> None:
    """Waits until the owned Mailpit holds a letter with the subject for the address."""
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        messages = MAIL_MESSAGES(h.mailpit, deadline)
        if any(m["Subject"] == subject and any(t["Address"].lower() == recipient.lower() for t in m["To"]) for m in messages):
            return
        time.sleep(0.2)
    raise AssertionError(f"no '{subject}' letter for the address in Mailpit")


def reauth(h: Harness) -> None:
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": PASSWORD})


# Expected status per caller (owner without step-up, admin, viewer, outsider)
# while the organization is active.
MATRIX = [
    ("POST", "/deletion", "requestOrganizationDeletion", (403, 403, 403, 403)),
    ("GET", "/deletion", "getOrganizationDeletion", (404, 404, 404, 403)),
    ("DELETE", "/deletion", "cancelOrganizationDeletion", (409, 403, 403, 403)),
    ("POST", "/keep-data", "keepOrganizationData", (200, 403, 403, 403)),
]


def matrix(users: dict[str, Harness], org: str) -> None:
    for method, suffix, operation, statuses in MATRIX:
        for caller, status in zip(["owner", "admin", "viewer", "outsider"], statuses):
            answer = users[caller].request(method, f"/api/v1/orgs/{org}{suffix}", status, operation)
            if status == 403:
                expected = {"outsider": "not_member", "owner": "reauth_required"}.get(caller, "insufficient_role")
                assert code(answer) == expected, (operation, caller, answer)
            if status == 409:
                assert code(answer) == "invalid_lifecycle_state", answer
            if status == 200:
                assert answer["data_kept_at"] and answer["cancel_at_period_end"] is False, answer


def request_and_freeze(users: dict[str, Harness], org: str) -> dict[str, Any]:
    owner, viewer = users["owner"], users["viewer"]
    reauth(owner)
    base = f"/api/v1/orgs/{org}"
    created = owner.request("POST", base + "/deletion", 202, "requestOrganizationDeletion")
    assert created["state"] == "deleting.scheduled" and created["target"]["id"] == org
    assert created["requested_by"]["user_id"] == owner.user_id
    assert created["live_purge_deadline"] is None and created["backups_expire_by"] is None
    again = owner.request("POST", base + "/deletion", 200, "requestOrganizationDeletion")
    assert again["requested_at"] == created["requested_at"]
    assert viewer.request("GET", base + "/deletion", 200, "getOrganizationDeletion")["purge_after"] == created["purge_after"]
    assert code(owner.request("GET", base, 409, "getOrganization")) == "organization_deleting"
    assert code(owner.request("POST", base + "/keep-data", 409, "keepOrganizationData")) == "organization_deleting"
    member = f"{base}/members/{viewer.user_id}"
    assert code(owner.request("PATCH", member, 409, "updateMemberRole", {"role": "admin"})) == "organization_deleting"
    assert code(users["admin"].request("DELETE", base + "/deletion", 403, "cancelOrganizationDeletion")) == "insufficient_role"
    for who in ("owner", "admin"):
        mail(owner, DELETION_SUBJECT, users[who].email)
    return created


def cancel_through_outage(owner: Harness, org: str, garage: str) -> None:
    """A paused Garage answers nothing: the cancel times out, rolls back and
    pushes the fence; with Garage back the same cancel goes through."""
    base = f"/api/v1/orgs/{org}/deletion"
    subprocess.run(["docker", "pause", garage], check=True, capture_output=True)
    try:
        started = time.monotonic()
        failed = owner.request("DELETE", base, 503, "cancelOrganizationDeletion")
        assert code(failed) == "temporarily_unavailable" and "retry-after" in owner.last_headers
        assert time.monotonic() - started < 8, "the PUT budget is 5 s"
    finally:
        subprocess.run(["docker", "unpause", garage], check=True, capture_output=True)
    pending = owner.request("GET", base, 200, "getOrganizationDeletion")
    assert pending["state"] == "deleting.scheduled" and pending["cancel_pending_at"], pending
    done = owner.request("DELETE", base, 200, "cancelOrganizationDeletion")
    assert done["state"] == "active" and done["cancel_pending_at"] is None
    owner.request("GET", base, 404, "getOrganizationDeletion")
    owner.request("GET", f"/api/v1/orgs/{org}", 200, "getOrganization")
    mail(owner, DELETION_SUBJECT, owner.email)


def after_fence(owner: Harness, container: str) -> None:
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Fenced"})["id"]
    reauth(owner)
    owner.request("POST", f"/api/v1/orgs/{org}/deletion", 202, "requestOrganizationDeletion")
    sql(container, f"UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=now() WHERE organization_id='{uuid_of(org)}'")
    answer = owner.request("DELETE", f"/api/v1/orgs/{org}/deletion", 409, "cancelOrganizationDeletion")
    assert code(answer) == "deletion_not_cancellable"
    shown = owner.request("GET", f"/api/v1/orgs/{org}/deletion", 200, "getOrganizationDeletion")
    assert shown["live_purge_deadline"] and shown["backups_expire_by"] is None


def idor(owner: Harness, outsider: Harness) -> None:
    foreign = outsider.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Not yours"})["id"]
    reauth(owner)
    for target in [foreign, "org_01jcz9b3x4f7m2k8q6r5t0v9wy", "org_malformed"]:
        for method, suffix, operation in [("POST", "/deletion", "requestOrganizationDeletion"), ("GET", "/deletion", "getOrganizationDeletion"), ("DELETE", "/deletion", "cancelOrganizationDeletion"), ("POST", "/keep-data", "keepOrganizationData")]:
            answer = owner.request(method, f"/api/v1/orgs/{target}{suffix}", 403, operation)
            assert code(answer) == "not_member", (operation, target)


def delete_me(base: str, mailpit: str, schema: bool, owner: Harness, org: str, container: str) -> Harness:
    sole = person(base, mailpit, schema, "del-sole", 58)
    mine = sole.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Mine"})["id"]
    assert code(sole.request("DELETE", "/api/me", 403, "deleteMe")) == "reauth_required"
    reauth(sole)
    blocked = sole.request("DELETE", "/api/me", 409, "deleteMe")
    assert code(blocked) == "sole_owner" and blocked["details"]["organizations"] == [mine], blocked
    leaving = person(base, mailpit, schema, "del-leaving", 59)
    TENANCY["join"](container, org, leaving.user_id, "viewer")
    reauth(leaving)
    leaving.request("DELETE", "/api/me", 204, "deleteMe")
    assert leaving.last_headers.get("clear-site-data") == '"cache", "storage"'
    assert leaving.cookie == "__Host-mlk_session=", "cookie cleared"
    leaving.request("GET", "/api/me", 401, "getMe")
    mail(owner, ACCOUNT_SUBJECT, leaving.email)
    members = owner.request("GET", f"/api/v1/orgs/{org}/members", 200, "listMembers")["items"]
    assert leaving.user_id not in [m["user_id"] for m in members]
    return sole


def run(base: str, mailpit: str, schema: bool, container: str, garage: str) -> list[Harness]:
    names = ["owner", "admin", "viewer", "outsider"]
    users = {name: person(base, mailpit, schema, f"del-{name}", 50 + i) for i, name in enumerate(names)}
    owner = users["owner"]
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Deletion team"})["id"]
    TENANCY["join"](container, org, users["admin"].user_id, "admin")
    TENANCY["join"](container, org, users["viewer"].user_id, "viewer")
    matrix(users, org)
    request_and_freeze(users, org)
    cancel_through_outage(owner, org, garage)
    after_fence(owner, container)
    idor(owner, users["outsider"])
    sole = delete_me(base, mailpit, schema, owner, org, container)
    return [*users.values(), sole]
