#!/usr/bin/env python3
"""4-06 S9 and S12 export routes against auth_ci's owned API/DB, under real cp_api grants.

createExport, listExports and getExport: admission, the body checks, the
organization limits and the storage budget, each answer validated against the
OpenAPI schema in response-schemas mode. No worker runs here, so a job stays
`queued` until the harness moves it; the archive itself is 4-06 S11.
downloadExport: every answer that comes before the file (the exports bucket is
unreachable here); the file itself is exports::download_tests.
"""
from __future__ import annotations

import json
import re
import runpy
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
OPERATIONS = {"createExport", "listExports", "getExport", "downloadExport"}
CREATE, LIST, GET, FILE = "createExport", "listExports", "getExport", "downloadExport"
# Contract values the harness checks the answers against (4-06 D-4, S-6).
CONCURRENT_RETRY_SECS = "60"
STORAGE_RETRY_SECS = "3600"
STORAGE_BUDGET_BYTES = 20_000_000_000


class Harness(TENANCY["Harness"]):  # type: ignore[misc]
    def __init__(self, base: str, mailpit: str, schema: bool, index: int) -> None:
        super().__init__(base, mailpit, False, f"100.68.{index}.1")
        if schema:
            import yaml
            from jsonschema import Draft202012Validator, FormatChecker
            self.contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
            wanted = OPERATIONS | TENANCY["AUTH_USED"] | {"createOrganization", "createProject"}
            self.operations = TENANCY["Templates"]({
                (method.upper(), "/api" + path): op
                for path, methods in self.contract["paths"].items()
                for method, op in methods.items()
                if isinstance(op, dict) and op.get("operationId") in wanted
            })
            self.validator, self.formats = Draft202012Validator, FormatChecker()


def inventory() -> list[str]:
    """Export routes, MATRIX rows and the contract agree on path and role."""
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/exports/routes.rs").read_text()
    routes = re.findall(
        r'Operation \{\s*name: "(\w+)",\s*path: "([^"]+)",\s*method: MethodFilter::\w+,\s*verb: "(\w+)",\s*'
        r'authenticated: true,\s*\}', source)
    assert {name for name, _, _ in routes} == OPERATIONS and len(routes) == len(OPERATIONS), routes
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, verb in routes:
        op = contract["paths"][path.removeprefix("/api")][verb.lower()]
        assert op["operationId"] == name and op["x-required-role"] == "viewer", name
        assert not op.get("x-step-up"), name
        assert re.search(r'rule\(\s*"' + name + r'",\s*Requirement::AtLeast\(Role::Viewer\),\s*StepUp::Never', matrix), name
    print(f"exports-inventory PASS operations={len(routes)}")
    return sorted(OPERATIONS)


def request(day: int, **extra: Any) -> dict[str, Any]:
    return {"environment": "production", "from": f"2026-11-{day:02d}", "to": "2026-11-30",
            "datasets": ["overview"], **extra}


def refused(caller: Harness, path: str, payload: Any, status: int, code: str) -> dict[str, Any]:
    error = caller.request("POST", path, status, CREATE, payload)
    assert error["code"] == code, error
    return error


def admission(owner: Harness, viewer: Harness, outsider: Harness, org: str, project: str, foreign: str) -> None:
    create = f"/api/v1/orgs/{org}/projects/{project}/exports"
    owner.request("POST", create, 401, CREATE, request(1), authenticated=False)
    owner.request("POST", create, 403, CREATE, request(1), headers={"X-CSRF-Token": "__absent__"})
    for path, operation, method in [(create, CREATE, "POST"), (f"/api/v1/orgs/{org}/exports", LIST, "GET"),
                                    (f"/api/v1/orgs/{org}/exports/exp_01jcz9b3x4f7m2k8q6r5t0v9wy", GET, "GET")]:
        body = request(1) if method == "POST" else None
        assert outsider.request(method, path, 403, operation, body)["code"] == "not_member"
    # The object check comes before the body: a foreign project is 404 whatever is sent.
    assert owner.request("POST", f"/api/v1/orgs/{org}/projects/{foreign}/exports", 404, CREATE, {})["code"] == "not_found"
    # The body: an unsupported zone is not echoed; 13 months are too many.
    error = refused(viewer, create, request(1, timezone="CET"), 422, "validation_failed")
    assert error["details"]["fields"] == [{"path": "/timezone", "code": "timezone_unsupported"}], error
    assert "CET" not in json.dumps(error), error
    error = refused(viewer, create, {**request(1), "from": "2025-10-01", "to": "2026-11-01"}, 422, "range_too_large")
    assert error["details"]["allowed_period"]["from"] == "2025-10-02", error


