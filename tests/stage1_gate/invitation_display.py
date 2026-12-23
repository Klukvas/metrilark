"""Exact shared UTS-46/UTS-39 vectors; no Python IDNA approximation."""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any


def vectors() -> list[dict[str, str]]:
    root = Path(__file__).resolve().parents[2]
    return json.loads((root / "docs/contracts/fixtures/vectors/auth.json").read_text())["email_display"]


def validate(value: Any, *, lookup: bool = False) -> None:
    required = {"organization_name", "role", "email", "email_display", "expires_at", "account_exists"} if lookup else {
        "id", "email", "email_display", "role", "state", "delivery", "created_at", "expires_at"}
    allowed = required if lookup else required | {"invited_by"}
    assert isinstance(value, dict) and required <= set(value) <= allowed, "Invitation required/closed DTO differs"
    email, display = value["email"], value["email_display"]
    assert (email is None) == (display is None), "Invitation retention email/display null coherence differs"
    if email is not None:
        assert isinstance(email, str) and isinstance(display, str), "Invitation forms must be strings"
        assert email.split("@")[0] == display.split("@")[0], "Invitation display changed local part"
    if lookup:
        assert email is not None and type(value["account_exists"]) is bool, "Live lookup must have both address forms"
    else:
        assert value["role"] in {"owner", "admin", "viewer"}, "Invitation role outside contract"
        assert value["state"] in {"pending", "accepted", "expired", "revoked"}, "Invitation state outside contract"
        assert value["delivery"] in {"queued", "sent", "failed"}, "Invitation exposes delivery reason"


def validate_denied(response: Any, forbidden: tuple[str, ...]) -> None:
    body = response.payload
    assert isinstance(body, dict) and {"code", "message", "request_id"} <= set(body) <= {"code", "message", "request_id", "details"}, "Invitation denial Error must be closed"
    if "details" in body:
        assert isinstance(body["details"], dict) and set(body["details"]) <= {"required_role"}, "Invitation denial details outside contract"
        if "required_role" in body["details"]:
            assert body["details"]["required_role"] == "owner", "Invitation denial role differs"
    # Parse first: raw substring checks alone miss JSON-escaped Unicode forms.
    normalized = json.dumps(body, ensure_ascii=False)
    assert "email_display" not in normalized, "Invitation denial exposed display field"
    assert all(value not in normalized for value in forbidden), "Invitation denial leaked active vector or tenant marker"


def run(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
        support: dict[str, Any], scenario: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    org = fixture["a"]["org_id"]
    path = f"/api/v1/orgs/{org}/invitations"
    operation = next(op for op in inventory["operations"] if op["operationId"] == "listInvitations")
    support["assert_equal"](operation["required_role"], "owner", "invitation role MATRIX/OpenAPI")
    for vector in vectors():
        support["REDACTOR"].remember({"email": vector["email"], "email_display": vector["email_display"]})

        def probe(case: dict[str, str] = vector) -> str:
            before = owner.mail_checkpoint()
            created = owner.request("POST", path, 201, "createInvitation", {"email": case["input"], "role": "viewer"})
            validate(created)
            support["assert_equal"]((created["email"], created["email_display"]), (case["email"], case["email_display"]), "exact normative display vector")
            token = owner.token(case["email"], "/invite", after=before)
            support["REDACTOR"].remember({"token": token})
            found = owner.request("POST", "/api/auth/invitations/lookup", 200, "lookupInvitation", {"token": token})
            validate(found, lookup=True)
            support["assert_equal"]((found["email"], found["email_display"]), (case["email"], case["email_display"]), "lookup exact display vector")
            listing = owner.request("GET", path, 200, "listInvitations")
            assert set(listing) == {"items"}, "InvitationList must be closed"
            item = next(row for row in listing["items"] if row["id"] == created["id"])
            validate(item)
            support["assert_equal"]((item["email"], item["email_display"]), (case["email"], case["email_display"]), "owner list display vector")
            for role in ("admin", "viewer", "bowner", "badmin", "bviewer"):
                expected = "insufficient_role" if role in {"admin", "viewer"} else "not_member"
                forbidden = tuple([case["input"], case["email"], case["email_display"], created["id"]]
                                  + (fixture["a"]["markers"] if role.startswith("b") else []))

                def denied(r: str = role, error: str = expected, secrets: tuple[str, ...] = forbidden) -> str:
                    result = fixture["users"][r].send("GET", path)
                    observed = scenario["expected_response"](result, 403, error, operation, support, secrets)
                    validate_denied(result, secrets)
                    return observed + "; active vector/forms absent from closed Error"

                evidence.check(f"invitation.roles.{case['id']}.{role}", f"403 {expected}; no active vector forms/display fields",
                    denied, operation["contract_evidence"], f"active invitation vector={case['id']}; {role} GET A invitations according to OpenAPI/MATRIX")
            owner.request("DELETE", path + "/" + created["id"], 204, "revokeInvitation")
            # Explicit retired-address DTO fixture; this does not assert that a
            # future janitor already performed its 30-day transition.
            uid = fixture["uid"](created["id"])
            stack.sql(f"UPDATE public.invitation SET email=NULL,email_canonical=NULL WHERE id='{uid}';")
            retired = next(row for row in owner.request("GET", path, 200, "listInvitations")["items"] if row["id"] == created["id"])
            validate(retired)
            support["assert_equal"]((retired["email"], retired["email_display"]), (None, None), "SEEDED retired address clears both DTO forms")
            return "create + owner list + token lookup exact vector; revoked SEEDED retired-address DTO has coherent nulls"

        evidence.check(f"invitation.display-vectors.{vector['id']}", "exact auth.json email/email_display; closed required DTO; coupled retired nulls",
                       probe, "docs/contracts/fixtures/vectors/auth.json#email_display", f"HTTP create/list/lookup vector={vector['id']}; revoke; seed cleared address; HTTP list")
