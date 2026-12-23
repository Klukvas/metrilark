"""1-06 read DTO identities, shared catalog relations and credential exclusion."""
from __future__ import annotations

import re

from .common import FIXTURES, fail, load_json, parse_instant
from .dto_common import TYPEID_BODY
from .ids import parse_public_value

OPERATIONS = {
    "getSession": "CurrentSession",
    "listOrganizations": "OrganizationSummaryList",
    "listProjects": "ProjectList",
    "getProject": "Project",
    "listEnvironments": "EnvironmentList",
    "getEnvironment": "Environment",
    "getProjectSettings": "ProjectSettings",
    "listBackendKeys": "BackendKeyList",
    "listEventNames": "EventNameList",
    "listPropertyKeys": "PropertyKeyList",
}
EVENT_NAME_SUGGESTIONS = 1000  # ADR-0006 п. 8: top-1000 registry names
LISTED_PROPERTY_KEYS = 400  # PropertyKeyList.items maxItems
LIVE_PROPERTY_KEYS = 100  # ADR-0005 п. 10: live keys (status ≠ deleted) of a project
DTO_DIR = FIXTURES / "dto"
CSRF_PLACEHOLDER = "mock-csrf-token-not-a-secret"


def typeid(where: str, value: object, prefix: str) -> None:
    if not isinstance(value, str) or not value.startswith(prefix + "_") or not TYPEID_BODY.fullmatch(value[len(prefix) + 1:]):
        fail(where, f"expected {prefix} TypeID")


def check_credentials(where: str, node: object) -> None:
    if isinstance(node, dict):
        for key, value in node.items():
            if any(part in key.lower() for part in ("secret", "hash", "password", "cookie", "token")):
                if key != "csrf_token" or value != CSRF_PLACEHOLDER:
                    fail(where, f"credential field {key} is forbidden in read DTO fixtures")
            check_credentials(where, value)
    elif isinstance(node, list):
        for value in node:
            check_credentials(where, value)
    elif isinstance(node, str) and re.search(r"mlk_(?:prod|stg)_sk_[0-9A-Za-z]{49}", node):
        fail(where, "backend secret is forbidden in read DTO fixtures")


def primary(file: str) -> dict:
    return load_json(DTO_DIR / file)["cases"][0]["response"]


def projects() -> list[dict]:
    return [project for case in load_json(DTO_DIR / "projects.json")["cases"]
            if case["operation"] == "listProjects" for project in case["response"]["items"]]


def check_project(where: str, project: dict, context: dict) -> None:
    typeid(where, project.get("id"), "prj")
    typeid(where, project.get("organization_id"), "org")
    if project.get("organization_id") != context.get("organization_id"):
        fail(where, "project organization must match context")
    org_ids = {org["id"] for org in primary("organizations.json")["items"]}
    if project.get("organization_id") not in org_ids:
        fail(where, "project organization is absent from listOrganizations")


def check_environment(where: str, environment: dict) -> None:
    kind = environment.get("name")
    prefix = {"production": "prod", "staging": "stg"}.get(kind)
    values = [environment.get("public_id")]
    if environment.get("previous_public_id"):
        values.append(environment["previous_public_id"]["public_id"])
    for value in values:
        if not isinstance(value, str) or not value.startswith(f"mlk_{prefix}_pk_") or parse_public_value(value, "pk")[0] != value:
            fail(where, "environment requires a valid matching public ID")


def check_organizations(where: str, case: dict, context: dict) -> None:
    operation, response = case["operation"], case["response"]
    if operation == "getSession":
        typeid(where, response["user"]["id"], "usr")
        typeid(where, response["session"]["id"], "ses")
        if response["organizations"] != primary("organizations.json")["items"]:
            fail(where, "session organizations must equal listOrganizations")
    if operation in {"getSession", "listOrganizations"}:
        organizations = response["organizations"] if operation == "getSession" else response["items"]
        for org in organizations:
            typeid(where, org.get("id"), "org")
        if len({org["id"] for org in organizations}) != len(organizations):
            fail(where, "organization IDs must be unique")
        if operation == "listOrganizations" and organizations != primary("session.json")["organizations"]:
            fail(where, "listOrganizations must equal session organizations")


def check_catalog(where: str, case: dict, context: dict) -> None:
    operation, response = case["operation"], case["response"]
    if operation == "listProjects":
        for project in response["items"]:
            check_project(where, project, context)
        if len({item["id"] for item in response["items"]}) != len(response["items"]):
            fail(where, "project IDs must be unique")
        portfolio = load_json(DTO_DIR / "portfolio.json")
        if context.get("organization_id") == portfolio["context"]["organization_id"]:
            catalog = [(item["project_id"], item["name"], "America/Los_Angeles" if index == 1 else item["timezone"])
                       for case in portfolio["cases"][:2] for index, item in enumerate(case["response"]["projects"])]
            if [(item["id"], item["name"], item["timezone"]) for item in response["items"]] != catalog:
                fail(where, "listProjects must match the shared report catalog")
    if operation == "getProject":
        check_project(where, response, context)
        if response.get("id") != context.get("project_id"):
            fail(where, "getProject ID must match context")
        if response not in projects():
            fail(where, "getProject must match listProjects")