def limits(owner: Harness, viewer: Harness, org: str, project: str, container: str) -> str:
    create = f"/api/v1/orgs/{org}/projects/{project}/exports"
    first = owner.request("POST", create, 202, CREATE, request(1, timezone="Europe/Kiev"))
    assert first["state"] == "queued" and first["request"]["timezone"] == "Europe/Kyiv", first
    assert owner.last_headers["location"] == f"/api/v1/orgs/{org}/exports/{first['id']}", owner.last_headers
    again = owner.request("POST", create, 202, CREATE, request(1, timezone="Europe/Kyiv"))
    assert again["id"] == first["id"], (again, first)
    viewer.request("POST", create, 202, CREATE, request(2))
    error = refused(owner, create, request(3), 429, "rate_limited")
    assert error.get("scope") == "organization", error
    assert owner.last_headers["retry-after"] == CONCURRENT_RETRY_SECS, owner.last_headers
    fail_all(container, org)
    return first["id"]


def fail_all(container: str, org: str) -> None:
    """No worker runs here: a `failed` job frees its slot."""
    TENANCY["sql"](container, "UPDATE public.export SET state='failed',error_code='internal_error',finished_at=now() "
                              f"WHERE organization_id='{TENANCY['uuid_of'](org)}' AND state IN ('queued','running')")


def reads(owner: Harness, viewer: Harness, org: str, job: str) -> None:
    listed = owner.request("GET", f"/api/v1/orgs/{org}/exports", 200, LIST)
    assert [item["id"] for item in listed["items"]] == [job] and listed["next_cursor"] is None, listed
    body = owner.request("GET", f"/api/v1/orgs/{org}/exports/{job}", 200, GET)
    assert body["state"] == "failed" and body["error_code"] == "internal_error", body
    # The viewer's own list holds only the viewer's job; the owner's is missing to them.
    assert job not in [item["id"] for item in viewer.request("GET", f"/api/v1/orgs/{org}/exports", 200, LIST)["items"]]
    assert viewer.request("GET", f"/api/v1/orgs/{org}/exports/{job}", 404, GET)["code"] == "not_found"
    assert owner.request("GET", f"/api/v1/orgs/{org}/exports/exp_bad", 404, GET)["code"] == "not_found"


def budget(owner: Harness, org: str, project: str, container: str) -> None:
    """More than 20 GB of stored objects: 503 until objects leave (D-4)."""
    create = f"/api/v1/orgs/{org}/projects/{project}/exports"
    stored = TENANCY["sql"](container, f"""INSERT INTO public.export
      (organization_id,project_id,generation,requested_by,state,request,object_key,plaintext_size,size_bytes,
       created_at,finished_at,expires_at)
      VALUES ('{TENANCY["uuid_of"](org)}','{TENANCY["uuid_of"](project)}',1,'{TENANCY["uuid_of"](owner.user_id)}',
              'expired','{{}}'::jsonb,'exports/harness-budget.age',{STORAGE_BUDGET_BYTES + 1},{STORAGE_BUDGET_BYTES + 1},
              now()-interval '8 days',now()-interval '8 days',now()-interval '1 day') RETURNING id""").splitlines()[0]
    try:
        refused(owner, create, request(4), 503, "temporarily_unavailable")
        assert owner.last_headers["retry-after"] == STORAGE_RETRY_SECS, owner.last_headers
    finally:
        TENANCY["sql"](container, f"DELETE FROM public.export WHERE id='{stored}'")
    owner.request("POST", create, 202, CREATE, request(4))
    fail_all(container, org)


