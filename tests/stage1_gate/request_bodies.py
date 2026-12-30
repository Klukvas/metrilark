"""Explicit body classification and HTTPS transport overflow probes."""
from __future__ import annotations

import json
import uuid
from pathlib import Path
from typing import Any

CONTROL = frozenset('''login register confirmRegistration requestRecovery confirmRecovery
reauthenticate confirmEmailChange lookupInvitation acceptInvitation updateMe changePassword
requestEmailChange createOrganization updateOrganization transferOwnership updateMemberRole
createInvitation createProject updateProject updateEnvironment createBackendKey createReadToken
updateProjectSettings requestPropertyDeletion createGoal updateGoal createFunnel updateFunnel createDiagnosticToken
createExport createCheckout changePlan receiveBillingWebhook startGoogle completeGoogle'''.split())
BODY_IDS = CONTROL | {"ingestEvents"}


def evidence(root: Path, file: str, needle: str) -> str:
    lines = (root / file).read_text().splitlines()
    matches = [number for number, line in enumerate(lines, 1) if needle in line]
    if len(matches) != 1:
        raise ValueError(f"body limit source changed: {file}")
    return f"{file}:{matches[0]}"


def classification(name: str, root: Path) -> dict[str, Any]:
    if name not in BODY_IDS:
        raise ValueError(f"requestBody requires explicit classification/scenario: {name}")
    if name == "ingestEvents":
        limit, source, needle, scenario = 524288, "docs/contracts/api.openapi.yaml", "Тело ≤ 524 288 сырых байт", "body.ingest-deferred"
    elif name == "receiveBillingWebhook":
        limit, source, needle, scenario = 65536, "docs/adr/0003-dashboard-auth-sessions.md", "Тело ≤ 64 КиБ.", "body.overflow"
    else:
        limit = 65536 if name == "updateProjectSettings" else 16384
        source, needle, scenario = "docs/contracts/api.openapi.yaml", "Тело — не больше 65 536 байт", "body.overflow"
    return {"limit_bytes": limit, "limit_evidence": evidence(root, source, needle), "scenario": scenario}


def validate_inventory(operations: list[dict[str, Any]]) -> None:
    actual = {op["operationId"] for op in operations if op.get("request_body") is not None}
    if actual != BODY_IDS:
        raise ValueError(f"requestBody classification drift: new={sorted(actual - BODY_IDS)}, removed={sorted(BODY_IDS - actual)}")


def oversized(limit: int, marker: str) -> bytes:
    prefix = json.dumps({"canary": marker}, separators=(",", ":")).encode()
    return prefix + b" " * (limit + 1 - len(prefix))


def validate_overflow(response: Any, operation: dict[str, Any], support: dict[str, Any]) -> None:
    support["assert_equal"](response.status, 413, operation["operationId"])
    assert 413 in operation["responses"], "413 undocumented"
    support["assert_equal"](support["code"](response), "payload_too_large")
    assert isinstance(response.payload, dict), "413 requires JSON Error"
    assert set(response.payload) == {"code", "message", "request_id"}, "413 Error must be closed with no details"
    assert response.payload["request_id"] == response.headers.get("x-request-id"), "413 request id differs"
    request_id = response.payload["request_id"]
    assert str(uuid.UUID(request_id)) == request_id, "413 request id must be canonical UUID"
    support["validate_api_cache"](response)


def run(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence_log: Any,
        support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    validate_inventory(inventory["operations"])
    owner = fixture["users"]["owner"]
    for op in inventory["operations"]:
        body = op["request_body"]
        if body is None:
            continue
        if op["operationId"] == "ingestEvents":
            evidence_log.check("body.ingestEvents.deferred", "2-02 owns ingestion host and 524288-byte runtime limit",
                lambda: support["needs_verdict"]("Ingestion host runtime is absent from the stage-1 owned dashboard stack; no ingestion HTTP 413 claim",
                    ("OpenAPI ingestEvents: Тело ≤ 524 288 сырых байт как получено, иначе 413 payload_too_large",
                     "docs/backlog/stage-2.md#2-02-ingestion-api owns ingestion runtime")),
                body["limit_evidence"], "2-02: run against owned ingestion host with body 524289 bytes")
            continue
        # Unmounted future handlers have no records to create. These canonical
        # typed placeholders exercise transport only, never ownership/admission;
        # a mounted child the fixture created (goal, funnel) replaces them.
        ids = {"provider": "gate", "goal_id": "goal_01h2xcejqtf2nbrexx3vqjhp41",
               "funnel_id": "fnl_01h2xcejqtf2nbrexx3vqjhp41", **fixture["a"]}
        target = fixtures["path"](op, ids)
        marker = "gate-oversized-private-input"
        support["REDACTOR"].remember(marker, "canary_secret")

        def probe(operation: dict[str, Any] = op, path: str = target) -> Any:
            stack.wait_outbox_quiet()
            before = stack.snapshot()
            result = owner.send(operation["method"], path, raw=oversized(operation["request_body"]["limit_bytes"], marker),
                                headers={"Content-Type": "application/json"})
            validate_overflow(result, operation, support)
            assert marker.encode() not in result.raw, "413 echoed submitted input"
            support["assert_equal"](stack.snapshot(), before, "oversized request changed domain state")
            if not operation["implemented"]:
                return support["needs_verdict"](
                    f"HTTP 413 payload_too_large through Caddy at unmounted operation {operation['operationId']}; fallback transport only; owner {operation['owner_ticket']} still owns route-specific enforcement",
                    ("OpenAPI documents 413 for this requestBody", "Unregistered paths currently pass the global control transport; this does not prove a future handler or provider adapter"))
            return "Mounted route through Caddy: 413 payload_too_large, no details/echo; domain snapshot unchanged"

        evidence_log.check(f"body.{op['operationId']}.overflow", "413 payload_too_large; no details/echo/state mutation; mounted versus fallback evidence explicit",
            probe, op["route_evidence"] or op["contract_evidence"], f"HTTPS Caddy {op['method']} {op['path']}; limit+1 bytes")
