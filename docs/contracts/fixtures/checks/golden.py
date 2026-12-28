"""Golden cases (metrics.md «Эталонный набор»): inputs → ingest results, usage and reports.

Every expectation is checked twice: by schema (event.schema.json, OpenAPI) and
against the reference models (refingest.py, refreport.py) that rebuild it from
the inputs alone.
"""
from __future__ import annotations

from datetime import date, timedelta, timezone
from pathlib import Path

from .common import FIXTURES, NegativeCase, fail, load_json, parse_instant
from .golden_api import check_project_definitions, check_request, check_scope
from .refingest import SINGLE_STATUS, Decision, Ingestion
from .refmodel import ProjectClock, canonical_tz
from .refreport import CaseModel, Numbers
from .refbreakdown import breakdown, goals
from .reffilter import filter_requires_raw, parsed_filters
from .refportfolio import portfolio
from .refrealtime import realtime
from .reftimeseries import instant, timeseries
from .rules import ReportContext, as_fraction, check_funnel, check_metric, check_shape, round4, same_number
from .vectors import normalize_ip, normalize_user_agent

# Clock procedure (fixtures/README.md «Часы и момент отчёта», N3-17): a report runs at moment M —
# its `now`, or this constant when the request has none; the worker clock is set to M before it.
MOMENT_WITHOUT_NOW = parse_instant("2026-12-02T00:00:31Z")
WATERMARK_LAG = timedelta(seconds=31)  # processed_until = M − 31 s (ADR-0002 п. 4, watermark)


def check_visitor_aliases(where: str, case: dict) -> None:
    """Same alias <=> same (environment, active zone, analytic day, IP/64, trimmed UA)."""
    clock = ProjectClock(case["project"])
    alias_to_key: dict[str, tuple] = {}
    key_to_alias: dict[tuple, str] = {}
    for item in case["inputs"]:
        alias = item.get("visitor")
        client = item.get("client") or {}
        needs_alias = item["source_class"] == "public_browser" and item.get("device_type") != "bot"
        if needs_alias and client.get("ip") is not None and not alias:
            fail(where, f"seq {item['seq']}: a browser input with an IP needs a visitor alias")
        if not alias or client.get("ip") is None:
            continue
        received = parse_instant(item["received_at"])
        zone = clock.zone_at(received)
        key = (item["environment"], canonical_tz(zone.key), clock.analytic_date(received),
               normalize_ip(client["ip"]), normalize_user_agent(client.get("user_agent")))
        if alias_to_key.setdefault(alias, key) != key or key_to_alias.setdefault(key, alias) != alias:
            fail(where, f"seq {item['seq']}: visitor alias {alias} is inconsistent with IP/UA/day")


def check_result(where: str, actual: dict, decision, source_class: str) -> None:
    expected = {"index": decision.index, "event_id": decision.event_id, "status": decision.status}
    if decision.code:
        expected["code"] = decision.code
    if source_class == "trusted_server" and decision.status in ("accepted", "duplicate"):
        expected["accepted_at"] = decision.accepted_at.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
    if decision.original_event_id:
        expected["original_event_id"] = decision.original_event_id
    if actual != expected:
        fail(where, f"result {actual} != model {expected}")


