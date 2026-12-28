"""Engagement cases (ADR-0011): golden-format cases with signals, and the payload vectors.

They live apart from golden/ because every other consumer of the golden set
(SDK contract tests, the frozen journal records of e2e-golden) predates the
signal. A case is checked by the golden rules, then `expected.time_on_page`
is rebuilt from the inputs, and every other metric must be the one of the same
inputs without the signals.
"""
from __future__ import annotations

import copy
import dataclasses
from collections.abc import Callable
from pathlib import Path

from .common import FIXTURES, NegativeCase, fail, load_json
from .golden import _now, check_case, compare_block
from .refbreakdown import time_on_page_by_path
from .refengagement import total
from .refingest import Ingestion
from .refmodel import Event
from .refreport import CaseModel
from .vectors import check_fingerprint_doc

VECTORS = FIXTURES / "vectors" / "engagement.json"
UA_DIMENSIONS = ("browser", "os", "device_type")


def engagement_paths() -> list[Path]:
    return sorted((FIXTURES / "engagement").glob("*.json"))


def _model(case: dict, with_signals: bool = True) -> CaseModel:
    ingestion = Ingestion(case)
    for item in sorted(case["inputs"], key=lambda item: item["seq"]):
        ingestion.submit(item)
    return CaseModel(case, [event for event in ingestion.accepted if with_signals or not event.is_engagement])


def check_signals_change_nothing(where: str, case: dict) -> None:
    with_signals, without = _model(case), _model(case, with_signals=False)
    if not with_signals.signals and case["expected"]["time_on_page"][0]["metric"]["denominator"]:
        fail(where, "a case with engaged time needs an accepted signal")
    goals = [None, *with_signals.goals.values()]
    for entry in case["expected"]["time_on_page"]:
        query, now = entry["query"], _now(entry)
        window = with_signals.current(query, now)
        for goal in goals:
            if with_signals.metrics(query, window, goal) != without.metrics(query, window, goal):
                fail(where, "signals change a metric other than time_on_page")


def check_reports_have_no_visitor(where: str, signals: list[Event]) -> None:
    """privacy.md: a report next to a visitor would tie the visitor-days on both sides of midnight."""
    for signal in signals:
        if signal.visitor is not None or signal.is_bot or any(dict(signal.dimensions).get(key) for key in UA_DIMENSIONS):
            fail(where, f"report {signal.event_id} is stored with a visitor or a User-Agent field")


def check_engagement_case(where: str, case: dict, schemas) -> None:
    check_case(where, case, schemas)
    if not case["expected"].get("time_on_page"):
        fail(where, "expected.time_on_page must have at least one entry")
        return
    check_signals_change_nothing(where, case)
    model = _model(case)
    check_reports_have_no_visitor(where, model.signals)
    for index, entry in enumerate(case["expected"]["time_on_page"]):
        query, now = entry["query"], _now(entry)
        expected = total(model, query, now)
        if "by_path" in entry:
            expected["by_path"] = time_on_page_by_path(model, query, now, entry["by_path"]["limit"])
        actual = {key: value for key, value in entry.items() if key not in ("query", "now")}
        compare_block(f"{where} time_on_page {index}", actual, expected)


def check_payloads(where: str, payloads: list[dict], validate_event) -> None:
    """The schema half of the rule; `rejected_by: source` is code (the schema does not know the source)."""
    for vector in payloads:
        by_schema = vector.get("rejected_by") == "schema"
        if validate_event and bool(list(validate_event(vector["payload"]))) != by_schema:
            fail(where, f"{vector['id']}: the schema must {'refuse' if by_schema else 'accept'} the payload")
        if vector.get("rejected_by") == "source" and vector["source_class"] == "public_browser":
            fail(where, f"{vector['id']}: rejected_by source needs a server payload")


