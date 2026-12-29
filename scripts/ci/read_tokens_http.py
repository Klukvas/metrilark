#!/usr/bin/env python3
"""Read token HTTP and schema checks (ADR-0013), on auth_ci's disposable API/database."""
from __future__ import annotations

import hashlib
import json
import re
import runpy
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
OPERATIONS = {"listReadTokens", "createReadToken", "revokeReadToken"}
USED = {"createOrganization", "createProject", "listProjects", "getProject", "listAuditEvents", "changePassword"}
ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"


def inventory() -> list[str]:
    """Routes, matrix and contract agree; the operations that take the token
    are compared by crates/api/src/bearer.rs."""
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/tenancy/routes.rs").read_text()
    routes = [(n, p, v) for n, p, v in re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",\s*MethodFilter::(\w+),', source) if n in OPERATIONS]
    assert len(routes) == 3 and {n for n, _, _ in routes} == OPERATIONS
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, verb in routes:
        op = contract["paths"][path.removeprefix("/api")][verb.lower()]
        step = "Always" if name == "createReadToken" else "Never"
        assert op["operationId"] == name and op["x-required-role"] == "viewer"
        assert bool(op.get("x-step-up")) == (step == "Always")
        assert re.search(r'rule\(\s*"' + name + r'",\s*Requirement::AtLeast\(Role::Viewer\),\s*StepUp::' + step, matrix)
        assert all("readToken" not in scheme for scheme in op["security"]), name
    print("read-tokens-inventory PASS operations=3")
    return sorted(OPERATIONS)


def harnesses(base: str, mailpit: str, schema: bool) -> dict:
    users = {role: TENANCY["Harness"](base, mailpit, False, f"100.67.{index}.1")
             for index, role in enumerate(["owner", "viewer", "outsider"], 1)}
    if schema:
        import yaml
        from jsonschema import Draft202012Validator, FormatChecker
        contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
        wanted = OPERATIONS | TENANCY["AUTH_USED"] | USED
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
        h.user_id = h.register(f"read-token-{role}-{time.time_ns()}@example.test", TENANCY["PASSWORD"])["user"]["id"]
    return users


def step_up(h) -> None:
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})