def check_ingest(where: str, case: dict, ingestion: Ingestion, schemas) -> None:
    results = {result["seq"]: result for result in case["expected"]["ingest"]}
    if len(results) != len(case["expected"]["ingest"]):
        fail(where, "expected.ingest has duplicate seq entries")
    if sorted(results) != sorted(item["seq"] for item in case["inputs"]):
        fail(where, "expected.ingest must have exactly one entry per input seq")
    for item in sorted(case["inputs"], key=lambda i: i["seq"]):
        decisions = ingestion.submit(item)
        result = results.get(item["seq"])
        if result is None:
            continue
        seq_where = f"{where} seq {item['seq']}"
        if len(result["results"]) != len(decisions):
            fail(seq_where, "one result per event of the body")
        for actual, decision in zip(result["results"], decisions):
            check_result(seq_where, actual, decision, item["source_class"])
        if "flags" in item and item["flags"] != [list(decision.flags) for decision in decisions]:
            fail(seq_where, f"stored flags {item['flags']} != model {[list(d.flags) for d in decisions]}")
        single = "events" not in item["body"]
        http = SINGLE_STATUS[decisions[0].status] if single else 202
        if result["http_status"] != http:
            fail(seq_where, f"http_status {result['http_status']} != {http}")
        if single and http >= 400 and result.get("error_code") != decisions[0].code:
            fail(seq_where, "error_code must equal the logical result code")
        if http == 202 and "error_code" in result:
            fail(seq_where, "a 202 response has no error_code")
        if schemas and result["http_status"] == 202:
            body = {"results": result["results"], **({"batch_id": item["body"]["batch_id"]} if "batch_id" in item["body"] else {})}
            for error in schemas.openapi("IngestResult")(body):
                fail(seq_where, f"IngestResult: {error}")


def check_usage(where: str, case: dict, ingestion: Ingestion) -> None:
    usage: dict[tuple, list[int]] = {}
    for event in ingestion.accepted:
        row = usage.setdefault((event.environment, event.accepted_at.astimezone(timezone.utc).strftime("%Y-%m")), [0, 0])
        row[0] += 1
        row[1] += int(event.environment == "production" and not event.is_bot and not event.is_engagement)
    for row in case["expected"]["usage"]:
        if row["environment"] != "production" and row["billable"] != 0:
            fail(where, f"{row['environment']} usage must not be billable")
    expected = {(row["environment"], row["period_utc"]): [row["accepted"], row["billable"]] for row in case["expected"]["usage"]}
    if expected != usage:
        fail(where, f"usage {expected} != model {usage}")


METRICS_V = 1
DERIVED = {"views_per_visit", "bounce_rate", "visit_duration", "conversion_rate"}
FRACTIONS = {"bounce_rate", "conversion_rate"}


def same(actual, expected) -> bool:
    return actual is not None and as_fraction(actual) == expected


def compare_current(where: str, metric: dict, model: Numbers) -> None:
    key = metric["key"]
    if model.value is None:
        if metric.get("value") is not None or metric.get("reason") != model.reason:
            fail(where, f"{key}: model gives null with reason {model.reason}")
        for field, expected in (("numerator", model.numerator), ("denominator", model.denominator)):
            if field in metric and expected is not None and not same(metric[field], expected):
                fail(where, f"{key}.{field} {metric[field]} != model {expected}")
    elif key in DERIVED:
        if not same(metric.get("numerator"), model.numerator) or not same(metric.get("denominator"), model.denominator):
            fail(where, f"{key}: {metric.get('numerator')}/{metric.get('denominator')} != model {model.numerator}/{model.denominator}")
    elif not same(metric.get("value"), model.value):
        fail(where, f"{key}: value {metric.get('value')} != model {model.value}")


def compare_previous(where: str, metric: dict, model: Numbers) -> None:
    key = metric["key"]
    if model.value is None:
        if metric.get("previous") is not None or metric.get("previous_reason") != model.reason:
            fail(where, f"{key}: model previous is null with previous_reason {model.reason}")
    elif "previous_reason" in metric:
        fail(where, f"{key}: previous_reason without a null previous")
    elif key in FRACTIONS:
        if (not same(metric.get("previous_numerator"), model.numerator)
                or not same(metric.get("previous_denominator"), model.denominator)):
            fail(where, f"{key}: previous {metric.get('previous_numerator')}/{metric.get('previous_denominator')}"
                        f" != model {model.numerator}/{model.denominator}")
    elif key in DERIVED:
        if "previous_numerator" in metric and (not same(metric["previous_numerator"], model.numerator)
                                               or not same(metric.get("previous_denominator"), model.denominator)):
            fail(where, f"{key}: previous {metric['previous_numerator']}/{metric.get('previous_denominator')}"
                        f" != model {model.numerator}/{model.denominator}")
        if not same_number(metric.get("previous"), round4(model.value)):
            fail(where, f"{key}: previous {metric.get('previous')} != model {round4(model.value)}")
    elif not same(metric.get("previous"), model.value):
        fail(where, f"{key}: previous {metric.get('previous')} != model {model.value}")


