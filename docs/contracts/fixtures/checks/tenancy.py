"""Bounded 1-05 contract checks: every tenancy operation keeps its 503, and the
documented limits and refusals keep their wire shape (vectors/tenancy.json)."""

from __future__ import annotations

import copy
from typing import Any, Callable

from .auth import UNAVAILABLE_REF, operations
from .common import FIXTURES, NegativeCase, fail, load_json
from .schemas import Schemas

# Every 1-05 operation under /v1/orgs/** touches the control-plane database, so
# each one documents the shared 503 (coordinator decision for 1-05 A2). The
# three 1-05 auth operations answer AuthUnavailable instead (checks/auth.py).
TENANCY_503 = frozenset(
    (
        "listOrganizations", "createOrganization", "getOrganization",
        "updateOrganization", "requestOrganizationDeletion",
        "getOrganizationDeletion", "cancelOrganizationDeletion",
        "keepOrganizationData", "transferOwnership", "listMembers",
        "updateMemberRole", "removeMember", "listInvitations",
        "createInvitation", "revokeInvitation", "resendInvitation",
        "listAuditEvents",
    )
)
SHARED_REF = {"$ref": "#/components/responses/Unavailable"}
TENANCY_AUTH_503 = frozenset(("lookupInvitation", "acceptInvitation", "deleteMe"))


def check_unavailability(document: dict) -> None:
    ops = operations(document)
    for name in sorted(TENANCY_503):
        if name not in ops:
            fail("tenancy:503", f"{name}: operation is missing from the contract")
        elif ops[name].get("responses", {}).get("503") != SHARED_REF:
            fail("tenancy:503", f"{name}: expected the shared Unavailable response")
    for name in sorted(TENANCY_AUTH_503):
        if ops.get(name, {}).get("responses", {}).get("503") != UNAVAILABLE_REF:
            fail("tenancy:503", f"{name}: expected AuthUnavailable")


def resolve(document: dict, node: dict) -> dict:
    while "$ref" in node:
        target: Any = document
        for part in node["$ref"].removeprefix("#/").split("/"):
            target = target[part]
        node = target
    return node


def check_vectors(document: dict, schemas: Schemas, vectors: list[dict]) -> None:
    ops = operations(document)
    for vector in vectors:
        op = ops.get(vector["operation"])
        response = op and op.get("responses", {}).get(str(vector["status"]))
        if not response:
            fail("tenancy:vectors", f"{vector['id']}: status {vector['status']} not documented")
            continue
        content = resolve(document, response).get("content", {}).get("application/json", {})
        validate = schemas.inline(content.get("schema", {}))
        if (not validate(vector["payload"])) != vector["valid"]:
            fail("tenancy:vectors", f"{vector['id']}: acceptance disagrees with the vector")
        description = op.get("description", "")
        for phrase in vector["described"]:
            if phrase not in description:
                fail("tenancy:described", f"{vector['id']}: description lost {phrase!r}")


def check(schemas: Schemas | None) -> int:
    vectors = load_json(FIXTURES / "vectors" / "tenancy.json")["responses"]
    if schemas:
        check_unavailability(schemas.document)
        check_vectors(schemas.document, schemas, vectors)
    return len(vectors)


def _mutated(
    mutate_document: Callable[[dict], None] | None = None,
    mutate_vectors: Callable[[list[dict]], None] | None = None,
) -> Callable[[Any], None]:
    def run(schemas: Schemas) -> None:
        document = copy.deepcopy(schemas.document)
        vectors = copy.deepcopy(load_json(FIXTURES / "vectors" / "tenancy.json")["responses"])
        if mutate_document:
            mutate_document(document)
        if mutate_vectors:
            mutate_vectors(vectors)
        check_unavailability(document)
        check_vectors(document, schemas, vectors)

    return run


def negative_cases() -> list[NegativeCase]:
    def lost_503(name: str) -> Callable[[dict], None]:
        def mutate(document: dict) -> None:
            operations(document)[name]["responses"].pop("503", None)

        return mutate

    def auth_503_on_org(document: dict) -> None:
        operations(document)["listMembers"]["responses"]["503"] = UNAVAILABLE_REF

    def accept_on_shared(document: dict) -> None:
        operations(document)["acceptInvitation"]["responses"]["503"] = SHARED_REF

    def transfer_undocumented(document: dict) -> None:
        operations(document)["transferOwnership"]["description"] = "Атомарно."

    def limit_undocumented(document: dict) -> None:
        op = operations(document)["createOrganization"]
        op["description"] = op["description"].replace("участник 100 организаций", "")

    def conflict_dropped(document: dict) -> None:
        operations(document)["acceptInvitation"]["responses"].pop("409")

    def flipped(vectors: list[dict]) -> None:
        next(v for v in vectors if v["id"] == "lookup-outage-no-details")["valid"] = True

    cases = [
        (f"tenancy: {name} lost 503", lost_503(name), None, "tenancy:503")
        for name in sorted(TENANCY_503 | TENANCY_AUTH_503)
    ] + [
        ("tenancy: AuthUnavailable on an org route", auth_503_on_org, None, "tenancy:503"),
        ("tenancy: shared 503 on acceptInvitation", accept_on_shared, None, "tenancy:503"),
        ("tenancy: transfer to self undocumented", transfer_undocumented, None, "tenancy:described"),
        ("tenancy: membership limit undocumented", limit_undocumented, None, "tenancy:described"),
        ("tenancy: accept 409 dropped", conflict_dropped, None, "tenancy:vectors"),
        ("tenancy: details allowed in AuthUnavailable", None, flipped, "tenancy:vectors"),
    ]
    return [
        NegativeCase(name, _mutated(document, vectors), needs_schema=True, expect=target)
        for name, document, vectors, target in cases
    ]
