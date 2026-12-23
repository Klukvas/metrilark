"""HTTP proof of per-user flags; SQL seeds only address-budget/clock fixtures."""
from __future__ import annotations

import json
import re
import time
from datetime import datetime
from typing import Any

FIELDS = {"id", "email", "name", "created_at", "trial_available", "email_change_pending"}
STATES = {"active", "deleting.scheduled", "deleting.fenced", "deleting.purging", "deleting.verifying", "deleted"}


def timestamp(value: Any) -> None:
    assert isinstance(value, str), "session date-time must be a string"
    assert datetime.fromisoformat(value.replace("Z", "+00:00")).tzinfo is not None, "session date-time must include timezone"


def typed_id(value: Any, prefix: str) -> None:
    assert isinstance(value, str) and re.fullmatch(prefix + r"_[0-7][0-9a-hjkmnp-tv-z]{25}", value), "session typed identifier outside contract"


def validate_user(value: Any) -> None:
    assert isinstance(value, dict), "CurrentUser must be an object"
    assert {"id", "email", "created_at", "trial_available", "email_change_pending"} <= set(value) <= FIELDS, "CurrentUser required/closed shape differs"
    assert type(value["trial_available"]) is bool, "trial_available is not boolean"
    assert type(value["email_change_pending"]) is bool, "email_change_pending is not boolean"
    typed_id(value["id"], "usr")
    assert isinstance(value["email"], str), "CurrentUser email must be a string"
    assert value.get("name") is None or isinstance(value["name"], str) and len(value["name"]) <= 100, "CurrentUser name outside contract"
    timestamp(value["created_at"])


def validate_session(value: Any) -> None:
    assert isinstance(value, dict) and set(value) == {"user", "csrf_token", "authz_version", "session", "organizations"}, "CurrentSession required/closed shape differs"
    validate_user(value["user"])
    assert isinstance(value["csrf_token"], str), "CurrentSession CSRF must be a string"
    assert type(value["authz_version"]) is int and value["authz_version"] >= 0, "CurrentSession authz_version outside contract"
    session = value["session"]
    required = {"id", "created_at", "idle_expires_at", "absolute_expires_at"}
    assert isinstance(session, dict) and required <= set(session) <= required | {"reauth_valid_until"}, "CurrentSession.session required/closed shape differs"
    typed_id(session["id"], "ses")
    for field in required - {"id"}:
        timestamp(session[field])
    if session.get("reauth_valid_until") is not None:
        timestamp(session["reauth_valid_until"])
    organizations = value["organizations"]
    assert isinstance(organizations, list) and len(organizations) <= 100, "CurrentSession organizations outside contract"
    for organization in organizations:
        assert isinstance(organization, dict) and set(organization) == {"id", "name", "role", "lifecycle_state", "deletion", "registry_hold"}, "OrganizationSummary required/closed shape differs"
        typed_id(organization["id"], "org")
        assert isinstance(organization["name"], str) and organization["role"] in {"owner", "admin", "viewer"}, "OrganizationSummary name/role outside contract"
        assert organization["lifecycle_state"] in STATES, "OrganizationSummary lifecycle state outside contract"
        deletion = organization["deletion"]
        if deletion is not None:
            assert isinstance(deletion, dict) and {"state", "requested_at", "purge_after"} <= set(deletion) <= {"state", "requested_at", "purge_after", "cancel_pending_at"}, "DeletionSummary required/closed shape differs"
            assert deletion["state"] in STATES, "DeletionSummary state outside contract"
            for field in ("requested_at", "purge_after"):
                timestamp(deletion[field])
            if deletion.get("cancel_pending_at") is not None:
                timestamp(deletion["cancel_pending_at"])
        hold = organization["registry_hold"]
        if hold is not None:
            assert isinstance(hold, dict) and set(hold) == {"held_at"}, "RegistryHoldInfo required/closed shape differs"
            timestamp(hold["held_at"])


def read(client: Any, support: dict[str, Any], forbidden: tuple[str, ...] = ()) -> dict[str, Any]:
    user = client.request("GET", "/api/me", 200, "getMe")
    validate_user(user)
    session = client.request("GET", "/api/session", 200, "getSession")
    validate_session(session)
    assert session["user"] == user, "session/me CurrentUser coherence differs"
    support["assert_equal"]((user["id"], user["email"]), (client.user_id, client.email), "CurrentUser actor binding")
    normalized = json.dumps(session, ensure_ascii=False)
    assert all(marker not in normalized for marker in forbidden), "CurrentSession leaked foreign identity/organization canary"
    return session


def expect(users: tuple[Any, Any], baselines: tuple[dict[str, Any], dict[str, Any]], support: dict[str, Any],
           forbidden: tuple[tuple[str, ...], tuple[str, ...]] = ((), ())) -> None:
    for client, expected, markers in zip(users, baselines, forbidden):
        assert read(client, support, markers) == expected, "full per-user CurrentSession changed across actors"


