"""Audit DTO fixtures of 4-13 S1 (dto/audit.json, `screen: 4-13`, `AuditEventPage`).

The schema already closes `details` per action (api.openapi.yaml `AuditEvent.allOf`). What is checked on top,
from crates/api tenancy/views.rs `audit` and crates/storage tenancy/audit.rs `audit_page`:
* a page goes newest first by (`at`, `id`) — the keyset of the cursor — and ids do not repeat;
* `next_cursor` is null when the page holds fewer items than the requested `limit`;
* `ActorRef`: only `user` carries `user_id`, `name` and `user_deleted`; a deleted user has `name` null,
  so the UI shows «Удалённый пользователь» (ActorRef); `system`, `operator` and `provider` carry `kind`
  only;
* `target.id` is the TypeID of its `target.type` where the type has one, otherwise a UUID;
* an action of a known family names its target type (the writers in crates/storage tenancy/audit.rs,
  projects/audit.rs and the property deletion migration);
* the file covers every `ActorRef.kind`, a deleted user, an action with `details` and one without.
"""
from __future__ import annotations

import re

from .common import fail, parse_instant

AUDIT_SCHEMA = "AuditEventPage"
ACTOR_KINDS = ("user", "system", "operator", "provider")
USER_FIELDS = {"kind", "user_id", "name", "user_deleted"}
TARGET_PREFIXES = {"organization": "org", "project": "prj", "user": "usr", "invitation": "inv",
                   "backend_key": "key", "api_read_token": "rtk", "export": "exp", "property_deletion": "pdl"}
TYPEID = re.compile(r"(?P<prefix>[a-z]+)_[0-7][0-9a-hjkmnp-tv-z]{25}", re.ASCII)
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.ASCII)
ACTION_TARGETS = {
    "member.invited": "invitation", "invitation.resent": "invitation", "invitation.revoked": "invitation",
    "invitation.accepted": "invitation", "member.role_changed": "user", "member.removed": "user",
    "ownership.transferred": "user", "organization.created": "organization",
    "organization.renamed": "organization", "organization.data_kept": "organization",
    "project.created": "project", "project.updated": "project", "project.settings_updated": "project",
    "key.created": "backend_key", "key.revoked": "backend_key",
    "read_token.created": "api_read_token", "read_token.revoked": "api_read_token",
    "environment.hostname_filter_changed": "environment", "public_id.rotated": "environment",
    "property.deletion_requested": "property_deletion",
}


def check_actor(where: str, actor: dict) -> None:
    """ActorRef as the API renders it: user fields only on `user`; a deleted user has no name."""
    if actor["kind"] != "user":
        if set(actor) != {"kind"}:
            fail(where, f"a {actor['kind']} actor carries kind only, not {sorted(set(actor) - {'kind'})}")
        return
    if set(actor) != USER_FIELDS or actor["user_id"] is None:
        fail(where, "a user actor carries user_id, name and user_deleted")
        return
    if actor["user_deleted"] and actor["name"] is not None:
        fail(where, "a deleted user has name null: the UI shows «Удалённый пользователь»")


def check_target(where: str, event: dict) -> None:
    target_type, target_id = event["target"]["type"], event["target"]["id"]
    prefix = TARGET_PREFIXES.get(target_type)
    match = TYPEID.fullmatch(target_id)
    if prefix is not None and (match is None or match["prefix"] != prefix):
        fail(where, f"target {target_type} id {target_id!r} is not a {prefix}_ TypeID")
    if prefix is None and not UUID.fullmatch(target_id):
        fail(where, f"target {target_type} has no TypeID: its id is a UUID, not {target_id!r}")
    expected = ACTION_TARGETS.get(event["action"])
    if expected is not None and target_type != expected:
        fail(where, f"{event['action']} targets {expected}, not {target_type}")


def check_order(where: str, items: list[dict]) -> None:
    keys = [(parse_instant(item["at"]), item["id"]) for item in items]
    if any(newer <= older for newer, older in zip(keys, keys[1:])):
        fail(where, "audit events go newest first by (at, id), the cursor keyset, without repeats")


def check_audit_page(where: str, case: dict) -> list[dict]:
    page, request = case["response"], case["request"]
    items = page["items"]
    check_order(where, items)
    limit = request.get("limit")
    if page["next_cursor"] is not None and (not items or (limit is not None and len(items) < limit)):
        fail(where, "next_cursor is null when the page holds fewer events than the limit")
    now = parse_instant(request["now"])
    for item in items:
        here = f"{where}/{item['id']}"
        check_actor(f"{here}/actor", item["actor"])
        check_target(here, item)
        if parse_instant(item["at"]) > now:
            fail(here, "an audit event is not later than now")
    return items


def check_audit_coverage(where: str, events: list[dict]) -> None:
    kinds = {event["actor"]["kind"] for event in events}
    for kind in ACTOR_KINDS:
        if kind not in kinds:
            fail(where, f"no event by a {kind} actor")
    if not any(event["actor"].get("user_deleted") for event in events):
        fail(where, "no event by a deleted user («Удалённый пользователь»)")
    if not any("details" in event for event in events) or all("details" in event for event in events):
        fail(where, "the file needs events with details and without")
