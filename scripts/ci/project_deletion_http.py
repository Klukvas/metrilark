#!/usr/bin/env python3
"""1-06 C on auth_ci's owned API, PostgreSQL, Mailpit and Garage fixtures."""
from __future__ import annotations

import datetime as dt
import json
import urllib.request
import re
import runpy
import subprocess
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
MAIL_MESSAGES = runpy.run_path(str(Path(__file__).with_name("mailpit_pages.py")))["messages"]
OPERATIONS = {
    "requestProjectDeletion", "getProjectDeletion", "cancelProjectDeletion",
    "requestPropertyDeletion", "getPropertyDeletion",
}


def inventory() -> list[str]:
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/tenancy/routes.rs").read_text()
    routes = [(n, p, v) for n, p, v in re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",\s*MethodFilter::(\w+),', source) if n in OPERATIONS]
    assert len(routes) == 5 and {n for n, _, _ in routes} == OPERATIONS
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, verb in routes:
        op = contract["paths"][path.removeprefix("/api")][verb.lower()]
        role = "Viewer" if verb == "GET" else "Admin"
        step = "Always" if name in {"requestProjectDeletion", "requestPropertyDeletion"} else "Never"
        assert op["operationId"] == name and op["x-required-role"] == role.lower()
        assert bool(op.get("x-step-up")) == (step == "Always")
        assert re.search(r'(?:deletion_rule\(\s*"' + name + r'",\s*Role::' + role + r',|rule\(\s*"' + name + r'",\s*Requirement::AtLeast\(Role::' + role + r'\),)\s*StepUp::' + step, matrix)
    print("project-deletion-inventory PASS operations=5")
    return sorted(OPERATIONS)


def reauth(h: Any) -> None:
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})


def project_mail(h: Any, recipient: str, action: str, outcome: str) -> None:
    """Verify actual worker delivery and fixed project-deletion letter content."""
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        messages = MAIL_MESSAGES(h.mailpit, deadline)
        for message in messages:
            if message["Subject"] != "Metrilark project deletion" or not any(to["Address"] == recipient for to in message["To"]):
                continue
            with urllib.request.urlopen(h.mailpit + "/api/v1/message/" + message["ID"], timeout=3) as response:
                text = json.load(response)["Text"]
            if action in text:
                assert outcome in text and '"Delete" (name set by a user)' in text
                assert '"Project deletion" (name set by a user)' in text
                assert h.origin in text
                if action == "requested":
                    assert "48 hours" in text and "35 days" in text
                return
        time.sleep(0.2)
    raise AssertionError(f"project deletion {action} letter was not delivered")


