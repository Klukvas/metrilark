"""Real If-Match settings updates and closed audit details, with tenant canaries."""
from __future__ import annotations

import json
import re
import time
from typing import Any

FIELDS = {"domains", "path_templates", "property_policy", "property_denylist", "property_allowlist"}


def validate_actor(actor: Any) -> None:
    assert isinstance(actor, dict) and {"kind"} <= set(actor) <= {"kind", "user_id", "name", "user_deleted"}, "audit actor outside contract"
    assert isinstance(actor["kind"], str) and actor["kind"] in {"user", "system", "operator", "provider"}, "audit actor kind outside contract"
    if actor.get("user_id") is not None:
        assert isinstance(actor["user_id"], str) and re.fullmatch(r"usr_[0-7][0-9a-hjkmnp-tv-z]{25}", actor["user_id"]), "audit actor user_id outside contract"
    assert actor.get("name") is None or isinstance(actor["name"], str), "audit actor name outside contract"
    if "user_deleted" in actor:
        assert type(actor["user_deleted"]) is bool, "audit actor user_deleted outside contract"


def bind_actor(actor: Any, profile: dict[str, Any]) -> None:
    validate_actor(actor)
    assert actor["kind"] == "user", "successful own settings PATCH requires a user actor"
    assert actor.get("user_id") == profile["id"], "audit actor differs from current profile identity"
    assert actor.get("name") == profile.get("name"), "audit actor name differs from current profile name"
    assert actor.get("user_deleted", False) is False, "active fixture audit actor must not be deleted"


def validate_event(event: Any, project: str, fields: set[str], version: int, policy: str | None) -> None:
    assert isinstance(event, dict) and {"id", "at", "actor", "action", "target", "details"} == set(event), "settings audit event must be closed"
    assert event["action"] == "project.settings_updated", "wrong audit action"
    assert event["target"] == {"type": "project", "id": project}, "wrong audit target"
    actor = event["actor"]
    validate_actor(actor)
    assert actor["kind"] == "user", "successful own settings PATCH requires a user actor"
    details = event["details"]
    expected = {"fields", "config_version"} | ({"property_policy"} if "property_policy" in fields else set())
    assert isinstance(details, dict) and set(details) == expected, "settings audit details must be closed and policy conditional"
    recorded = details["fields"]
    assert isinstance(recorded, list) and 1 <= len(recorded) <= 5 and len(recorded) == len(set(recorded)), "audit fields must be nonempty unique list"
    assert set(recorded) == fields <= FIELDS, "audit fields differ from patch keys"
    assert type(details["config_version"]) is int and details["config_version"] == version >= 1, "audit config_version differs"
    if "property_policy" in fields:
        assert policy in {"open", "allowlist"} and details["property_policy"] == policy, "audit policy differs"


def run(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
        support: dict[str, Any], scenario: dict[str, Any]) -> None:
    actor = fixture["users"]["owner"]
    org, project = fixture["a"]["org_id"], fixture["a"]["project_id"]
    path = f"/api/v1/orgs/{org}/projects/{project}/settings"
    audit = f"/api/v1/orgs/{org}/audit"
    operation = next(op for op in inventory["operations"] if op["operationId"] == "listAuditEvents")
    support["assert_equal"](operation["required_role"], "owner", "audit role MATRIX/OpenAPI")
    tag = str(time.time_ns())
    canaries = [f"audit-{tag}.example.test", f"/gate-private-{tag}/:id", f"gate_private_{tag}"]
    transport_canaries = [f"audit-private-{tag}@example.test", "198.51.100.117", f"GateAuditPrivateUA-{tag}"]
    support["REDACTOR"].remember(transport_canaries, "canary_secret")
    support["REDACTOR"].remember(canaries, "canary_secret")
    patches = [{"domains": [canaries[0]], "path_templates": [canaries[1]], "property_denylist": [canaries[2]]},
               {"property_policy": "allowlist", "property_allowlist": [f"gate_allowed_{tag}"]}]
    support["REDACTOR"].remember(patches[1]["property_allowlist"], "canary_secret")

    def probe() -> str:
        for patch in patches:
            profile = actor.request("GET", "/api/me", 200, "getMe")
            assert profile["id"] == actor.user_id, "own audit profile binding differs"
            before = actor.request("GET", path, 200, "getProjectSettings")
            etag = actor.last_response.headers.get("etag")
            assert etag, "settings GET missing ETag"
            prior = actor.request("GET", audit + "?limit=100", 200, "listAuditEvents")["items"]
            ids = {event["id"] for event in prior}
            headers = {"If-Match": etag, "User-Agent": " ".join(transport_canaries)}
            changed = actor.request("PATCH", path, 200, "updateProjectSettings", patch, headers)
            version = changed["config_version"]
            support["assert_equal"](version, before["config_version"] + 1, "settings version increments")
            for field, value in patch.items():
                support["assert_equal"](changed[field], value, "PATCH actually applied submitted setting")
            support["assert_equal"](actor.last_response.headers.get("etag"), f'"{version}"', "PATCH ETag/new version")
            listing = actor.request("GET", audit + "?limit=100", 200, "listAuditEvents")
            assert set(listing) == {"items", "next_cursor"}, "AuditList must be closed"
            matches = [event for event in listing["items"] if event["id"] not in ids and event["action"] == "project.settings_updated" and event["target"]["id"] == project]
            assert len(matches) == 1, "successful settings PATCH must create exactly one matching audit event"
            event = matches[0]
            validate_event(event, project, set(patch), version, patch.get("property_policy"))
            bind_actor(event["actor"], profile)
            raw = json.dumps(event, ensure_ascii=False)
            assert all(marker not in raw for marker in canaries + transport_canaries + patches[1]["property_allowlist"]), "audit leaked settings or transport values"
            assert all(marker not in raw for marker in fixture["b"]["markers"]), "A audit leaked B markers"
            foreign = fixture["users"]["bowner"].request("GET", f"/api/v1/orgs/{fixture['b']['org_id']}/audit?limit=100", 200, "listAuditEvents")
            assert event["id"] not in json.dumps(foreign), "A audit event appeared in B audit"
            assert all(marker not in json.dumps(foreign) for marker in canaries + [project]), "B audit leaked A settings canaries/project"
        return "Two real ETag/If-Match PATCHes; exactly one matching closed settings audit each; policy present iff patch includes it; values absent; B list isolated"

    evidence.check("audit.settings-update", "actual settings mutation produces strict project.settings_updated with safe fields/new version",
                   probe, "AuditEvent/AuditDetails; updateProjectSettings", "GET settings ETag → PATCH with canary arrays and If-Match → own and B audit lists")
    for role in ("admin", "viewer", "bowner", "badmin", "bviewer"):
        error = "insufficient_role" if role in {"admin", "viewer"} else "not_member"
        evidence.check(f"audit.roles-isolation.{role}", f"403 {error}; no A canaries",
            lambda r=role, code=error: scenario["expected_response"](fixture["users"][r].send("GET", audit), 403, code,
                operation, support, tuple(canaries + [project])), operation["contract_evidence"], f"{role} GET A audit (own-role/foreign-membership matrix)")
