#!/usr/bin/env python3
"""Invitation HTTP scenarios (ticket 1-05 part A2) against the owned auth fixture.

Called by tenancy_http.run on the same API, database and Mailpit. Covers every
A2 operation with OpenAPI validation: the owner-only matrix, step-up, letters
in Mailpit, lookup and acceptance by new and signed-in users, the same answer
for unknown, expired and revoked tokens, resend rotation, IDOR, the deleting
freeze, GET safety, getSession against listOrganizations and 503 on outage.
"""
from __future__ import annotations

import json
import re
import runpy
import time
import urllib.request
from pathlib import Path
from typing import Any

TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
MAIL_MESSAGES = runpy.run_path(str(Path(__file__).with_name("mailpit_pages.py")))["messages"]
AUTH = TENANCY["AUTH"]
Harness = TENANCY["Harness"]
person, sql, uuid_of, code = TENANCY["person"], TENANCY["sql"], TENANCY["uuid_of"], TENANCY["code"]
PASSWORD = TENANCY["PASSWORD"]
SUBJECT = "You are invited to a Metrilark organization"
LOOKUP, ACCEPT = "/api/auth/invitations/lookup", "/api/auth/invitations/accept"


def letters(h: Harness, recipient: str, deadline: float | None = None) -> list[dict[str, Any]]:
    """Invitation letters to one address in the owned Mailpit, newest first."""
    messages = MAIL_MESSAGES(h.mailpit, deadline)
    return [
        m for m in messages
        if m["Subject"] == SUBJECT and any(t["Address"].lower() == recipient.lower() for t in m["To"])
    ]


def invitation_token(h: Harness, recipient: str, count: int = 1) -> tuple[str, str]:
    """Waits for the `count`-th letter to the address; returns its token and text."""
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        found = letters(h, recipient, deadline)
        if len(found) >= count:
            with urllib.request.urlopen(h.mailpit + "/api/v1/message/" + found[0]["ID"], timeout=3) as response:
                text = json.load(response)["Text"]
            match = re.search(r"/invite#t=([A-Za-z0-9_-]{43})", text)
            assert match, "invitation letter without its link"
            h.tokens.add(match[1])
            return match[1], text
        time.sleep(0.2)
    raise AssertionError("invitation letter was not delivered to Mailpit")


def address(label: str) -> str:
    return f"tenancy-guest-{label}-{time.time_ns()}@example.test"


def invite(owner: Harness, org: str, email: str, role: str = "viewer", status: int = 201) -> Any:
    return owner.request("POST", f"/api/v1/orgs/{org}/invitations", status, "createInvitation", {"email": email, "role": role})


def lookup(h: Harness, token: str, status: int = 200) -> Any:
    return h.request("POST", LOOKUP, status, "lookupInvitation", {"token": token}, authenticated=False)


def matrix(users: dict[str, Harness], org: str, pending: str) -> None:
    """Admin, viewer and outsider are refused every A2 operation; the owner's
    successes are the rest of the scenario."""
    base = f"/api/v1/orgs/{org}/invitations"
    calls = [
        ("GET", base, None, "listInvitations"),
        ("POST", base, {"email": address("matrix"), "role": "viewer"}, "createInvitation"),
        ("POST", f"{base}/{pending}/resend", None, "resendInvitation"),
        ("DELETE", f"{base}/{pending}", None, "revokeInvitation"),
    ]
    for caller, expected in [("admin", "insufficient_role"), ("viewer", "insufficient_role"), ("outsider", "not_member")]:
        for method, path, body, operation in calls:
            answer = users[caller].request(method, path, 403, operation, body)
            assert code(answer) == expected, (caller, operation, answer)


