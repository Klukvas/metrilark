#!/usr/bin/env python3
"""Part A of 1-06, against auth_ci's owned API/DB, under real cp_api grants."""
from __future__ import annotations

import http.client
import json
import time
import re
import runpy
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
OPERATIONS = {
    "listProjects", "createProject", "getProject", "updateProject",
    "listEnvironments", "getEnvironment", "updateEnvironment", "rotatePublicId",
    "getProjectSettings", "updateProjectSettings", "listPropertyKeys",
}


class Harness(TENANCY["Harness"]):  # type: ignore[misc]
    def __init__(self, base: str, mailpit: str, schema: bool, index: int) -> None:
        super().__init__(base, mailpit, False, f"100.65.{index}.1")
        if schema:
            import yaml
            from jsonschema import Draft202012Validator, FormatChecker
            self.contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
            wanted = OPERATIONS | TENANCY["AUTH_USED"] | {"login", "createOrganization", "listOrganizations", "requestPropertyDeletion"}
            self.operations = TENANCY["Templates"]({
                (method.upper(), "/api" + path): op
                for path, methods in self.contract["paths"].items()
                for method, op in methods.items()
                if isinstance(op, dict) and op.get("operationId") in wanted
            })
            self.validator, self.formats = Draft202012Validator, FormatChecker()

    def request(self, method: str, path: str, expected: int, operation: str, body: Any = None,
                headers: dict[str, str] | None = None, **kwargs: Any) -> Any:
        sent = {"Content-Type": "application/json", **(headers or {})} if kwargs.get("raw") is not None else headers
        return super().request(method, path, expected, operation, body, sent, **kwargs)