def report_moment(now):
    """Moment M of a report: `now`, or the set's constant for a report without `now`."""
    return now or MOMENT_WITHOUT_NOW


def check_freshness(where: str, model: CaseModel, response: dict, query: dict, incomplete: bool, now) -> None:
    """`is_complete` ⇔ `processed_until` ≥ end of the period; a period with today is never complete.

    `processed_until` is pinned by the clock procedure: exactly M − 31 s.
    """
    zone, _ = model.report_zone(query)
    freshness = response["freshness"]
    processed = parse_instant(freshness["processed_until"])
    expected_watermark = report_moment(now) - WATERMARK_LAG
    if processed != expected_watermark:
        fail(where, f"freshness.processed_until must be the report moment − 31 s: {expected_watermark.isoformat()}")
    closed = processed >= model.boundary(date.fromisoformat(query["to"]) + timedelta(1), zone)
    if freshness["is_complete"] != closed:
        fail(where, f"freshness.is_complete must be {closed}: processed_until vs the end of the period")
    if incomplete and freshness["is_complete"]:
        fail(where, "freshness.is_complete must be false while the period includes today")
    if processed > parse_instant(response["generated_at"]):
        fail(where, "freshness.processed_until is later than generated_at")


def check_period(where: str, model: CaseModel, response: dict, query: dict, now) -> None:
    incomplete = model.is_incomplete(query, now)
    expected = {"from": query["from"], "to": query["to"],
                "timezone": canonical_tz(query.get("timezone") or model.project_tz),
                "is_current_interval_incomplete": incomplete}
    if response["period"] != expected:
        fail(where, f"period {response['period']} != {expected}")
    check_freshness(where, model, response, query, incomplete, now)
    if response.get("metrics_v") != METRICS_V:
        fail(where, f"metrics_v must be {METRICS_V} (metrics.md)")
    gaps = model.expected_gaps(query, now)
    if response.get("data_gaps") != gaps:
        fail(where, f"data_gaps {response.get('data_gaps')} != model {gaps}")


def check_overview(where: str, case: dict, model: CaseModel, request: dict, data: dict) -> None:
    query, now = request["query"], _now(request)
    goals = {goal["id"]: goal["match"] for goal in case["project"].get("goals", [])}
    goal = goals.get(query.get("goal_id"))
    zone, _ = model.report_zone(query)
    window = model.current(query, now)
    comparison = model.comparison(query, now)
    expected_comparison = {k: v for k, v in comparison.items() if not k.startswith("_")} if comparison else None
    if data.get("comparison") != expected_comparison:
        fail(where, f"comparison {data.get('comparison')} != model {expected_comparison}")
    context = ReportContext(case, query, data, goal, model.fully_covered(window, zone, query["environment"]))
    check_shape(where, data["metrics"], context)
    current = model.metrics(query, window, goal)
    previous_window = model.previous_window(comparison)
    previous = model.metrics(query, previous_window, goal) if previous_window else None
    for metric in data["metrics"]:
        check_metric(where, metric, context)
        if metric["key"] in current:
            compare_current(where, metric, current[metric["key"]])
        if previous and metric["key"] in previous:
            compare_previous(where, metric, previous[metric["key"]])


def check_funnel_report(where: str, case: dict, model: CaseModel, request: dict, data: dict) -> None:
    query = request["query"]
    funnel = model.funnels.get(request.get("path", {}).get("funnel_id"))
    if funnel is None:
        fail(where, "funnel report without a funnel_id defined in project.funnels")
        return
    steps, reason = model.funnel_steps(query, model.current(query, _now(request)), funnel)
    context = ReportContext(case, query, data, None, reason == "data_unavailable")
    check_funnel(where, data["funnel"], context, funnel)
    actual = None if data["funnel"].get("steps") is None else [step["visitors"] for step in data["funnel"]["steps"]]
    if actual != steps:
        fail(where, f"funnel step visitors {actual} != model {steps}")
    if steps is None and data["funnel"].get("reason") != reason:
        fail(where, f"undefined funnel: reason {data['funnel'].get('reason')} != model {reason}")