def create_rules(owner: Harness, org: str, guest: str) -> dict[str, Any]:
    base = f"/api/v1/orgs/{org}/invitations"
    for body, field in [({"email": "not-an-address", "role": "viewer"}, "email_invalid"), ({"email": guest, "role": "root"}, "invalid")]:
        failed = owner.request("POST", base, 422, "createInvitation", body)
        assert failed["details"]["fields"][0]["code"] == field, failed
    owner.request("POST", base, 422, "createInvitation", {"email": guest, "role": "viewer", "message": "hi"})
    assert code(invite(owner, org, address("admin"), "admin", 403)) == "reauth_required"
    created = invite(owner, org, guest)
    assert (created["state"], created["delivery"], created["email"]) == ("pending", "queued", guest)
    assert code(invite(owner, org, guest.upper(), status=409)) == "already_exists"
    owner.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": PASSWORD})
    assert invite(owner, org, address("admin"), "admin")["role"] == "admin"
    return created


def letter_and_new_user(owner: Harness, guest: Harness, org: str, email: str) -> None:
    token, text = invitation_token(owner, email)
    assert '"Invite team" (name set by a user)' in text and owner.email in text, text
    seen = lookup(guest, token)
    assert (seen["organization_name"], seen["email"], seen["account_exists"]) == ("Invite team", email, False)
    guest.request("POST", ACCEPT, 422, "acceptInvitation", {"token": token}, authenticated=False)
    session = guest.request("POST", ACCEPT, 200, "acceptInvitation", {"token": token, "password": PASSWORD})
    assert guest.last_headers.get("set-cookie", "").startswith("__Host-mlk_session="), "anonymous acceptance creates a session"
    assert guest.cookie, "a new user leaves with a session"
    assert [o["id"] for o in session["organizations"]] == [org]
    assert code(lookup(guest, token, 422)) == "token_invalid"


def dead_tokens_alike(owner: Harness, guest: Harness, org: str, container: str) -> None:
    revoked_email, expired_email = address("revoked"), address("expired")
    revoked = invite(owner, org, revoked_email)
    expired = invite(owner, org, expired_email)
    revoked_token, _ = invitation_token(owner, revoked_email)
    expired_token, _ = invitation_token(owner, expired_email)
    owner.request("DELETE", f"/api/v1/orgs/{org}/invitations/{revoked['id']}", 204, "revokeInvitation")
    assert code(owner.request("DELETE", f"/api/v1/orgs/{org}/invitations/{revoked['id']}", 409, "revokeInvitation")) == "invalid_state"
    sql(container, f"UPDATE public.invitation SET expires_at=now()-interval '1 second' WHERE id='{uuid_of(expired['id'])}'")
    answers = [lookup(guest, token, 422) for token in (AUTH["FAKE_TOKEN"], revoked_token, expired_token)]
    assert all(AUTH["same_answer"](answers[0], other) for other in answers[1:]), answers
    listed = owner.request("GET", f"/api/v1/orgs/{org}/invitations", 200, "listInvitations")["items"]
    states = {i["id"]: i["state"] for i in listed}
    assert (states[revoked["id"]], states[expired["id"]]) == ("revoked", "expired")


def existing_users(owner: Harness, joiner: Harness, stranger: Harness, guest: Harness, org: str) -> None:
    invited = invite(owner, org, joiner.email)
    token, _ = invitation_token(owner, joiner.email)
    assert lookup(guest, token)["account_exists"] is True
    anonymous = guest.request("POST", ACCEPT, 409, "acceptInvitation", {"token": token, "password": PASSWORD}, authenticated=False)
    assert code(anonymous) == "login_required"
    assert code(stranger.request("POST", ACCEPT, 403, "acceptInvitation", {"token": token})) == "invitation_email_mismatch"
    joiner.request("POST", ACCEPT, 422, "acceptInvitation", {"token": token, "password": PASSWORD})
    session = joiner.request("POST", ACCEPT, 200, "acceptInvitation", {"token": token})
    assert "set-cookie" not in joiner.last_headers, "signed-in acceptance keeps its session"
    assert org in [o["id"] for o in session["organizations"]]
    again = owner.request("GET", f"/api/v1/orgs/{org}/invitations", 200, "listInvitations")["items"]
    assert next(i for i in again if i["id"] == invited["id"])["state"] == "accepted"
    invite(owner, org, joiner.email)
    token, _ = invitation_token(owner, joiner.email, 2)
    assert code(joiner.request("POST", ACCEPT, 409, "acceptInvitation", {"token": token})) == "already_exists"
    assert code(lookup(guest, token, 422)) == "token_invalid"