def check(schemas) -> int:
    paths = engagement_paths()
    for path in paths:
        try:
            check_engagement_case(f"engagement/{path.name}", load_json(path), schemas)
        except (KeyError, TypeError, ValueError, StopIteration) as error:
            fail(f"engagement/{path.name}", f"malformed case: {error!r}")
    doc = load_json(VECTORS)
    validate_event = schemas.event if schemas else None
    check_fingerprint_doc("vectors/engagement.json", doc, validate_event)
    check_payloads("vectors/engagement.json", doc["payloads"], validate_event)
    return len(paths) + len(doc["vectors"]) + len(doc["payloads"])


def _mutated(file_name: str, mutate: Callable[[dict], object]) -> Callable[[object], None]:
    def run(schemas) -> None:
        case = copy.deepcopy(load_json(FIXTURES / "engagement" / file_name))
        mutate(case)
        check_engagement_case(f"selftest:engagement/{file_name}", case, schemas)
    return run


def _total(case: dict, index: int = 0) -> dict:
    return case["expected"]["time_on_page"][index]["metric"]


def _rows(case: dict, report: int) -> list[dict]:
    return case["expected"]["reports"][report]["response"]["data"]["breakdown"]["rows"]


def negative_cases() -> list[NegativeCase]:
    summed = lambda c: _total(c).update(numerator=105, value=105)  # 15 + 45 + 45: a sum instead of the maximum
    orphan = lambda c: _total(c).update(numerator=70, denominator=2, value=35)
    after_midnight = lambda c: _total(c).update(numerator=900, value=900)
    zero = lambda c: _total(c, 0).update(value=0)
    billed = lambda c: c["expected"]["usage"][0].update(billable=c["expected"]["usage"][0]["accepted"])
    no_column = lambda c: _rows(c, 1)[0]["metrics"].pop(5)
    foreign_column = lambda c: _rows(c, 5)[0]["metrics"].insert(5, _rows(c, 1)[0]["metrics"][5])
    lost_other = lambda c: c["expected"]["time_on_page"][0]["by_path"].update(other=None)

    double = lambda c: _total(c).update(numerator=90, denominator=3, value=30)  # v1 and v2 counted apart

    def with_visitor(schemas) -> None:
        signals = _model(load_json(FIXTURES / "engagement" / "04-across-midnight.json")).signals
        check_reports_have_no_visitor("selftest:engagement", [dataclasses.replace(signals[-1], visitor="v1-next-day")])

    def loose_payload(schemas) -> None:
        payloads = copy.deepcopy(load_json(VECTORS)["payloads"])
        next(v for v in payloads if v.get("rejected_by") == "schema").pop("rejected_by")
        check_payloads("selftest:vectors/engagement.json", payloads, schemas.event)

    return [
        NegativeCase("engagement: reports summed instead of the maximum",
                     _mutated("01-max-of-reports.json", summed), expect="numerator"),
        NegativeCase("engagement: a report without its pageview is counted",
                     _mutated("03-orphan-report.json", orphan), expect="denominator"),
        NegativeCase("engagement: a report after midnight extends yesterday's pageview",
                     _mutated("04-across-midnight.json", after_midnight), expect="numerator"),
        NegativeCase("engagement: one pageview counted once per reporting visitor",
                     _mutated("11-two-visitors.json", double), expect="denominator"),
        NegativeCase("engagement: a report stored with a visitor", with_visitor, expect="stored with a visitor"),
        NegativeCase("engagement: zero instead of null without reports",
                     _mutated("07-no-reports.json", zero), expect="value"),
        NegativeCase("engagement: signals are billed", _mutated("01-max-of-reports.json", billed), expect="usage"),
        NegativeCase("engagement: no other row for the folded paths",
                     _mutated("06-other-and-filters.json", lost_other), expect="by_path"),
        NegativeCase("engagement: the path report without time_on_page",
                     _mutated("14-path-report.json", no_column), expect="length 5 != model 6"),
        NegativeCase("engagement: time_on_page in the report of another dimension",
                     _mutated("14-path-report.json", foreign_column), expect="length 6 != model 5"),
        NegativeCase("engagement: a refused payload declared accepted", loose_payload,
                     expect="the schema must accept", needs_schema=True),
    ]