def run(base: str, mailpit: str, schema: bool, container: str, garage: str) -> None:
    users = {role: TENANCY["Harness"](base, mailpit, False, f"100.67.{index}.1")
             for index, role in enumerate(["owner", "admin", "viewer", "outsider"], 1)}
    if schema:
        import yaml
        from jsonschema import Draft202012Validator, FormatChecker
        contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
        wanted = OPERATIONS | TENANCY["AUTH_USED"] | {"createOrganization", "createProject", "createBackendKey", "requestOrganizationDeletion", "cancelOrganizationDeletion"}
        for h in users.values():
            h.contract = contract
            h.operations = TENANCY["Templates"]({
                (method.upper(), "/api" + path): op
                for path, methods in contract["paths"].items()
                for method, op in methods.items()
                if isinstance(op, dict) and op.get("operationId") in wanted
            })
            h.validator, h.formats = Draft202012Validator, FormatChecker()
    for role, h in users.items():
        h.email = f"project-deletion-{role}-{time.time_ns()}@example.test"
        h.user_id = h.register(h.email, TENANCY["PASSWORD"])["user"]["id"]
    owner, admin, viewer, outsider = (users[k] for k in ["owner", "admin", "viewer", "outsider"])
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Project deletion"})["id"]
    foreign = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Foreign deletion"})["id"]
    for role in ["admin", "viewer"]:
        TENANCY["join"](container, org, users[role].user_id, role)
    projects = f"/api/v1/orgs/{org}/projects"
    project = owner.request("POST", projects, 201, "createProject", {"name": "Delete", "timezone": "UTC"})["id"]
    spare = owner.request("POST", projects, 201, "createProject", {"name": "Spare", "timezone": "UTC"})["id"]
    path = projects + "/" + project
    deletion, properties = path + "/deletion", path + "/property-deletions"
    payload = {"keys": ["sensitive"]}
    calls = [("POST", "/deletion", "requestProjectDeletion"), ("GET", "/deletion", "getProjectDeletion"),
             ("DELETE", "/deletion", "cancelProjectDeletion"), ("POST", "/property-deletions", "requestPropertyDeletion"),
             ("GET", "/property-deletions/pdl_bad", "getPropertyDeletion")]
    for method, suffix, operation in calls:
        assert outsider.request(method, path + suffix, 403, operation, payload if method == "POST" else None)["code"] == "not_member"
        assert owner.request(method, f"/api/v1/orgs/{foreign}/projects/{project}" + suffix, 404, operation, payload if method == "POST" else None)["code"] == "not_found"
        if method != "GET":
            assert viewer.request(method, path + suffix, 403, operation, payload if method == "POST" else None)["code"] == "insufficient_role"
    assert owner.request("POST", deletion, 403, "requestProjectDeletion")["code"] == "reauth_required"
    assert owner.request("POST", properties, 403, "requestPropertyDeletion", payload)["code"] == "reauth_required"
    reauth(owner)
    reauth(admin)
    key = owner.request("POST", path + "/keys", 201, "createBackendKey", {"name": "Deletion", "environment": "production"})["key"]["id"]
    for invalid in [[], [f"key_{i}" for i in range(21)], ["same", "same"], ["UPPER"]]:
        assert admin.request("POST", properties, 422, "requestPropertyDeletion", {"keys": invalid})["code"] == "validation_failed"
    job = admin.request("POST", properties, 202, "requestPropertyDeletion", payload)
    assert job["state"] == "hidden" and job["keys"] == ["sensitive"] and job["backups_expire_by"] is None
    assert dt.datetime.fromisoformat(job["live_purge_deadline"]) - dt.datetime.fromisoformat(job["requested_at"]) == dt.timedelta(hours=48)
    for h in [owner, admin, viewer]:
        assert h.request("GET", properties + "/" + job["id"], 200, "getPropertyDeletion")["id"] == job["id"]
    assert owner.request("GET", projects + "/" + spare + "/property-deletions/" + job["id"], 404, "getPropertyDeletion")["code"] == "not_found"
    again = owner.request("POST", properties, 202, "requestPropertyDeletion", payload)
    assert again["id"] != job["id"]
    pid = TENANCY["uuid_of"](project)
    assert TENANCY["sql"](container, f"SELECT count(*) FROM public.deletion_registry WHERE project_id='{pid}' AND key_name='sensitive'") == "1"
    assert TENANCY["sql"](container, f"SELECT status FROM public.property_key_registry WHERE project_id='{pid}' AND key='sensitive'") == "deleted"
    for _ in range(8):
        owner.request("POST", properties, 202, "requestPropertyDeletion", payload)
    assert owner.request("POST", properties, 429, "requestPropertyDeletion", payload)["code"] == "deletion_rate_limited"
    assert 1 <= int(owner.last_headers["retry-after"]) <= 86400
    scheduled = admin.request("POST", deletion, 202, "requestProjectDeletion")
    for recipient in [owner.email, admin.email]:
        project_mail(owner, recipient, "requested", "until")
    assert scheduled["target"] == {"type": "project", "id": project}
    assert scheduled["live_purge_deadline"] is None and scheduled["backups_expire_by"] is None
    assert admin.request("POST", deletion, 200, "requestProjectDeletion") == scheduled
    for h in [owner, admin, viewer]:
        assert h.request("GET", deletion, 200, "getProjectDeletion")["state"] == "deleting.scheduled"
    oid, pid, kid = map(TENANCY["uuid_of"], [org, project, key])
    assert TENANCY["sql"](container, f"SELECT suspended_at IS NOT NULL AND revoked_at IS NULL FROM public.backend_key WHERE id='{kid}'") == "t"
    assert TENANCY["sql"](container, f"SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{pid}') AND suspended_at IS NOT NULL") == "2"
    assert viewer.request("GET", properties + "/" + job["id"], 409, "getPropertyDeletion")["code"] == "project_deleting"
    uid = TENANCY["uuid_of"](owner.user_id)
    TENANCY["sql"](container, f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{uid}'")
    assert owner.request("POST", deletion, 403, "requestProjectDeletion")["code"] == "reauth_required"
    subprocess.run(["docker", "pause", garage], check=True, capture_output=True)
    try:
        assert owner.request("DELETE", deletion, 503, "cancelProjectDeletion")["code"] == "temporarily_unavailable"
        assert int(owner.last_headers["retry-after"]) == 5
    finally:
        subprocess.run(["docker", "unpause", garage], check=True, capture_output=True)
    assert viewer.request("GET", deletion, 200, "getProjectDeletion")["cancel_pending_at"] is not None
    assert owner.request("DELETE", deletion, 200, "cancelProjectDeletion")["state"] == "active"
    for recipient in [owner.email, admin.email]:
        project_mail(owner, recipient, "cancelled", "restored")
    assert TENANCY["sql"](container, f"SELECT suspended_at IS NULL AND revoked_at IS NULL FROM public.backend_key WHERE id='{kid}'") == "t"
    assert TENANCY["sql"](container, f"SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{pid}') AND suspended_at IS NULL") == "2"
    # An organization deletion freezes all three project-deletion operations,
    # including repeated POST, before the project lookup or step-up.
    reauth(owner)
    admin.request("POST", deletion, 202, "requestProjectDeletion")
    owner.request("POST", f"/api/v1/orgs/{org}/deletion", 202, "requestOrganizationDeletion")
    for target in [deletion, projects + "/prj_unknown/deletion"]:
        for method, operation in [("GET", "getProjectDeletion"), ("POST", "requestProjectDeletion"), ("DELETE", "cancelProjectDeletion")]:
            assert owner.request(method, target, 409, operation)["code"] == "organization_deleting"
    assert TENANCY["sql"](container, f"SELECT suspended_at IS NOT NULL AND revoked_at IS NULL FROM public.backend_key WHERE id='{kid}'") == "t"
    assert TENANCY["sql"](container, f"SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{pid}') AND suspended_at IS NOT NULL") == "2"
    owner.request("DELETE", f"/api/v1/orgs/{org}/deletion", 200, "cancelOrganizationDeletion")
    # The project's own deletion keeps its keys suspended after org restoration.
    assert TENANCY["sql"](container, f"SELECT suspended_at IS NOT NULL FROM public.backend_key WHERE id='{kid}'") == "t"
    owner.request("DELETE", deletion, 200, "cancelProjectDeletion")
    assert TENANCY["sql"](container, f"SELECT suspended_at IS NULL AND revoked_at IS NULL FROM public.backend_key WHERE id='{kid}'") == "t"
    assert TENANCY["sql"](container, f"SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{pid}') AND suspended_at IS NULL") == "2"
    # Cancelled cycles still count; repeats do not consume the organization quota.
    for _ in range(3):
        admin.request("POST", deletion, 202, "requestProjectDeletion")
        admin.request("POST", deletion, 200, "requestProjectDeletion")
        admin.request("DELETE", deletion, 200, "cancelProjectDeletion")
    assert admin.request("POST", deletion, 429, "requestProjectDeletion")["code"] == "deletion_rate_limited"
    assert 1 <= int(admin.last_headers["retry-after"]) <= 86400
    # Fixture-owner states stand in for 4-06, which is deliberately excluded.
    TENANCY["sql"](container, f"UPDATE public.project SET lifecycle_state='deleting.fenced' WHERE id='{pid}'; UPDATE public.deletion_job SET state='cancelled' WHERE project_id='{pid}' AND kind='property_keys'")
    assert owner.request("GET", properties + "/" + job["id"], 409, "getPropertyDeletion")["code"] == "project_deleting"
    TENANCY["sql"](container, f"UPDATE public.project SET lifecycle_state='deleted' WHERE id='{pid}'")
    assert owner.request("GET", properties + "/" + job["id"], 404, "getPropertyDeletion")["code"] == "not_found"
    assert owner.request("GET", deletion, 404, "getProjectDeletion")["code"] == "not_found"
    TENANCY["sql"](container, f"UPDATE public.organization SET lifecycle_state='deleting.fenced' WHERE id='{oid}'")
    assert owner.request("GET", properties + "/" + job["id"], 409, "getPropertyDeletion")["code"] == "organization_deleting"
    TENANCY["sql"](container, f"UPDATE public.organization SET lifecycle_state='deleted' WHERE id='{oid}'")
    assert owner.request("GET", properties + "/" + job["id"], 403, "getPropertyDeletion")["code"] == "not_member"
    assert outsider.request("GET", properties + "/" + job["id"], 403, "getPropertyDeletion")["code"] == "not_member"
    seen = set().union(*(h.seen for h in users.values()))
    assert OPERATIONS <= seen
    print(f"project-deletion-http PASS requests={sum(h.count for h in users.values())} operations=5 schema={schema}")