BLOCKS = {"getOverviewReport": ("metrics", "comparison", "filters"), "getFunnelReport": ("funnel", "filters"),
          "getBreakdownReport": ("breakdown", "comparison", "filters"),
          "getTimeseriesReport": ("timeseries", "comparison", "filters"),
          "getGoalsReport": ("goals", "comparison", "filters")}


def compare_block(where: str, actual, expected) -> None:
    """Report the first differing leaf, so negative cases target a precise rule."""
    if isinstance(expected, dict) and isinstance(actual, dict):
        if set(actual) != set(expected):
            fail(where, f"fields {sorted(actual)} != model {sorted(expected)}")
        for key in sorted(set(actual) & set(expected)):
            compare_block(f"{where}.{key}", actual[key], expected[key])
    elif isinstance(expected, list) and isinstance(actual, list):
        if len(actual) != len(expected):
            fail(where, f"length {len(actual)} != model {len(expected)}")
        for index, (given, wanted) in enumerate(zip(actual, expected)):
            compare_block(f"{where}[{index}]", given, wanted)
    elif actual != expected or isinstance(actual, bool) != isinstance(expected, bool):
        fail(where, f"{actual!r} != model {expected!r}")


def check_filters(where: str, actual, expected: list[dict]) -> None:
    """Validate the exact canonical grouping and byte order (consilium 3-14)."""
    if not isinstance(actual, list):
        fail(where, "filters must list the applied predicates")
        return
    compare_block(where, actual, expected)


def _now(request: dict):
    return parse_instant(request["now"]) if "now" in request else MOMENT_WITHOUT_NOW


def check_comparison_omitted(where: str, node) -> None:
    """A failed comparison contributes no data, even if the current metric is valid."""
    fields = {"comparison", "previous", "previous_reason", "previous_numerator", "previous_denominator",
              "change", "change_kind", "change_reason"}
    if isinstance(node, dict):
        if fields & node.keys():
            fail(where, f"unavailable comparison must omit fields {sorted(fields & node.keys())}")
        for key, value in node.items():
            check_comparison_omitted(f"{where}.{key}", value)
    elif isinstance(node, list):
        for index, value in enumerate(node):
            check_comparison_omitted(f"{where}[{index}]", value)