def resend(owner: Harness, guest: Harness, org: str, container: str) -> None:
    email = address("resend")
    created = invite(owner, org, email)
    first, _ = invitation_token(owner, email)
    path = f"/api/v1/orgs/{org}/invitations/{created['id']}/resend"
    early = owner.request("POST", path, 429, "resendInvitation")
    assert (code(early), early["scope"]) == ("rate_limited", "invitation")
    sql(container, f"UPDATE public.notification_outbox SET created_at=created_at-interval '2 hours' WHERE invitation_id='{uuid_of(created['id'])}'")
    assert owner.request("POST", path, 202, "resendInvitation")["delivery"] == "queued"
    second, _ = invitation_token(owner, email, 2)
    assert second != first
    lookup(guest, second)
    assert code(lookup(guest, first, 422)) == "token_invalid", "the resent letter's token replaces the first"


def idor(owner: Harness, outsider: Harness, org: str) -> None:
    foreign = outsider.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Foreign invites"})["id"]
    theirs = invite(outsider, foreign, address("foreign"))["id"]
    for path, method, operation in [(f"/{theirs}", "DELETE", "revokeInvitation"), (f"/{theirs}/resend", "POST", "resendInvitation"), ("/inv_malformed", "DELETE", "revokeInvitation")]:
        assert code(owner.request(method, f"/api/v1/orgs/{org}/invitations{path}", 404, operation)) == "not_found"
        answer = owner.request(method, f"/api/v1/orgs/{foreign}/invitations{path}", 403, operation)
        assert code(answer) == "not_member"
    assert code(owner.request("GET", f"/api/v1/orgs/{foreign}/invitations", 403, "listInvitations")) == "not_member"
    listed = outsider.request("GET", f"/api/v1/orgs/{foreign}/invitations", 200, "listInvitations")["items"]
    assert [i["state"] for i in listed] == ["pending"]


def pending_survive_closed_history(owner: Harness, container: str) -> None:
    """More than a full page of newer closed rows cannot displace live invitations."""
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Invitation history"})["id"]
    raw = uuid_of(org)
    inviter = uuid_of(owner.user_id)
    sql(container, f"""INSERT INTO public.invitation
      (organization_id,email,email_canonical,role,state,invited_by,created_at,closed_at)
      SELECT '{raw}', 'closed-'||n||'@example.test', 'closed-'||n||'@example.test',
        'viewer','revoked','{inviter}',now()-interval '1 day',now()-n*interval '1 second'
      FROM generate_series(1,510) AS n;
      INSERT INTO public.invitation
      (organization_id,email,email_canonical,role,invited_by,created_at)
      SELECT '{raw}', 'pending-'||n||'@example.test', 'pending-'||n||'@example.test',
        'viewer','{inviter}',now()-interval '2 days' FROM generate_series(1,3) AS n""")
    listed = owner.request("GET", f"/api/v1/orgs/{org}/invitations", 200, "listInvitations")["items"]
    assert len(listed) == 500
    assert [i["state"] for i in listed[:3]] == ["pending"] * 3
    assert {i["email"] for i in listed[:3]} == {f"pending-{n}@example.test" for n in range(1,4)}
    assert [i["email"] for i in listed[3:]] == [f"closed-{n}@example.test" for n in range(1,498)]


def deleting(owner: Harness, org: str, container: str) -> None:
    raw = uuid_of(org)
    sql(container, f"UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id='{raw}'")
    try:
        assert code(invite(owner, org, address("frozen"), status=409)) == "organization_deleting"
        frozen = owner.request("GET", f"/api/v1/orgs/{org}/invitations", 409, "listInvitations")
        assert code(frozen) == "organization_deleting"
    finally:
        sql(container, f"UPDATE public.organization SET lifecycle_state='active' WHERE id='{raw}'")