def typeid(prefix: str, value: str) -> str:
    """The API's id of a database UUID (the inverse of tenancy's uuid_of)."""
    alphabet = "0123456789abcdefghjkmnpqrstvwxyz"
    number = int(value.replace("-", ""), 16)
    return prefix + "_" + "".join(alphabet[(number >> (5 * (25 - i))) & 31] for i in range(26))


def stored_ready(container: str, org: str, project: str, owner: Harness, expires: str, identity: str) -> str:
    """A `ready` row of the owner, out of the 24 h window; `identity` is no real
    key: these rows are refused before the key or the bucket is read."""
    export = TENANCY["sql"](container, "SELECT uuidv7()").splitlines()[0]
    org_uuid, project_uuid = TENANCY["uuid_of"](org), TENANCY["uuid_of"](project)
    TENANCY["sql"](container, f"""INSERT INTO public.export
      (id,organization_id,project_id,generation,requested_by,state,request,object_key,enc_identity,plaintext_size,
       size_bytes,created_at,finished_at,expires_at)
      VALUES ('{export}','{org_uuid}','{project_uuid}',1,'{TENANCY["uuid_of"](owner.user_id)}','ready','{{}}'::jsonb,
              'exports/{org_uuid}/{project_uuid}/{export}.age','{identity}'::bytea,10,200,
              now()-interval '2 days',now()-interval '2 days',now()+interval '{expires}')""")
    return export


def downloads(owner: Harness, viewer: Harness, outsider: Harness, org: str, project: str, container: str,
              job: str) -> None:
    """downloadExport before the file: admission, the creator, readiness, expiry, a damaged row."""
    path = lambda export: f"/api/v1/orgs/{org}/exports/{export}/file"  # noqa: E731
    owner.request("GET", path(job), 401, FILE, authenticated=False)
    assert outsider.request("GET", path(job), 403, FILE)["code"] == "not_member"
    # Only the creator downloads: the owner's job is missing to the viewer.
    assert viewer.request("GET", path(job), 404, FILE)["code"] == "not_found"
    assert owner.request("GET", path("exp_bad"), 404, FILE)["code"] == "not_found"
    # reads() left the job failed: not ready, whatever Range asks.
    error = owner.request("GET", path(job), 409, FILE, headers={"Range": "bytes=0-"})
    assert error["code"] == "export_not_ready", error
    expired = stored_ready(container, org, project, owner, "-1 second", "\\x00")
    damaged = stored_ready(container, org, project, owner, "7 days", "not-a-key")
    try:
        # Expiry is checked before Range: 410, not 416.
        error = owner.request("GET", path(typeid("exp", expired)), 410, FILE,
                              headers={"Range": "bytes=999999-"})
        assert error["code"] == "export_expired", error
        error = owner.request("GET", path(typeid("exp", damaged)), 500, FILE)
        assert error["code"] == "internal_error", error
    finally:
        TENANCY["sql"](container, f"DELETE FROM public.export WHERE id IN ('{expired}','{damaged}')")


def run(base: str, mailpit: str, schema: bool, container: str) -> None:
    users = {role: Harness(base, mailpit, schema, i + 10) for i, role in enumerate(["owner", "viewer", "outsider"])}
    for role, h in users.items():
        session = h.register(f"exports-{role}-{time.time_ns()}@example.test", TENANCY["PASSWORD"])
        h.user_id = session["user"]["id"]
    owner, viewer, outsider = users["owner"], users["viewer"], users["outsider"]
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Exports A"})["id"]
    other = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Exports B"})["id"]
    TENANCY["join"](container, org, viewer.user_id, "viewer")
    project = owner.request("POST", f"/api/v1/orgs/{org}/projects", 201, "createProject",
                            {"name": "Exports", "timezone": "UTC"})["id"]
    foreign = owner.request("POST", f"/api/v1/orgs/{other}/projects", 201, "createProject",
                            {"name": "Exports foreign", "timezone": "UTC"})["id"]
    admission(owner, viewer, outsider, org, project, foreign)
    job = limits(owner, viewer, org, project, container)
    reads(owner, viewer, org, job)
    budget(owner, org, project, container)
    downloads(owner, viewer, outsider, org, project, container, job)
    print("exports-http PASS createExport listExports getExport downloadExport")