def check_report(where: str, case: dict, model: CaseModel, report: dict, schemas) -> None:
    request, response = report["request"], report["response"]
    check_request(where, case, request, schemas)
    operation = request["operation"]
    now = _now(request)
    moment = report_moment(now)
    watermark = moment - WATERMARK_LAG if request.get("worker_has_watermark", True) else None
    floor = case["project"].get("raw_floor_date")
    query = request["query"]
    if "from" in query and date.fromisoformat(query["from"]) > model.report_day(now, model.report_zone(query)[0]):
        # m3-35 (metrics.md «Правила периода»): a future `from` is refused, never a zero report.
        expected = {"fields": [{"path": "query.from", "code": "period_in_future"}]}
        if (report.get("status") != 422 or response.get("code") != "validation_failed"
                or response.get("details") != expected):
            fail(where, "from after today in the report timezone requires 422 validation_failed/period_in_future")
        elif schemas:
            for error in schemas.openapi("Error")(response):
                fail(where, error)
        return
    needs_raw = ("from" in query and query.get("filter") and filter_requires_raw(model, query, model.current(query, now)))
    if floor and needs_raw and query["from"] < floor:
        from .dto_reports import check_raw_limit
        if report.get("status") != 422 or response.get("code") != "raw_not_retained":
            fail(where, "folded single filter before raw_floor_date requires 422 raw_not_retained")
            return
        if schemas:
            for error in schemas.openapi("Error")(response):
                fail(where, error)
        check_raw_limit(where, response["code"], response.get("details", {}).get("allowed_period"), query, floor)
        return
    if report.get("status", 200) != 200:
        fail(where, "report has no modelled error for this request")
        return
    comparison = model.comparison(query, now) if "from" in query else None
    previous = model.previous_window(comparison)
    previous_needs_raw = (previous and query.get("filter") and filter_requires_raw(model, query, previous))
    if floor and previous_needs_raw and previous.start.isoformat() < floor:
        from .dto_reports import check_raw_limit
        errors = response.get("errors", [])
        if (len(errors) != 1 or errors[0].get("block") != "comparison"
                or errors[0].get("code") != "raw_not_retained"):
            fail(where, "folded comparison filter before raw_floor_date requires errors[comparison/raw_not_retained]")
        else:
            old_query = {**query, "from": comparison["from"], "to": comparison["to"]}
            check_raw_limit(where, errors[0]["code"], errors[0].get("details", {}).get("allowed_period"), old_query, floor)
        # The unavailable block has no comparison or previous fields; current metrics remain exact.
        check_comparison_omitted(f"{where}.data", response.get("data"))
        request = {**request, "query": {**query, "compare": "none"}}
    elif response.get("errors"):
        fail(where, "report has no modelled partial error for this request")
    if operation in ("getRealtimeReport", "getPortfolioReport"):
        schema = "RealtimeReport" if operation == "getRealtimeReport" else "PortfolioReport"
        if schemas:
            for error in schemas.openapi(schema)(response):
                fail(where, error)
        if operation == "getRealtimeReport":
            check_scope(where, case, response["scope"], request["query"])
            expected = {"version": 1, "scope": response["scope"], "generated_at": instant(moment),
                        **realtime(model, request["query"]["environment"], moment, watermark)}
        else:
            expected = portfolio(case, request["query"], moment, watermark)
            # Project order is not prescribed by the contract.
            response = {**response, "projects": sorted(response["projects"], key=lambda row: row["project_id"])}
            expected["projects"] = sorted(expected["projects"], key=lambda row: row["project_id"])
        compare_block(where, response, expected)
        return
    if schemas:
        for error in schemas.openapi("ReportEnvelope")(response):
            fail(where, error)
    check_scope(where, case, response["scope"], request["query"])
    check_period(where, model, response, request["query"], _now(request))
    data = response["data"]
    if "filter" in request["query"]:
        check_filters(f"{where}.filters", data.get("filters"), parsed_filters(request["query"]))
    elif data.get("filters"):
        fail(where, "filters without a requested filter")
    allowed = BLOCKS.get(request["operation"], ())
    if not allowed:
        return  # check_request already reported the unsupported operation
    if not set(data) <= set(allowed) or allowed[0] not in data:
        fail(where, f"{request['operation']} returns blocks {list(allowed)}, got {list(data)}")
        return
    if request["operation"] == "getOverviewReport":
        check_overview(where, case, model, request, data)
    elif request["operation"] == "getFunnelReport":
        check_funnel_report(where, case, model, request, data)
    else:
        if operation == "getBreakdownReport":
            expected = breakdown(model, request, now)
        elif operation == "getTimeseriesReport":
            expected = timeseries(model, request["query"], now)
        else:
            expected = goals(model, case, request["query"], now)
            data = {**data, "goals": {"rows": sorted(data["goals"]["rows"], key=lambda row: row["goal_id"])}}
            expected["goals"]["rows"] = sorted(expected["goals"]["rows"], key=lambda row: row["goal_id"])
        if "filter" in request["query"]:
            expected["filters"] = parsed_filters(request["query"])
        elif data.get("filters") == []:
            expected["filters"] = []
        compare_block(where, data, expected)


def _in_order(case: dict) -> list[dict]:
    return sorted(case["inputs"], key=lambda item: item["seq"])


