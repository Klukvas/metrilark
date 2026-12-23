#!/usr/bin/env python3
"""Backend key HTTP and schema checks, on auth_ci's disposable API/database."""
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
OPERATIONS = {"listBackendKeys", "createBackendKey", "revokeBackendKey"}


def inventory() -> list[str]:
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/tenancy/routes.rs").read_text()
    routes = [(n, p, v) for n, p, v in re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",\s*MethodFilter::(\w+),', source) if n in OPERATIONS]
    assert len(routes) == 3 and {n for n, _, _ in routes} == OPERATIONS
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, verb in routes:
        op = contract["paths"][path.removeprefix("/api")][verb.lower()]
        step = "Always" if name == "createBackendKey" else "Never"
        assert op["operationId"] == name and op["x-required-role"] == "admin"
        assert bool(op.get("x-step-up")) == (step == "Always")
        assert re.search(r'rule\(\s*"' + name + r'",\s*Requirement::AtLeast\(Role::Admin\),\s*StepUp::' + step, matrix)
    print("backend-keys-inventory PASS operations=3")
    return sorted(OPERATIONS)


def run(base: str, mailpit: str, schema: bool, container: str) -> None:
    users = {role: TENANCY["Harness"](base, mailpit, False, f"100.66.{index}.1")
             for index, role in enumerate(["owner", "viewer", "outsider"], 1)}
    if schema:
        import yaml
        from jsonschema import Draft202012Validator, FormatChecker
        contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
        wanted = OPERATIONS | TENANCY["AUTH_USED"] | {"createOrganization", "createProject", "listAuditEvents"}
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
        h.user_id = h.register(f"backend-{role}-{time.time_ns()}@example.test", TENANCY["PASSWORD"])["user"]["id"]
    owner, viewer, outsider = (users[k] for k in ["owner", "viewer", "outsider"])
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Backend keys"})["id"]
    foreign_org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Foreign keys"})["id"]
    TENANCY["join"](container, org, viewer.user_id, "viewer")
    projects = f"/api/v1/orgs/{org}/projects"
    project = owner.request("POST", projects, 201, "createProject", {"name": "Keys", "timezone": "UTC"})["id"]
    foreign = owner.request("POST", projects, 201, "createProject", {"name": "Foreign", "timezone": "UTC"})["id"]
    path = projects + "/" + project + "/keys"
    payload = {"environment": "production", "name": "worker"}
    owner.request("GET", path, 401, "listBackendKeys", authenticated=False)
    owner.request("POST", path, 403, "createBackendKey", payload, headers={"X-CSRF-Token": "__absent__"})
    assert outsider.request("GET", path, 403, "listBackendKeys")["code"] == "not_member"
    for method, suffix, operation in [("GET", "", "listBackendKeys"), ("POST", "", "createBackendKey"), ("DELETE", "/key_bad", "revokeBackendKey")]:
        assert viewer.request(method, path + suffix, 403, operation, payload if method == "POST" else None)["code"] == "insufficient_role"
    owner.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})
    owner.request("POST", path, 422, "createBackendKey", {**payload, "scopes": ["ingest:write"]})
    for name, code in [("", "required"), ("x" * 61, "too_long")]:
        answer = owner.request("POST", path, 422, "createBackendKey", {**payload, "name": name})
        assert answer["details"]["fields"] == [{"path": "/name", "code": code}]
    for bad in [{**payload, "environment": "foreign"}, {**payload, "expires_at": "tomorrow"}]:
        owner.request("POST", path, 422, "createBackendKey", bad)
    owner.request("GET", path + "?environment=foreign", 422, "listBackendKeys")
    uid = TENANCY["uuid_of"](owner.user_id)
    TENANCY["sql"](container, f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{uid}'")
    owner.request("POST", projects + "/bad/keys", 404, "createBackendKey", payload)
    owner.request("POST", f"/api/v1/orgs/{foreign_org}/projects/{project}/keys", 404, "createBackendKey", payload)
    assert owner.request("POST", path, 403, "createBackendKey", payload)["code"] == "reauth_required"
    owner.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})
    issued = owner.request("POST", path, 201, "createBackendKey", payload)
    key, secret = issued["key"], issued["secret"]
    assert re.fullmatch(r"mlk_prod_sk_[0-9A-Za-z]{49}", secret)
    alphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
    body, checksum = secret[12:-6], secret[-6:]
    decoded_crc = 0
    for char in checksum:
        decoded_crc = decoded_crc * 62 + alphabet.index(char)
    assert decoded_crc == zlib.crc32(body.encode())
    assert key["display_suffix"] == secret[-4:] and key["scopes"] == ["ingest:write"]
    assert key["unused_90d"] is False and key["browser_use_seen_at"] is None
    kid = TENANCY["uuid_of"](key["id"])
    stored = TENANCY["sql"](container, f"SELECT encode(secret_hash,'hex') FROM public.backend_key WHERE id='{kid}'")
    assert stored == hashlib.sha256(secret.encode()).hexdigest()
    assert secret not in TENANCY["sql"](container, f"SELECT to_jsonb(k)::text FROM public.backend_key k WHERE id='{kid}'")
    listed = owner.request("GET", path, 200, "listBackendKeys")
    assert "secret" not in json.dumps(listed) and "hash" not in json.dumps(listed)
    foreign_path = projects + "/" + foreign + "/keys/" + key["id"]
    assert owner.request("DELETE", foreign_path, 404, "revokeBackendKey")["code"] == "not_found"
    assert owner.request("DELETE", path + "/key_bad", 404, "revokeBackendKey")["code"] == "not_found"
    owner.request("GET", projects + "/bad/keys", 404, "listBackendKeys")
    owner.request("POST", projects + "/bad/keys", 404, "createBackendKey", payload)
    TENANCY["sql"](container, f"UPDATE public.backend_key SET created_at=now()-interval '91 days',browser_use_seen_at=date_trunc('hour',now()) WHERE id='{kid}'")
    flagged = owner.request("GET", path + "?environment=production", 200, "listBackendKeys")["items"][0]
    assert flagged["unused_90d"] and flagged["browser_use_seen_at"] is not None
    TENANCY["sql"](container, f"UPDATE public.backend_key SET created_by=NULL WHERE id='{kid}'")
    assert "created_by" not in owner.request("GET", path, 200, "listBackendKeys")["items"][0]
    TENANCY["sql"](container, f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{uid}'")
    owner.request("DELETE", path + "/" + key["id"], 204, "revokeBackendKey")
    revoked = owner.request("GET", path, 200, "listBackendKeys")["items"][0]["revoked_at"]
    owner.request("DELETE", path + "/" + key["id"], 204, "revokeBackendKey")
    assert owner.request("GET", path, 200, "listBackendKeys")["items"][0]["revoked_at"] == revoked
    owner.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})
    answer = owner.request("POST", path, 422, "createBackendKey", {**payload, "expires_at": "2020-01-01T00:00:00Z"})
    assert answer["details"]["fields"] == [{"path": "/expires_at", "code": "not_in_future"}]
    active = [owner.request("POST", path, 201, "createBackendKey", payload)["key"] for _ in range(5)]
    assert owner.request("POST", path, 409, "createBackendKey", payload)["code"] == "limit_exceeded"
    staging = owner.request("POST", path, 201, "createBackendKey", {**payload, "environment": "staging"})
    assert staging["secret"].startswith("mlk_stg_sk_") and staging["key"]["browser_use_seen_at"] is None
    assert len(owner.request("GET", path + "?environment=staging", 200, "listBackendKeys")["items"]) == 1
    active_id = TENANCY["uuid_of"](active[0]["id"])
    pid = TENANCY["uuid_of"](project)
    TENANCY["sql"](container, f"UPDATE public.backend_key SET created_at=now()-interval '200 days' WHERE id='{active_id}'")
    TENANCY["sql"](container,
        "INSERT INTO public.backend_key(environment_id,name,prefix,secret_hash,display_suffix,created_at,expires_at,revoked_at,revoke_reason) "
        "SELECT e.id,'History',CASE WHEN e.kind='production' THEN 'mlk_prod_sk_' ELSE 'mlk_stg_sk_' END,"
        "decode(md5(e.id::text||n::text)||md5(n::text||e.id::text),'hex'),'0000',now()-n*interval '1 second',"
        "CASE WHEN n%2=1 THEN now()-interval '1 day' ELSE NULL END,"
        "CASE WHEN n%2=0 THEN now()-interval '1 day' ELSE NULL END,"
        "CASE WHEN n%2=0 THEN 'user' ELSE NULL END "
        f"FROM public.environment e CROSS JOIN generate_series(1,120) n WHERE e.project_id='{pid}'")
    listed = owner.request("GET", path, 200, "listBackendKeys")["items"]
    assert len(listed) == 100
    active_ids = {key["id"] for key in active} | {staging["key"]["id"]}
    assert {key["id"] for key in listed[:6]} == active_ids
    for environment, expected in [("production", {key["id"] for key in active}), ("staging", {staging["key"]["id"]})]:
        filtered = owner.request("GET", path + "?environment=" + environment, 200, "listBackendKeys")["items"]
        assert len(filtered) == 100 and all(key["environment"] == environment for key in filtered)
        assert {key["id"] for key in filtered[:len(expected)]} == expected
    events = owner.request("GET", f"/api/v1/orgs/{org}/audit", 200, "listAuditEvents")["items"]
    created = [e for e in events if e["action"] == "key.created"]
    assert created and secret not in json.dumps(events)
    assert sum(e["action"] == "key.revoked" for e in events) == 1
    assert all(e["target"]["type"] == "backend_key" for e in created)
    assert all(set(e["details"]) == {"environment", "scopes", "display_suffix", "expires_at"} for e in created)
    print(f"backend-keys-http PASS requests={sum(h.count for h in users.values())} operations=3 schema={schema}")