def check_issue(viewer, outsider, path: str, container: str) -> tuple[dict, str]:
    """Refusals, then one token: shown once, stored as a hash."""
    payload = {"name": "reports"}
    viewer.request("GET", path, 401, "listReadTokens", authenticated=False)
    viewer.request("POST", path, 403, "createReadToken", payload, headers={"X-CSRF-Token": "__absent__"})
    assert outsider.request("GET", path, 403, "listReadTokens")["code"] == "not_member"
    uid = TENANCY["uuid_of"](viewer.user_id)
    TENANCY["sql"](container, f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{uid}'")
    assert viewer.request("POST", path, 403, "createReadToken", payload)["code"] == "reauth_required"
    step_up(viewer)
    for name, code in [("", "required"), ("x" * 61, "too_long")]:
        answer = viewer.request("POST", path, 422, "createReadToken", {"name": name})
        assert answer["details"]["fields"] == [{"path": "/name", "code": code}]
    for at, code in [("2020-01-01T00:00:00Z", "not_in_future"), ("2999-01-01T00:00:00Z", "too_far")]:
        answer = viewer.request("POST", path, 422, "createReadToken", {**payload, "expires_at": at})
        assert answer["details"]["fields"] == [{"path": "/expires_at", "code": code}]
    viewer.request("POST", path, 422, "createReadToken", {**payload, "role": "owner"})
    issued = viewer.request("POST", path, 201, "createReadToken", payload)
    token, secret = issued["token"], issued["secret"]
    assert re.fullmatch(r"mlk_rt_[0-9A-Za-z]{49}", secret) and secret.startswith(token["display_prefix"])
    crc = 0
    for char in secret[-6:]:
        crc = crc * 62 + ALPHABET.index(char)
    assert crc == zlib.crc32(secret[7:-6].encode())
    tid = TENANCY["uuid_of"](token["id"])
    stored = TENANCY["sql"](container, f"SELECT encode(token_hash,'hex') FROM public.api_read_token WHERE id='{tid}'")
    assert stored == hashlib.sha256(secret.encode()).hexdigest()
    assert secret not in TENANCY["sql"](container, f"SELECT to_jsonb(t)::text FROM public.api_read_token t WHERE id='{tid}'")
    listed = viewer.request("GET", path, 200, "listReadTokens")
    assert [item["id"] for item in listed["items"]] == [token["id"]] and secret not in json.dumps(listed)
    return token, secret


def check_use(viewer, projects: str, project: str, foreign: str, secret: str) -> None:
    bearer = {"Authorization": f"Bearer {secret}"}
    items = viewer.request("GET", projects, 200, "listProjects", headers=bearer, authenticated=False)["items"]
    assert [item["id"] for item in items] == [project]
    viewer.request("GET", projects, 401, "listProjects", headers=bearer)
    viewer.request("GET", projects + "/" + project, 401, "getProject", headers=bearer, authenticated=False)
    viewer.request("POST", projects, 401, "createProject", {}, headers=bearer, authenticated=False)
    answer = viewer.request("GET", foreign, 403, "listProjects", headers=bearer, authenticated=False)
    assert answer["code"] == "not_member"


def run(base: str, mailpit: str, schema: bool, container: str) -> None:
    users = harnesses(base, mailpit, schema)
    owner, viewer, outsider = (users[k] for k in ["owner", "viewer", "outsider"])
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Read tokens"})["id"]
    foreign = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Foreign tokens"})["id"]
    TENANCY["join"](container, org, viewer.user_id, "viewer")
    projects = f"/api/v1/orgs/{org}/projects"
    project = owner.request("POST", projects, 201, "createProject", {"name": "Reports", "timezone": "UTC"})["id"]
    path = f"/api/v1/orgs/{org}/read-tokens"
    token, secret = check_issue(viewer, outsider, path, container)
    check_use(viewer, projects, project, f"/api/v1/orgs/{foreign}/projects", secret)
    assert owner.request("GET", path, 200, "listReadTokens")["items"] == []
    assert owner.request("DELETE", f"{path}/{token['id']}", 404, "revokeReadToken")["code"] == "not_found"
    assert viewer.request("DELETE", path + "/rtk_bad", 404, "revokeReadToken")["code"] == "not_found"
    for _ in range(2):
        viewer.request("DELETE", f"{path}/{token['id']}", 204, "revokeReadToken")
    bearer = {"Authorization": f"Bearer {secret}"}
    viewer.request("GET", projects, 401, "listProjects", headers=bearer, authenticated=False)
    secrets = [viewer.request("POST", path, 201, "createReadToken", {"name": "reports"})["secret"] for _ in range(5)]
    assert viewer.request("POST", path, 409, "createReadToken", {"name": "reports"})["code"] == "limit_exceeded"
    bearer = {"Authorization": f"Bearer {secrets[0]}"}
    viewer.request("GET", projects, 200, "listProjects", headers=bearer, authenticated=False)
    viewer.request("POST", "/api/me/password", 204, "changePassword", {"new_password": TENANCY["PASSWORD"] + "-next"})
    viewer.request("GET", projects, 401, "listProjects", headers=bearer, authenticated=False)
    events = owner.request("GET", f"/api/v1/orgs/{org}/audit", 200, "listAuditEvents")["items"]
    created = [e for e in events if e["action"] == "read_token.created"]
    assert len(created) == 6 and all(set(e["details"]) == {"expires_at"} for e in created)
    assert sum(e["action"] == "read_token.revoked" for e in events) == 1
    assert not any(s in json.dumps(events) for s in [secret, *secrets])
    print(f"read-tokens-http PASS requests={sum(h.count for h in users.values())} operations=3 schema={schema}")