def trial(fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    actors = (fixture["users"]["outsider"], fixture["users"]["bviewer"])

    def probe() -> str:
        baselines = tuple(read(actor, support) for actor in actors)
        assert all(session["user"]["trial_available"] is True for session in baselines), "unused actors must have trial available"
        for index, actor in enumerate(actors):
            created = actor.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": f"Gate first trial {index} {time.time_ns()}"})
            current = read(actor, support)
            assert current["user"] == {**baselines[index]["user"], "trial_available": False}, "first organization changed unexpected CurrentUser fields"
            previous_ids = {org["id"] for org in baselines[index]["organizations"]}
            assert {org["id"] for org in current["organizations"]} == previous_ids | {created["id"]}, "first organization missing/foreign organization appeared"
            assert current["authz_version"] >= baselines[index]["authz_version"], "own organization creation decreased authz_version"
            assert read(actors[1 - index], support) == baselines[1 - index], "other actor's full CurrentSession changed during first organization creation"
            baselines = tuple(current if position == index else session for position, session in enumerate(baselines))
        return "Two fresh unused actors: true before own first HTTP org creation, false after; peer full CurrentSession/CSRF/session/organizations unchanged"

    evidence.check("flags.trial-first-org", "independent user trial flags change only after their own first HTTP organization creation",
                   probe, "CurrentUser.trial_available; createOrganization", "outsider and B viewer GET me/session → each POST first org → compare both users")


def pending(stack: Any, fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    actors = (fixture["users"]["owner"], fixture["users"]["bowner"])
    seed_actor = fixture["uid"](fixture["users"]["outsider"].user_id)
    for index, actor in enumerate(actors):
        name = f"Gate user flag canary {index} {time.time_ns()}"
        support["REDACTOR"].remember(name, "canary_secret")
        actor.request("PATCH", "/api/me", 200, "updateMe", {"name": name})
        fixture["a" if index == 0 else "b"]["markers"].append(name)
    for index, actor in enumerate(actors):
        other = actors[1 - index]
        destination = f"gate-free-{index}-{time.time_ns()}@example.test"
        support["REDACTOR"].remember({"email": destination})
        user_id = fixture["uid"](actor.user_id)
        actor.seed_stepup()

        def probe(client: Any = actor, peer: Any = other, address: str = destination, uid: str = user_id) -> str:
            pair = (client, peer)
            foreign_resources = fixture["b" if index == 0 else "a"]
            own_resources = fixture["a" if index == 0 else "b"]
            markers = (tuple([*foreign_resources["markers"], foreign_resources["session_id"], peer.csrf, peer.cookie]),
                       tuple([*own_resources["markers"], own_resources["session_id"], client.csrf, client.cookie]))
            initial = tuple(read(person, support, forbidden) for person, forbidden in zip(pair, markers))
            assert initial[0]["user"]["email_change_pending"] is False and initial[1]["user"]["email_change_pending"] is False
            source = ""
            for kind, target in (("free", address), ("occupied", peer.email), ("address-budget-exhausted", address)):
                if kind == "address-budget-exhausted":
                    # SEEDED budget only: exact HMAC copied from the actual free
                    # HTTP request, owned third actor avoids user-request budget.
                    stack.sql(f"""INSERT INTO public.notification_outbox(kind,user_id,email_change_seq,recipient_limit_hmac,state,created_at,sent_at)
                      SELECT kind,'{seed_actor}',email_change_seq,recipient_limit_hmac,'sent',now()-interval '1 minute',now()
                      FROM public.notification_outbox CROSS JOIN generate_series(1,3) WHERE id='{source}';""")
                accepted = client.request("POST", "/api/me/email", 202, "requestEmailChange", {"email": target})
                support["assert_equal"](accepted, {"status": "accepted"}, "free/occupied/exhausted accepted body must be identical")
                expected = ({**initial[0], "user": {**initial[0]["user"], "email_change_pending": True}}, initial[1])
                expect(pair, expected, support, markers)
                row = stack.sql(f"""SELECT id FROM public.notification_outbox WHERE user_id='{uid}' AND kind='email_change.confirm'
                    AND email_change_seq=(SELECT email_change_seq FROM public.\"user\" WHERE id='{uid}') ORDER BY created_at DESC LIMIT 1;""")
                assert row, "accepted request did not leave current-generation outbox evidence"
                if kind == "free":
                    source = row
                    stack.wait_outbox_quiet()
                    expect(pair, expected, support, markers)  # sent is still pending.
                else:
                    support["assert_equal"](stack.sql(f"SELECT state FROM public.notification_outbox WHERE id='{row}';"), "cancelled", "silent target rejection fixture")
                client.request("DELETE", "/api/me/email", 204, "cancelEmailChange")
                expect(pair, initial, support, markers)
                # The same actual request row demonstrates current-generation
                # and one-hour boundaries without inventing a handler transition.
                if kind == "free":
                    stack.sql(f"UPDATE public.notification_outbox SET email_change_seq=(SELECT email_change_seq FROM public.\"user\" WHERE id='{uid}') WHERE id='{row}';")
                    expect(pair, expected, support, markers)
                    stack.sql(f"UPDATE public.notification_outbox SET created_at=now()-interval '61 minutes' WHERE id='{row}';")
                    expect(pair, initial, support, markers)
            return "Free/occupied/exhausted all return closed202 and pending=true, cancel clears; sent/cancelled rows count; seeded seq/one-hour boundary read by HTTP; peer identity/flags unchanged"

        evidence.check(f"flags.pending.{index}", "per-user pending on current seq outbox ANY state younger than 1h; no target-address oracle",
                       probe, "CurrentUser.email_change_pending; ADR-0003 §8", "A then B HTTP request free/occupied/seeded-budget-exhausted → me/session → cancel; cross-user canaries")