def state_digest(container: str) -> str:
    return sql(container, """SELECT md5(string_agg(x, '' ORDER BY x)) FROM (
      SELECT to_jsonb(i)::text AS x FROM public.invitation i UNION ALL
      SELECT to_jsonb(t)::text FROM public.one_time_token t WHERE t.kind='invitation' UNION ALL
      SELECT to_jsonb(m)::text FROM public.membership m UNION ALL
      SELECT to_jsonb(a)::text FROM public.audit_event a) t""")


def settle(container: str) -> None:
    """Waits until the worker has finished every invitation letter it may send."""
    deadline = time.monotonic() + 35
    busy = "SELECT count(*) FROM public.notification_outbox WHERE kind='invitation' AND state IN ('pending','sending')"
    while sql(container, busy) != "0":
        assert time.monotonic() < deadline, "invitation letters did not settle"
        time.sleep(0.2)


def same_organizations(h: Harness) -> None:
    """getSession lists the same organizations, in the same order and shape,
    as listOrganizations."""
    listed = h.request("GET", "/api/v1/orgs", 200, "listOrganizations")["items"]
    session = h.request("GET", "/api/session", 200, "getSession")["organizations"]
    assert len(listed) >= 2 and session == listed, "getSession and listOrganizations differ"


def safe_reads(owner: Harness, guest: Harness, org: str, container: str) -> None:
    """GET and the anonymous lookup change nothing."""
    token, _ = invitation_token(owner, invite(owner, org, address("safe"))["email"])
    settle(container)
    before = state_digest(container)
    for _ in range(2):
        owner.request("GET", f"/api/v1/orgs/{org}/invitations", 200, "listInvitations")
        lookup(guest, token)
    assert before == state_digest(container), "safe reads changed invitation state"


def outage(owner: Harness, guest: Harness, org: str, container: str) -> None:
    """A closed database gives 503 with Retry-After on tenancy and token routes."""
    AUTH["database_open"](container, False)
    try:
        calls = [
            ("GET", "/api/v1/orgs", None, "listOrganizations", owner),
            ("GET", f"/api/v1/orgs/{org}/members", None, "listMembers", owner),
            ("POST", f"/api/v1/orgs/{org}/invitations", {"email": address("outage"), "role": "viewer"}, "createInvitation", owner),
            ("POST", LOOKUP, {"token": AUTH["FAKE_TOKEN"]}, "lookupInvitation", guest),
            ("POST", ACCEPT, {"token": AUTH["FAKE_TOKEN"], "password": PASSWORD}, "acceptInvitation", guest),
        ]
        for method, path, body, operation, caller in calls:
            caller.request(method, path, 503, operation, body, authenticated=caller is owner)
            assert 1 <= int(caller.last_headers["retry-after"]) <= 300, operation
    finally:
        AUTH["database_open"](container, True)
    owner.request("GET", "/api/v1/orgs", 200, "listOrganizations")


def run(base: str, mailpit: str, schema: bool, container: str, veteran: Harness) -> list[Harness]:
    names = ["owner", "admin", "viewer", "outsider", "joiner", "stranger"]
    users = {name: person(base, mailpit, schema, f"inv-{name}", 10 + i) for i, name in enumerate(names)}
    owner = users["owner"]
    guest = Harness(base, mailpit, schema, "100.64.30.1")
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Invite team"})["id"]
    second = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Invite second"})["id"]
    TENANCY["join"](container, org, users["admin"].user_id, "admin")
    TENANCY["join"](container, org, users["viewer"].user_id, "viewer")
    guest_email = address("new")
    created = create_rules(owner, org, guest_email)
    matrix(users, org, created["id"])
    letter_and_new_user(owner, guest, org, guest_email)
    lookup_guest = Harness(base, mailpit, schema, "100.64.31.1")
    dead_tokens_alike(owner, lookup_guest, org, container)
    existing_users(owner, users["joiner"], users["stranger"], lookup_guest, org)
    resend(owner, lookup_guest, second, container)
    idor(owner, users["outsider"], org)
    pending_survive_closed_history(owner, container)
    deleting(owner, org, container)
    safe_reads(owner, lookup_guest, second, container)
    same_organizations(owner)
    same_organizations(veteran)
    outage(owner, lookup_guest, org, container)
    return [*users.values(), guest, lookup_guest]
