"""Property key deletion DTO fixtures of 4-13 S1 (dto/property-deletions.json, `screen: 4-13`,
`PropertyDeletion`).

What is recomputed (api.openapi.yaml `PropertyDeletion`, `requestPropertyDeletion`; ADR-0007 п. 1):
* `live_purge_deadline` = `requested_at` + 48 h;
* `backups_expire_by` (= purge + 35 days) is null before the purge step (`hidden`, `purging`) and set
  after it, later than `requested_at` + 35 days;
* `completed_at` is set exactly on `completed`, after `requested_at` and no later than now;
* keys are unique; the 202 of `requestPropertyDeletion` is `hidden`, requested now by a live user, with
  exactly the keys of the request body, in the project of the path;
* `requested_by` follows ActorRef (dto_audit.py);
* the file covers every state of the OpenAPI enum.
"""
from __future__ import annotations

from datetime import timedelta

from .common import fail, parse_instant
from .dto_audit import check_actor

DELETION_SCHEMA = "PropertyDeletion"
STATES = ("hidden", "purging", "verifying", "completed")
BEFORE_PURGE = {"hidden", "purging"}
LIVE_PURGE = timedelta(hours=48)
BACKUP_LIFETIME = timedelta(days=35)


def at(text: str | None):
    return None if text is None else parse_instant(text)


def check_dates(where: str, deletion: dict, now) -> None:
    requested, completed = at(deletion["requested_at"]), at(deletion.get("completed_at"))
    deadline, backups = at(deletion.get("live_purge_deadline")), at(deletion.get("backups_expire_by"))
    state = deletion["state"]
    if deadline != requested + LIVE_PURGE:
        fail(where, "live_purge_deadline is requested_at + 48 h")
    if (backups is None) != (state in BEFORE_PURGE):
        fail(where, "backups_expire_by is null exactly before the purge step (hidden, purging)")
    if backups is not None and backups <= requested + BACKUP_LIFETIME:
        fail(where, "backups_expire_by is the purge moment + 35 days, later than requested_at + 35 days")
    if (completed is None) != (state != "completed"):
        fail(where, "completed_at is set exactly on completed")
    if completed is not None and not requested <= completed <= now:
        fail(where, "completed_at lies between requested_at and now")
    if requested > now:
        fail(where, "requested_at is not later than now")


def check_created(where: str, case: dict, deletion: dict, now) -> None:
    """The 202 answer: the operation just created from the request body."""
    request = case["request"]
    if deletion["state"] != "hidden" or at(deletion["requested_at"]) != now:
        fail(where, "requestPropertyDeletion answers 202 with a hidden operation requested now")
    if deletion["keys"] != request.get("body", {}).get("keys"):
        fail(where, "the created operation carries exactly the keys of the request body")
    actor = deletion["requested_by"]
    if actor["kind"] != "user" or actor.get("user_deleted"):
        fail(where, "the operation is requested by the live user who called the API")


def check_property_deletion(where: str, case: dict) -> dict:
    deletion, request = case["response"], case["request"]
    now = parse_instant(request["now"])
    if len(set(deletion["keys"])) != len(deletion["keys"]):
        fail(where, "the keys of an operation are unique")
    if deletion["project_id"] != request["project_id"]:
        fail(where, "the operation belongs to the project of the path")
    if case["operation"] == "getPropertyDeletion" and deletion["id"] != request["property_deletion_id"]:
        fail(where, "getPropertyDeletion answers the operation of the path")
    check_actor(f"{where}/requested_by", deletion["requested_by"])
    check_dates(where, deletion, now)
    if case["operation"] == "requestPropertyDeletion":
        check_created(where, case, deletion, now)
    return deletion


def check_deletion_coverage(where: str, deletions: list[dict]) -> None:
    for state in sorted(set(STATES) - {deletion["state"] for deletion in deletions}):
        fail(where, f"no case in state {state}")