def check_resources(where: str, case: dict, context: dict) -> None:
    operation, response = case["operation"], case["response"]
    if operation in {"listEnvironments", "getEnvironment", "getProjectSettings", "listBackendKeys", "listEventNames",
                     "listPropertyKeys"}:
        if not any(item["id"] == context.get("project_id") and item["organization_id"] == context.get("organization_id") for item in projects()):
            fail(where, "resource context must reference a catalog project")
    if operation in {"listEnvironments", "getEnvironment"}:
        environments = response["items"] if operation == "listEnvironments" else [response]
        if operation == "listEnvironments" and sorted(item["name"] for item in environments) != ["production", "staging"]:
            fail(where, "listEnvironments must contain production and staging exactly once")
        for environment in environments:
            check_environment(where, environment)
        if operation == "getEnvironment":
            if response.get("name") != case["request"].get("environment"):
                fail(where, "environment must match request")
            if response not in primary("environments.json")["items"]:
                fail(where, "getEnvironment must match listEnvironments")


def check_keys_and_actors(where: str, case: dict, context: dict) -> None:
    operation, response = case["operation"], case["response"]
    if operation == "listBackendKeys":
        for key in response["items"]:
            typeid(where, key.get("id"), "key")
            if key.get("environment") not in {"production", "staging"}:
                fail(where, "backend key requires a known environment")
            expected_prefix = "mlk_prod_sk_" if key.get("environment") == "production" else "mlk_stg_sk_"
            if key.get("prefix") != expected_prefix:
                fail(where, "backend key prefix must match its environment")
    actors = [key.get("created_by") for key in response.get("items", [])] if operation == "listBackendKeys" else [response.get("updated_by")]
    for actor in actors:
        if actor and actor.get("user_id"):
            typeid(where, actor["user_id"], "usr")


def check_event_names(where: str, case: dict) -> None:
    """Editor suggestions: at most 1000, unique, `events_7d` descending, ties by name."""
    if case["operation"] != "listEventNames":
        return
    items = case["response"]["items"]
    if len(items) > EVENT_NAME_SUGGESTIONS:
        fail(where, f"listEventNames offers at most {EVENT_NAME_SUGGESTIONS} names")
    if len({item["name"] for item in items}) != len(items):
        fail(where, "event names must be unique")
    ranks = [(-item["events_7d"], item["name"].encode()) for item in items]
    if ranks != sorted(ranks):
        fail(where, "event names must go by events_7d descending, then by name")


def check_property_keys(where: str, case: dict) -> None:
    """The key registry: at most 400 unique keys, `events_7d` descending, ties by key; without
    `over_project_limit` at most 100 live keys (status ≠ deleted) are listed; seen dates in order; a hold of
    held keys (`property_key_hold`, 4-13 S1) began no later than now."""
    if case["operation"] != "listPropertyKeys":
        return
    response = case["response"]
    items = response["items"]
    if len(items) > LISTED_PROPERTY_KEYS:
        fail(where, f"listPropertyKeys lists at most {LISTED_PROPERTY_KEYS} keys")
    if len({item["key"] for item in items}) != len(items):
        fail(where, "property keys must be unique")
    ranks = [(-item["events_7d"], item["key"].encode()) for item in items]
    if ranks != sorted(ranks):
        fail(where, "property keys must go by events_7d descending, then by key")
    live = sum(item["status"] != "deleted" for item in items)
    if not response["over_project_limit"] and live > LIVE_PROPERTY_KEYS:
        fail(where, f"{live} live keys listed: over_project_limit must be true above {LIVE_PROPERTY_KEYS}")
    for item in items:
        if len(set(item["value_types"])) != len(item["value_types"]):
            fail(where, f"{item['key']}: value_types repeat a type")
        first, last = item.get("first_seen_on"), item.get("last_seen_on")
        if first and last and first > last:
            fail(where, f"{item['key']}: first_seen_on is after last_seen_on")
    hold = response.get("property_key_hold")
    if hold and parse_instant(hold["held_at"]) > parse_instant(case["request"]["now"]):
        fail(where, "property_key_hold.held_at is later than now")


def check_response(where: str, case: dict, context: dict) -> None:
    check_credentials(where, case["response"])
    operation = case["operation"]
    needs_org = operation not in {"getSession", "listOrganizations"}
    needs_project = needs_org and operation != "listProjects"
    for parameter, field, prefix, required in (
        ("org_id", "organization_id", "org", needs_org),
        ("project_id", "project_id", "prj", needs_project),
    ):
        if required:
            typeid(where, context.get(field), prefix)
            if case["request"].get(parameter) != context.get(field):
                fail(where, f"request {parameter} must match context")
    check_organizations(where, case, context)
    check_catalog(where, case, context)
    check_resources(where, case, context)
    check_keys_and_actors(where, case, context)
    check_event_names(where, case)
    check_property_keys(where, case)
