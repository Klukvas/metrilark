"""DTO fixtures of the 4-13 service screens (`screen: 4-13`): the organization audit (dto/audit.json) and
property key deletions (dto/property-deletions.json).

Like the export files of 4-06 they go past the generic report checks of dto.py: a deletion is created with
202, and the rules live in dto_audit.py and dto_property_deletions.py. Each case names its `operation`, HTTP
`status`, `request` (path and query parameters, `now`, a JSON `body`) and the `response` body of the
file-level `schema`.
"""
from __future__ import annotations

import copy
from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json
from .dto_audit import AUDIT_SCHEMA, check_audit_coverage, check_audit_page
from .dto_common import check_request, check_typeids
from .dto_property_deletions import DELETION_SCHEMA, STATES, check_deletion_coverage, check_property_deletion

SERVICE_SCREEN = "4-13"
AUDIT_FILE = FIXTURES / "dto" / "audit.json"
DELETION_FILE = FIXTURES / "dto" / "property-deletions.json"
RESPONSES = {
    AUDIT_SCHEMA: {"listAuditEvents": 200},
    DELETION_SCHEMA: {"requestPropertyDeletion": 202, "getPropertyDeletion": 200},
}


def check_enum_drift(where: str, schemas) -> None:
    declared = schemas.document["components"]["schemas"][DELETION_SCHEMA]["properties"]["state"]["enum"]
    if list(declared) != list(STATES):
        fail(where, f"PropertyDeletion.state is {declared}, the deletion checks assume {list(STATES)}")


def check_case(here: str, schema: str, case: dict, schemas) -> list[dict]:
    operation, status = case.get("operation"), case.get("status")
    if RESPONSES[schema].get(operation) != status:
        fail(here, f"{operation} does not answer {status} with {schema}")
        return []
    schema_errors = schemas.openapi(schema)(case["response"]) if schemas else []
    for error in schema_errors:
        fail(here, error)
    check_typeids(here, case["response"])
    check_request(here, case, schemas)
    if schema_errors:
        return []
    if schema == AUDIT_SCHEMA:
        return check_audit_page(here, case)
    return [check_property_deletion(here, case)]


def check_service_doc(where: str, doc: dict, schemas) -> None:
    schema = doc.get("schema")
    if schema not in RESPONSES:
        fail(where, f"a {SERVICE_SCREEN} file holds one of {sorted(RESPONSES)}, not {schema}")
        return
    seen: set[str] = set()
    bodies: list[dict] = []
    for case in doc["cases"]:
        here = f"{where}#{case.get('id')}"
        if case.get("id") in seen or not case.get("title"):
            fail(here, "case id must be unique and the case needs a title")
        seen = seen | {case.get("id")}
        bodies.extend(check_case(here, schema, case, schemas))
    if schema == AUDIT_SCHEMA:
        check_audit_coverage(where, bodies)
        return
    check_deletion_coverage(where, bodies)
    if schemas is not None:
        check_enum_drift(where, schemas)


# --- self-test -----------------------------------------------------------------

def _mutated(path, case_id: str, mutate: Callable[[dict], None]) -> Callable[[object], None]:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(path))
        mutate(next(case for case in doc["cases"] if case["id"] == case_id))
        check_service_doc(f"selftest:dto/{path.name}", doc, schemas)
    return run


def _without_case(path, case_id: str) -> Callable[[object], None]:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(path))
        doc["cases"] = [case for case in doc["cases"] if case["id"] != case_id]
        check_service_doc(f"selftest:dto/{path.name}", doc, schemas)
    return run


def _event(index: int, mutate: Callable[[dict], None]) -> Callable[[dict], None]:
    def run(case: dict) -> None:
        mutate(case["response"]["items"][index])
    return run


def _named_deleted_user(event: dict) -> None:
    event["actor"].update(name="Ольга", user_deleted=True)


def _system_with_user(event: dict) -> None:
    event["actor"] = {"kind": "system", "user_id": None, "name": None, "user_deleted": False}


def _uuid_project(event: dict) -> None:
    event["target"]["id"] = "0192d4e0-7c1a-7b3e-9f00-000000000051"


def _set(key: str, value) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        case["response"][key] = value
    return mutate


def negative_cases() -> list[NegativeCase]:
    audit, deletions = AUDIT_FILE, DELETION_FILE
    return [
        NegativeCase("audit: oldest first", _mutated(audit, "audit-first-page",
                                                     lambda case: case["response"]["items"].reverse()),
                     expect="newest first"),
        NegativeCase("audit: a deleted user keeps a name",
                     _mutated(audit, "audit-last-page", _event(0, _named_deleted_user)), expect="name null"),
        NegativeCase("audit: a system actor with user fields",
                     _mutated(audit, "audit-last-page", _event(1, _system_with_user)), expect="carries kind only"),
        NegativeCase("audit: a project target as a UUID",
                     _mutated(audit, "audit-first-page", _event(0, _uuid_project)), expect="prj_ TypeID"),
        NegativeCase("audit: a cursor after a short page",
                     _mutated(audit, "audit-last-page", _set("next_cursor", "c2Vjb25k")), expect="next_cursor"),
        NegativeCase("audit: member.invited without its invitation target",
                     _mutated(audit, "audit-first-page",
                              _event(2, lambda event: event["target"].update(type="user"))),
                     expect="targets invitation"),
        NegativeCase("audit: no deleted user", _without_case(audit, "audit-last-page"),
                     expect="deleted user"),
        NegativeCase("audit: details outside the action's closed schema",
                     _mutated(audit, "audit-first-page", _event(2, lambda event: event.update(
                         details={"reason": "removed"}))),
                     needs_schema=True),
        NegativeCase("property deletion: deadline not requested_at + 48 h",
                     _mutated(deletions, "property-deletion-purging",
                              _set("live_purge_deadline", "2026-11-14T10:00:00Z")), expect="+ 48 h"),
        NegativeCase("property deletion: backups_expire_by before the purge",
                     _mutated(deletions, "property-deletion-created",
                              _set("backups_expire_by", "2026-12-20T10:00:00Z")), expect="before the purge step"),
        NegativeCase("property deletion: completed without completed_at",
                     _mutated(deletions, "property-deletion-completed", _set("completed_at", None)),
                     expect="exactly on completed"),
        NegativeCase("property deletion: 202 with other keys than requested",
                     _mutated(deletions, "property-deletion-created", _set("keys", ["coupon"])),
                     expect="keys of the request body"),
        NegativeCase("property deletion: verifying not covered",
                     _without_case(deletions, "property-deletion-verifying"),
                     expect="no case in state verifying"),
        NegativeCase("property deletion: a state outside the OpenAPI enum",
                     _mutated(deletions, "property-deletion-purging", _set("state", "queued")),
                     needs_schema=True, expect="is not one of"),
    ]