def _shifted(item: dict, offset: timedelta) -> dict:
    received = parse_instant(item["received_at"]) + offset
    return {**item, "received_at": received.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")}


def _resend_expectation(original: Decision) -> Decision:
    """Case 12: accepted → duplicate with the original accepted_at; any other result is unchanged."""
    if original.status != "accepted":
        return original
    return Decision(original.index, original.event_id, "duplicate", None, original.accepted_at)  # no new flags


def check_resend(where: str, target: dict, offset: timedelta) -> None:
    """Resend every input right after it, before the next one; results, usage and reports must hold."""
    baseline = Ingestion(target)
    for item in _in_order(target):
        baseline.submit(item)
    ingestion = Ingestion(target)
    for item in _in_order(target):
        first = ingestion.submit(item)
        again = ingestion.submit(_shifted(item, offset))
        for original, repeat in zip(first, again):
            expected = _resend_expectation(original)
            if repeat != expected:
                fail(where, f"{target['case']}#{item['seq']} index {original.index}: resend gives "
                            f"{repeat.status}/{repeat.code}, procedure expects {expected.status}/{expected.code}")
    if ingestion.accepted != baseline.accepted:
        fail(where, f"{target['case']}: resends change the accepted events, so usage and reports would change")
    for child in target.get("additional_projects", []):
        check_resend(f"{where} project {child['project']['project_id']}", child, offset)


def check_replay(where: str, case: dict) -> None:
    resend = case.get("resend", {})
    offset_ms = resend.get("received_at_offset_ms")
    if resend.get("order") != "interleaved" or not isinstance(offset_ms, int) or isinstance(offset_ms, bool):
        fail(where, "resend must be {order: interleaved, received_at_offset_ms: <integer>}")
        return
    for name in case["applies_to"]:
        path = FIXTURES / "golden" / name
        if not path.exists():
            fail(where, f"applies_to references missing {name}")
            continue
        check_resend(where, load_json(path), timedelta(milliseconds=offset_ms))
    others = {path.name for path in golden_paths()} - {f"{case['case']:02d}-{case['id']}.json"}
    if set(case["applies_to"]) != others:
        fail(where, f"applies_to must list every other golden case: {sorted(others ^ set(case['applies_to']))}")


def check_case(where: str, case: dict, schemas) -> None:
    if case.get("kind") == "replay":
        check_replay(where, case)
        return
    try:
        ProjectClock(case["project"])
    except ValueError as error:
        fail(where, str(error))
        return
    check_project_definitions(where, case, schemas)
    for child in case.get("additional_projects", []):
        if child.get("additional_projects"):
            fail(where, "additional_projects must not nest")
        check_case(f"{where} project {child['project']['project_id']}", child, schemas)
    for item in case["inputs"]:
        if item["environment"] not in case["project"]["environments"]:
            fail(where, f"seq {item['seq']} uses unknown environment")
        validate = (schemas.batch if "events" in item["body"] else schemas.event) if schemas else None
        for error in validate(item["body"]) if validate else []:
            fail(where, f"seq {item['seq']} body: {error}")
    check_visitor_aliases(where, case)
    received = [parse_instant(item["received_at"]) for item in _in_order(case)]
    if received != sorted(received):
        fail(where, "inputs must be in time order: received_at may not decrease along seq")
    if received and max(received) > MOMENT_WITHOUT_NOW - WATERMARK_LAG:
        fail(where, "an input is received after the watermark of a report without `now` (M − 31 s): raise the constant")
    ingestion = Ingestion(case)
    check_ingest(where, case, ingestion, schemas)
    check_usage(where, case, ingestion)
    model = CaseModel(case, ingestion.accepted)
    for event in model.events_inside_gaps():
        fail(where, f"event {event.event_id} accepted at {event.accepted_at} lies inside a declared gap of {event.environment}")
    for index, report in enumerate(case["expected"]["reports"]):
        try:
            check_report(f"{where} report {index}", case, model, report, schemas)
        except ValueError as error:
            fail(f"{where} report {index}", str(error))


def golden_paths() -> list[Path]:
    return sorted((FIXTURES / "golden").glob("*.json"))


def check(schemas) -> int:
    from .golden_clock import check as check_clock
    check_clock()
    for path in golden_paths():
        try:
            check_case(f"golden/{path.name}", load_json(path), schemas)
        except (KeyError, TypeError, ValueError, StopIteration) as error:
            fail(f"golden/{path.name}", f"malformed case: {error!r}")
    return len(golden_paths())


from .golden_negative import negative_cases  # noqa: E402
