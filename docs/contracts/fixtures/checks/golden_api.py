"""Golden cases against the query API contract (G-10, G-25): ids, operations and parameters.

A golden request names an OpenAPI `operationId` and its query (and path)
parameters by their HTTP names, so the harness calls the real endpoint and
nothing is translated by hand. `org_id` and `project_id` come from `project`.
"""
from __future__ import annotations

from .common import fail
from .ids import typeid

IMPLIED_PATH = {"org_id", "project_id"}
# HTTP names, exactly as declared by each OpenAPI operation.
PERIOD = {"environment", "from", "to", "timezone", "filter"}
COMPARABLE = PERIOD | {"compare"}
MODELLED = {"getOverviewReport": (COMPARABLE | {"goal_id"}, set()),
            "getFunnelReport": (PERIOD, {"funnel_id"}),
            "getBreakdownReport": (COMPARABLE | {"goal_id", "limit", "search"}, {"dimension"}),
            "getTimeseriesReport": (COMPARABLE | {"goal_id", "metric", "interval"}, set()),
            "getGoalsReport": (COMPARABLE, set()),
            "getPortfolioReport": ({"environment", "from", "to", "compare"}, set()),
            "getRealtimeReport": ({"environment"}, set())}


def check_scope(where: str, case: dict, scope: dict, query: dict) -> None:
    project = case["project"]
    expected = {"organization_id": typeid("org", project["organization_id"]),
                "project_id": typeid("prj", project["project_id"]),
                "environment": query["environment"]}
    if scope != expected:
        fail(where, f"scope {scope} != {expected} (TypeID of project ids, requested environment)")


def operations(document: dict) -> dict[str, list[dict]]:
    """operationId -> declared parameters (path-level first)."""
    found = {}
    for item in document["paths"].values():
        shared = item.get("parameters", [])
        for operation in item.values():
            if isinstance(operation, dict) and "operationId" in operation:
                found[operation["operationId"]] = shared + operation.get("parameters", [])
    return found


def operation_objects(document: dict) -> dict[str, dict]:
    """operationId -> the OpenAPI operation object (responses, requestBody, x-required-role)."""
    return {operation["operationId"]: operation for item in document["paths"].values()
            for operation in item.values() if isinstance(operation, dict) and "operationId" in operation}


def request_body_schema(document: dict, operation: str) -> dict | None:
    """The JSON schema of the operation's request body, or None when it takes none."""
    body = operation_objects(document).get(operation, {}).get("requestBody")
    return body["content"]["application/json"]["schema"] if body else None


def resolve_parameter(document: dict, parameter: dict) -> dict:
    if "$ref" not in parameter:
        return parameter
    name = parameter["$ref"].rsplit("/", 1)[-1]
    return document["components"]["parameters"][name]


def check_request(where: str, case: dict, request: dict, schemas) -> None:
    operation, query, path = request["operation"], request["query"], request.get("path", {})
    if operation not in MODELLED:
        fail(where, f"operation {operation} is not a golden report operation")
        return
    query_names, path_names = MODELLED[operation]
    for name in set(query) - query_names:
        fail(where, f"query parameter {name} is not modelled by the reference model")
    if set(path) != path_names:
        fail(where, f"path parameters {sorted(path)} != {sorted(path_names)}")
    if "goal_id" in query and query["goal_id"] not in {goal["id"] for goal in case["project"].get("goals", [])}:
        fail(where, f"goal_id {query['goal_id']} is not defined in project.goals")
    if "funnel_id" in path and path["funnel_id"] not in {f["id"] for f in case["project"].get("funnels", [])}:
        fail(where, f"funnel_id {path['funnel_id']} is not defined in project.funnels")
    if schemas is None:
        return
    document = schemas.document
    parameters = [resolve_parameter(document, p) for p in operations(document).get(operation, [])]
    if not parameters:
        fail(where, f"operation {operation} not found in api.openapi.yaml")
        return
    for location, given in (("query", query), ("path", path)):
        declared = {p["name"]: p for p in parameters if p["in"] == location}
        for name in given:
            if name not in declared:
                fail(where, f"{location} parameter {name} is not declared by {operation}")
            else:
                for error in schemas.inline(declared[name]["schema"])(given[name]):
                    fail(where, f"{location}.{name}: {error}")
        for name, parameter in declared.items():
            if parameter.get("required") and name not in given and name not in IMPLIED_PATH:
                fail(where, f"required {location} parameter {name} is missing")


def check_project_definitions(where: str, case: dict, schemas) -> None:
    project = case["project"]
    for gap in project.get("data_gaps", []):
        if gap.get("environment") not in project["environments"]:
            fail(where, f"data gap {gap.get('from')}: environment must name one of project.environments")
    for funnel in project.get("funnels", []):
        if any(step.get("source_class", "public_browser") != "public_browser" for step in funnel["steps"]):
            fail(where, f"funnel {funnel['id']}: steps are browser-only (metrics.md «Воронка»)")
    if schemas is None:
        return
    checks = [("GoalId", goal["id"]) for goal in project.get("goals", [])]
    checks += [("StepMatch", goal["match"]) for goal in project.get("goals", [])]
    checks += [("FunnelId", funnel["id"]) for funnel in project.get("funnels", [])]
    checks += [("FunnelWindow", funnel["window"]) for funnel in project.get("funnels", [])]
    checks += [("StepMatch", step) for funnel in project.get("funnels", []) for step in funnel["steps"]]
    # A declared gap is a `data_gaps` row of one environment; the API object has no environment field.
    checks += [("DataGap", {k: v for k, v in gap.items() if k != "environment"}) for gap in project.get("data_gaps", [])]
    for component, value in checks:
        for error in schemas.openapi(component)(value):
            fail(where, f"project {component}: {error}")