def inventory() -> list[str]:
    """The implemented routes, matrix roles and OpenAPI agree exactly."""
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/tenancy/routes.rs").read_text()
    routes = [(n, p, v) for n, p, v in re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",\s*MethodFilter::(\w+),', source) if n in OPERATIONS]
    assert len(routes) == len(OPERATIONS) and {r[0] for r in routes} == OPERATIONS
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, verb in routes:
        op = contract["paths"][path.removeprefix("/api")][verb.lower()]
        role = "Viewer" if verb == "GET" else "Admin"
        assert op["operationId"] == name and op["x-required-role"] == role.lower()
        assert re.search(r'rule\(\s*"' + name + r'",\s*Requirement::AtLeast\(Role::' + role + r'\),\s*StepUp::Never', matrix)
        assert not op.get("x-step-up")
    print(f"projects-inventory PASS operations={len(routes)}")
    keys = runpy.run_path(str(Path(__file__).with_name("backend_keys_http.py")))
    return sorted(OPERATIONS | set(keys["inventory"]()))


def snapshot(container: str) -> str:
    return TENANCY["sql"](container, """SELECT md5(string_agg(x,'' ORDER BY x)) FROM (
        SELECT to_jsonb(p)::text x FROM public.project p UNION ALL
        SELECT to_jsonb(s)::text FROM public.project_settings s UNION ALL
        SELECT to_jsonb(d)::text FROM public.project_domain d UNION ALL
        SELECT to_jsonb(e)::text FROM public.environment e UNION ALL
        SELECT to_jsonb(i)::text FROM public.public_identifier i UNION ALL
        SELECT to_jsonb(a)::text FROM public.audit_event a) t""")


def run(base: str, mailpit: str, schema: bool, container: str) -> None:
    keys = runpy.run_path(str(Path(__file__).with_name("backend_keys_http.py")))
    keys["run"](base, mailpit, schema, container)
    users = {role: Harness(base, mailpit, schema, i + 10) for i, role in enumerate(["owner", "admin", "viewer", "outsider"])}
    for role, h in users.items():
        session = h.register(f"projects-{role}-{time.time_ns()}@example.test", TENANCY["PASSWORD"])
        h.user_id = session["user"]["id"]
    owner, admin, viewer, outsider = (users[k] for k in ["owner", "admin", "viewer", "outsider"])
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Projects A"})["id"]
    foreign = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Projects B"})["id"]
    for role in ["admin", "viewer"]:
        TENANCY["join"](container, org, users[role].user_id, role)
    basepath = f"/api/v1/orgs/{org}/projects"
    owner.request("GET", basepath, 401, "listProjects", authenticated=False)
    owner.request("POST", basepath, 403, "createProject", {}, headers={"X-CSRF-Token": "__absent__"})
    assert outsider.request("POST", basepath, 403, "createProject", raw=b"{")["code"] == "not_member"
    assert viewer.request("POST", basepath, 403, "createProject", raw=b"{")["code"] == "insufficient_role"
    owner.request("POST", basepath, 400, "createProject", raw=b"{")
    for payload in [{"name": "", "timezone": "UTC"}, {"name": "x", "timezone": "CET"}, {"name": "x", "timezone": "UTC", "extra": 1}]:
        error = owner.request("POST", basepath, 422, "createProject", payload)
        if payload.get("timezone") == "CET":
            assert error["details"]["fields"][0]["path"] == "/timezone"
            assert "CET" not in json.dumps(error)
    for hostname, code in [("co.uk", "domain_public_suffix"), ("localhost", "domain_single_label"), ("https://example.com", "invalid_format")]:
        error = owner.request("POST", basepath, 422, "createProject", {"name": "domain", "timezone": "UTC", "domains": [hostname]})
        assert error["details"]["fields"] == [{"path": "/domains/0", "code": code}]
    project = admin.request("POST", basepath, 201, "createProject", {"name": "Project", "timezone": "US/Eastern", "domains": ["WWW.Example.COM.", "例え.jp"]})
    assert project["timezone"] == "America/New_York" and project["primary_goal_id"] is None
    path = basepath + "/" + project["id"]
    assert len(viewer.request("GET", basepath, 200, "listProjects")["items"]) == 1
    assert viewer.request("GET", path, 200, "getProject")["id"] == project["id"]
    assert owner.request("GET", f"/api/v1/orgs/{foreign}/projects/{project['id']}", 404, "getProject")["code"] == "not_found"
    owner.request("GET", basepath + "/bad", 404, "getProject")
    viewer.request("PATCH", basepath + "/bad", 403, "updateProject", raw=b"{")
    admin.request("PATCH", basepath + "/bad", 404, "updateProject", raw=b"{")
    assert admin.request("PATCH", path, 422, "updateProject", {"primary_goal_id": "goal_bad"})["details"]["fields"] == [{"path": "/primary_goal_id", "code": "invalid"}]
    goal = "goal_01arz3ndektsv4rrffq69g5fav"
    assert admin.request("PATCH", path, 422, "updateProject", {"primary_goal_id": goal})["details"]["fields"] == [{"path": "/primary_goal_id", "code": "not_found"}]
    updated = admin.request("PATCH", path, 200, "updateProject", {"name": "Renamed", "timezone": "Asia/Tokyo", "primary_goal_id": None})
    assert updated["name"] == "Renamed" and updated["timezone_change"]["timezone"] == "Asia/Tokyo"
    envs = viewer.request("GET", path + "/environments", 200, "listEnvironments")["items"]
    assert {e["name"]: e["hostname_filter_enabled"] for e in envs} == {"production": True, "staging": False}
    for env in ["production", "staging"]:
        endpoint = path + "/environments/" + env
        old = viewer.request("GET", endpoint, 200, "getEnvironment")
        rotated = admin.request("POST", endpoint + "/rotate-public-id", 200, "rotatePublicId")
        assert rotated["public_id"] != old["public_id"]
        assert rotated["previous_public_id"]["public_id"] == old["public_id"]
        prefix = "mlk_prod_pk_" if env == "production" else "mlk_stg_pk_"
        assert re.fullmatch(prefix + r"[0-9a-hjkmnp-tv-z]{33}", rotated["public_id"])
        assert len(rotated["public_id"]) == (45 if env == "production" else 44)
        alphabet = "0123456789abcdefghjkmnpqrstvwxyz"
        payload = rotated["public_id"][len(prefix):]
        assert alphabet.index(payload[25]) % 4 == 0
        assert alphabet.index(payload[32]) % 8 == 0
        again = admin.request("POST", endpoint + "/rotate-public-id", 200, "rotatePublicId")
        assert again["public_id"] != rotated["public_id"]
        assert again["previous_public_id"]["public_id"] == rotated["public_id"]
        admin.request("PATCH", endpoint, 422, "updateEnvironment", {"hostname_filter_enabled": None})
        viewer.request("PATCH", endpoint, 403, "updateEnvironment", {"hostname_filter_enabled": True})
        changed_environment = admin.request("PATCH", endpoint, 200, "updateEnvironment", {"hostname_filter_enabled": True})
        assert changed_environment["hostname_filter_enabled"] is True
        assert viewer.request("GET", endpoint, 200, "getEnvironment")["hostname_filter_enabled"] is True
    owner.request("GET", path + "/environments/preview", 404, "getEnvironment")
    settings = path + "/settings"
    properties = path + "/properties"
    calls = [
        ("GET", basepath, "listProjects"), ("POST", basepath, "createProject"),
        ("GET", path, "getProject"), ("PATCH", path, "updateProject"),
        ("GET", path + "/environments", "listEnvironments"),
        ("GET", path + "/environments/production", "getEnvironment"),
        ("PATCH", path + "/environments/production", "updateEnvironment"),
        ("POST", path + "/environments/production/rotate-public-id", "rotatePublicId"),
        ("GET", settings, "getProjectSettings"), ("PATCH", settings, "updateProjectSettings"),
        ("GET", properties + "?environment=production", "listPropertyKeys"),
    ]
    for method, endpoint, operation in calls:
        assert outsider.request(method, endpoint, 403, operation, raw=b"{")["code"] == "not_member"
        if method != "GET":
            error = viewer.request(method, endpoint, 403, operation, raw=b"{")
            assert error["code"] == "insufficient_role" and error["details"]["required_role"] == "admin"
    current = viewer.request("GET", settings, 200, "getProjectSettings")
    assert current["domains"] == ["example.com", "xn--r8jz45g.jp"]
    etag = viewer.last_headers["etag"]
    assert etag == f'"{current["config_version"]}"'
    viewer.request("PATCH", settings, 403, "updateProjectSettings", raw=b"{")
    admin.request("PATCH", basepath + "/bad/settings", 404, "updateProjectSettings", raw=b"{")
    admin.request("PATCH", settings, 428, "updateProjectSettings", {"domains": []})
    admin.request("PATCH", settings, 412, "updateProjectSettings", {"domains": []}, headers={"If-Match": '"999"'})
    for invalid_etag in ['', '1', 'W/"1"', '*', '"1","2"', '"' + '1' * 31 + '"', 'garbage']:
        admin.request("PATCH", settings, 412, "updateProjectSettings", {"domains": []}, headers={"If-Match": invalid_etag})
    duplicate_if_match(admin, settings, etag)
    admin.request("PATCH", settings, 412, "updateProjectSettings", {}, headers={"If-Match": '"999"'})
    for payload in [{}, {"domains": None}, {"property_policy": "unknown"}, {"path_templates": ["relative"]}, {"property_allowlist": ["Invalid-Key"]}]:
        admin.request("PATCH", settings, 422, "updateProjectSettings", payload, headers={"If-Match": etag})
    changed = admin.request("PATCH", settings, 200, "updateProjectSettings", {"domains": ["www.New.example.com"], "property_policy": "allowlist", "property_allowlist": ["plan"], "path_templates": ["/users/:id"]}, headers={"If-Match": etag})
    assert changed["config_version"] == current["config_version"] + 1 and changed["domains"] == ["new.example.com"]
    assert admin.last_headers["etag"] == f'"{changed["config_version"]}"'
    admin.request("PATCH", settings, 412, "updateProjectSettings", {"domains": []}, headers={"If-Match": etag})
    body_boundaries(admin, settings)
    property_key_registry(viewer, properties, before_deletions=True)
    foreign_project_checks(owner, foreign, project["id"], container)
    audit_checks(container, org)
    saved_deleted_manual_keys(admin, path)
    property_key_registry(viewer, properties, before_deletions=False)
    creation_limits(owner, foreign, container)
    trial_boundaries(outsider, container)
    before = snapshot(container)
    for _ in range(2):
        viewer.request("GET", basepath, 200, "listProjects")
        viewer.request("GET", path, 200, "getProject")
        viewer.request("GET", path + "/environments", 200, "listEnvironments")
        viewer.request("GET", path + "/environments/production", 200, "getEnvironment")
        viewer.request("GET", settings, 200, "getProjectSettings")
        viewer.request("GET", properties + "?environment=production", 200, "listPropertyKeys")
    assert before == snapshot(container), "safe project methods changed domain state"
    pid, oid = TENANCY["uuid_of"](project["id"]), TENANCY["uuid_of"](org)
    # Fixture-owner transitions: no deletion API from future parts B/C is used.
    TENANCY["sql"](container, f"UPDATE public.project SET lifecycle_state='deleting.scheduled',deletion_requested_at=now() WHERE id='{pid}'")
    assert viewer.request("GET", path, 409, "getProject")["code"] == "project_deleting"
    assert admin.request("PATCH", path, 409, "updateProject", raw=b"{")["code"] == "project_deleting"
    for method, endpoint, operation in calls:
        if endpoint == basepath:
            continue
        assert admin.request(method, endpoint, 409, operation, raw=b"{")["code"] == "project_deleting"
    # Project state is inspected after role; organization state comes before it.
    assert viewer.request("PATCH", path, 403, "updateProject", raw=b"{")["code"] == "insufficient_role"

    assert viewer.request("GET", basepath, 200, "listProjects")["items"][0]["lifecycle_state"] == "deleting.scheduled"
    TENANCY["sql"](container, f"UPDATE public.organization SET lifecycle_state='deleting.scheduled',deletion_requested_at=now() WHERE id='{oid}'")
    assert viewer.request("PATCH", path, 409, "updateProject", raw=b"{")["code"] == "organization_deleting"
    assert outsider.request("GET", basepath, 403, "listProjects")["code"] == "not_member"
    seen = set().union(*(h.seen for h in users.values()))
    assert OPERATIONS <= seen, OPERATIONS - seen
    print(f"projects-http PASS requests={sum(h.count for h in users.values())} operations={len(OPERATIONS)} schema={schema}")


def property_key_registry(h: Harness, properties: str, before_deletions: bool) -> None:
    """listPropertyKeys (3-04 debt): a viewer reads the project-wide registry; `environment` is required
    and closed; keys deleted by requestPropertyDeletion stay listed as `deleted`."""
    h.request("GET", properties, 422, "listPropertyKeys")
    h.request("GET", properties + "?environment=preview", 422, "listPropertyKeys")
    lists = [h.request("GET", f"{properties}?environment={env}", 200, "listPropertyKeys")
             for env in ("production", "staging")]
    assert lists[0] == lists[1], "the registry is project-wide"
    assert lists[0]["registry_updated_at"] is None and lists[0]["over_project_limit"] is False
    listed = {(item["key"], item["status"]) for item in lists[0]["items"]}
    expected = set() if before_deletions else {("private", "deleted"), ("private_allowed", "deleted")}
    assert listed == expected, listed


def saved_deleted_manual_keys(h: Harness, project: str) -> None:
    """Omitted manual lists survive deletion and do not block other edits."""
    settings = project + "/settings"
    h.request("POST", "/api/auth/reauth", 200, "reauthenticate", {"password": TENANCY["PASSWORD"]})
    for field, key in [("property_denylist", "private"), ("property_allowlist", "private_allowed")]:
        current = h.request("GET", settings, 200, "getProjectSettings")
        saved = h.request("PATCH", settings, 200, "updateProjectSettings", {field: [key]},
                          headers={"If-Match": f'"{current["config_version"]}"'})
        h.request("POST", project + "/property-deletions", 202, "requestPropertyDeletion", {"keys": [key]})
        changed = h.request("PATCH", settings, 200, "updateProjectSettings", {"domains": ["changed.example.test"]},
                            headers={"If-Match": f'"{saved["config_version"]}"'})
        assert changed["domains"] == ["changed.example.test"] and changed[field] == [key]
        persisted = h.request("GET", settings, 200, "getProjectSettings")
        assert persisted[field] == [key]
        error = h.request("PATCH", settings, 409, "updateProjectSettings", {field: [key]},
                          headers={"If-Match": f'"{changed["config_version"]}"'})
        assert error["code"] == "invalid_state"
        cleared = h.request("PATCH", settings, 200, "updateProjectSettings", {field: []},
                            headers={"If-Match": f'"{changed["config_version"]}"'})
        assert cleared[field] == []


def duplicate_if_match(h: Harness, path: str, etag: str) -> None:
    connection = http.client.HTTPConnection(h.hostname, h.base.port, timeout=35)
    connection.putrequest("PATCH", path)
    for key, value in {
        "Origin": h.origin, "Cookie": h.cookie, "X-CSRF-Token": h.csrf,
        "Content-Type": "application/json", "Content-Length": "2",
    }.items():
        connection.putheader(key, value)
    connection.putheader("If-Match", etag)
    connection.putheader("If-Match", etag)
    connection.endheaders(b"{}")
    response = connection.getresponse()
    payload = json.loads(response.read())
    connection.close()
    assert response.status == 412 and payload["code"] == "version_conflict"


def body_boundaries(h: Harness, path: str) -> None:
    def send(raw: bytes, expected: int) -> Any:
        current = h.request("GET", path, 200, "getProjectSettings")
        return h.request("PATCH", path, expected, "updateProjectSettings", raw=raw,
                         headers={"Content-Type": "application/json", "If-Match": f'"{current["config_version"]}"'})

    small = b'{"domains":[]}'
    assert send(small + b" " * (16_385 - len(small)), 200)["domains"] == []
    maximum = json.dumps({
        "domains": [".".join(["a" * 63, "b" * 63, "c" * 63, "d" * 57, "com"])] * 20,
        "path_templates": ["/" + "a" * 511] * 50,
        "property_policy": "allowlist", "property_denylist": ["d" * 64] * 200,
        "property_allowlist": ["a" * 64] * 100,
    }, separators=(",", ":")).encode()
    assert 50_000 < len(maximum) < 65_536
    send(maximum, 200)
    send(small + b" " * (65_536 - len(small)), 200)
    error = send(small + b" " * (65_537 - len(small)), 413)
    assert error["code"] == "payload_too_large"
    assert "details" not in error
    connection = http.client.HTTPConnection(h.hostname, h.base.port, timeout=3)
    connection.putrequest("PATCH", path)
    connection.putheader("Origin", h.origin)
    connection.putheader("Content-Type", "application/json")
    connection.putheader("Content-Length", "65537")
    connection.endheaders()
    early = connection.getresponse()
    early_payload = json.loads(early.read())
    connection.close()
    assert early.status == 413 and early_payload["code"] == "payload_too_large"
    assert "details" not in early_payload
    error = h.request("POST", "/api/auth/login", 413, "login", raw=b" " * 16_385,
                      headers={"Content-Type": "application/json"}, authenticated=False)
    assert error["code"] == "payload_too_large"
    assert "details" not in error


def foreign_project_checks(owner: Harness, foreign: str, project: str, container: str) -> None:
    base = f"/api/v1/orgs/{foreign}/projects"
    assert owner.request("GET", base, 200, "listProjects")["items"] == []
    path = base + "/" + project
    before = snapshot(container)
    for method, suffix, operation in [
        ("GET", "", "getProject"), ("PATCH", "", "updateProject"),
        ("GET", "/environments", "listEnvironments"),
        ("GET", "/environments/production", "getEnvironment"),
        ("PATCH", "/environments/production", "updateEnvironment"),
        ("POST", "/environments/production/rotate-public-id", "rotatePublicId"),
        ("GET", "/settings", "getProjectSettings"),
        ("PATCH", "/settings", "updateProjectSettings"),
    ]:
        assert owner.request(method, path + suffix, 404, operation, raw=b"{")["code"] == "not_found"
    assert snapshot(container) == before, "IDOR rejection changed domain state"


def audit_checks(container: str, org: str) -> None:
    rows = json.loads(TENANCY["sql"](container,
        "SELECT json_agg(json_build_object('action',action,'details',details)) "
        f"FROM public.audit_event WHERE organization_id='{TENANCY['uuid_of'](org)}'"))
    assert sum(r["action"] == "project.created" for r in rows) == 1
    updates = [r for r in rows if r["action"] == "project.updated"]
    assert len(updates) == 1 and updates[0]["details"] == {"fields": ["name", "timezone"]}
    assert sum(r["action"] == "public_id.rotated" for r in rows) == 4
    # Four successful settings PATCHes so far: the initial edit and the three
    # accepted bodies in body_boundaries. saved_deleted_manual_keys runs later.
    settings = sorted(
        (r["details"] for r in rows if r["action"] == "project.settings_updated"),
        key=lambda details: details["config_version"],
    )
    assert settings == [
        {"fields": ["domains", "path_templates", "property_policy", "property_allowlist"],
         "config_version": 2, "property_policy": "allowlist"},
        {"fields": ["domains"], "config_version": 3},
        {"fields": ["domains", "path_templates", "property_policy", "property_denylist", "property_allowlist"],
         "config_version": 4, "property_policy": "allowlist"},
        {"fields": ["domains"], "config_version": 5},
    ]
    serialized = json.dumps(rows)
    assert "Renamed" not in serialized and "Asia/Tokyo" not in serialized
    # Input values and their normalized forms must never enter stored audit.
    for value in [
        "WWW.Example.COM.", "example.com", "例え.jp", "xn--r8jz45g.jp",
        "www.New.example.com", "new.example.com", "/users/:id", "plan",
        "co.uk", "localhost", "https://example.com", "relative", "Invalid-Key",
        ".".join(["a" * 63, "b" * 63, "c" * 63, "d" * 57, "com"]),
        "/" + "a" * 511, "d" * 64, "a" * 64,
    ]:
        assert json.dumps(value) not in serialized, "project audit contains an input value"


def creation_limits(owner: Harness, org: str, container: str) -> None:
    oid = TENANCY["uuid_of"](org)
    base = f"/api/v1/orgs/{org}/projects"
    TENANCY["sql"](container,
        "INSERT INTO public.project (organization_id,name,timezone,first_analytic_date,created_at) "
        f"SELECT '{oid}','limit fixture','UTC',CURRENT_DATE,now()-interval '1 day' FROM generate_series(1,100); "
        f"UPDATE public.project SET lifecycle_state='deleting.scheduled',deletion_requested_at=now() "
        f"WHERE id=(SELECT id FROM public.project WHERE organization_id='{oid}' LIMIT 1)")
    assert owner.request("POST", base, 409, "createProject", {"name": "Blocked", "timezone": "UTC"})["code"] == "limit_exceeded"
    TENANCY["sql"](container, f"UPDATE public.project SET lifecycle_state='deleted',created_at=now()-interval '31 days'+interval '10 minutes' WHERE organization_id='{oid}'")
    error = owner.request("POST", base, 429, "createProject", {"name": "Blocked", "timezone": "UTC"})
    assert error["code"] == "rate_limited" and error["scope"] == "organization"
    assert int(owner.last_headers["retry-after"]) in (599, 600)
    assert owner.request("GET", base, 200, "listProjects")["items"] == []
    deleted = TENANCY["sql"](container, f"SELECT id FROM public.project WHERE organization_id='{oid}' LIMIT 1")
    # Convert fixture UUID to the same canonical project TypeID used by the API.
    alphabet = "0123456789abcdefghjkmnpqrstvwxyz"
    value = int(deleted.replace("-", ""), 16)
    encoded = "".join(alphabet[(value >> (5 * i)) & 31] for i in reversed(range(26)))
    deleted_path = base + "/prj_" + encoded
    for method, suffix, operation in [
        ("GET", "", "getProject"), ("PATCH", "", "updateProject"),
        ("GET", "/environments", "listEnvironments"),
        ("GET", "/environments/production", "getEnvironment"),
        ("PATCH", "/environments/production", "updateEnvironment"),
        ("POST", "/environments/production/rotate-public-id", "rotatePublicId"),
        ("GET", "/settings", "getProjectSettings"),
        ("PATCH", "/settings", "updateProjectSettings"),
    ]:
        owner.request(method, deleted_path + suffix, 404, operation, raw=b"{")


def trial_boundaries(owner: Harness, container: str) -> None:
    for seconds, starts in [(1, True), (-1, False)]:
        org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Trial boundary"})["id"]
        oid = TENANCY["uuid_of"](org)
        TENANCY["sql"](container, f"UPDATE public.organization SET created_at=now()-interval '30 days'+interval '{seconds} seconds' WHERE id='{oid}'")
        owner.request("POST", f"/api/v1/orgs/{org}/projects", 201, "createProject", {"name": "First", "timezone": "UTC"})
        actual = TENANCY["sql"](container, f"SELECT trial_started_at IS NOT NULL FROM public.organization WHERE id='{oid}'")
        assert (actual == "t") is starts
