"""Negative fixtures for the golden model; these never mutate source fixtures."""
from __future__ import annotations

import copy
from .common import FIXTURES, NegativeCase, load_json


def _mutated(file_name: str, mutate) -> callable:
    def run(schemas) -> None:
        from .golden import check_case
        case = copy.deepcopy(load_json(FIXTURES / "golden" / file_name))
        mutate(case)
        check_case(f"selftest:golden/{file_name}", case, schemas)
    return run


def _metric(case: dict, report: int, key: str) -> dict:
    return next(m for m in case["expected"]["reports"][report]["response"]["data"]["metrics"] if m["key"] == key)


def _set(target: dict, **values) -> None:
    target.update(values)


def _first_funnel(case: dict) -> dict:
    return next(r for r in case["expected"]["reports"] if r["request"]["operation"] == "getFunnelReport")


def negative_cases() -> list[NegativeCase]:
    scope = lambda c: _set(c["expected"]["reports"][0]["response"]["scope"], project_id=c["project"]["project_id"])
    gaps = lambda c: c["expected"]["reports"][0]["response"].pop("data_gaps")
    pageviews = lambda c: _set(_metric(c, 0, "pageviews"), value=4)
    duration = lambda c: _set(_metric(c, 0, "visit_duration"), numerator=241, value=241)
    funnel = lambda c: _set(_first_funnel(c)["response"]["data"]["funnel"]["steps"][1], visitors=0, dropoff=3)
    no_index = lambda c: c["expected"]["ingest"][0]["results"][0].pop("index")
    inline_goal = lambda c: _set(c["expected"]["reports"][1]["request"]["query"], goal={"type": "pageview", "path": "/"})
    compare_funnel = lambda c: _set(_first_funnel(c)["request"]["query"], compare="previous_period")
    newline_key = lambda c: _set(c["inputs"][2]["body"], business_key="order-1001\n")
    zero_in_gap = lambda c: _set(_metric(c, 0, "pageviews"), value=0, reason=None)
    late_kept = lambda c: _set(c["expected"]["ingest"][1]["results"][0], status="accepted", code=None)
    staging_bill = lambda c: _set(c["expected"]["usage"][-1], billable=1)
    filtered = lambda c: _set(c["expected"]["reports"][0]["request"]["query"], filter=["path:is:/nowhere"])
    undefined_rate = lambda c: _set(next(r for r in c["expected"]["reports"] if r["request"]["operation"] == "getFunnelReport"
                                         and r["response"]["data"]["funnel"]["steps"] is None)["response"]["data"]["funnel"],
                                    conversion_rate=0.5)
    no_funnel = lambda c: _first_funnel(c)["request"].pop("path")
    bad_instant = lambda c: _set(c["project"]["data_gaps"][0], to="2026-11-12T24:00:00Z")
    backwards = lambda c: _set(c["inputs"][0], received_at="2026-11-30T00:00:00Z")
    gap_baseline = lambda c: _metric(c, 3, "pageviews").pop("previous_reason")
    zero_baseline = lambda c: _set(_metric(c, 3, "pageviews"), previous=0, previous_reason=None)
    alias_tz = lambda c: _set(c["expected"]["reports"][1]["response"]["period"], timezone="UTC")
    no_version = lambda c: c["expected"]["reports"][0]["response"].pop("metrics_v")
    late_resend = lambda c: _set(c["resend"], received_at_offset_ms=1000)
    zero_today = lambda c: _set(_metric(c, 10, "pageviews"), value=0, reason=None)
    hole_ignored = lambda c: _set(_metric(c, 13, "visitors"), previous=None, previous_reason="data_unavailable")
    funnel_zeros = lambda c: _set(c["expected"]["reports"][5]["response"]["data"]["funnel"], steps=[
        {"index": 1, "match": {"type": "pageview", "path": "/pricing"}, "visitors": 0},
        {"index": 2, "match": {"type": "event", "name": "signup"}, "visitors": 0, "dropoff": 0}],
        conversion_rate=None, numerator=0, denominator=0, low_sample=True, reason="no_denominator")
    tz_over_gap = lambda c: _set(c["expected"]["reports"][6]["response"]["data"]["funnel"], reason="timezone_differs_from_project")
    unmerged = lambda c: _set(c["expected"]["reports"][3]["response"], data_gaps=[
        {k: v for k, v in gap.items() if k != "environment"} for gap in c["project"]["data_gaps"][4:7]])
    foreign_env_gap = lambda c: _set(c["expected"]["reports"][1]["response"], data_gaps=[
        {k: v for k, v in c["project"]["data_gaps"][3].items() if k != "environment"}])
    event_in_gap = lambda c: _set(c["project"]["data_gaps"][10], to="2026-11-21T09:30:00Z")
    lost_flag = lambda c: _set(c["inputs"][0], flags=[[]])
    open_day_complete = lambda c: _set(c["expected"]["reports"][0]["response"]["freshness"], processed_until="2026-11-11T21:59:59Z")
    unpinned_watermark = lambda c: _set(c["expected"]["reports"][0]["response"]["freshness"], processed_until="2026-12-01T23:00:00Z")
    split_by_other_reason = lambda c: _set(c["expected"]["reports"][3]["response"], data_gaps=[
        {"from": "2026-11-15T22:00:00Z", "to": "2026-11-16T10:00:00Z", "reason": "journal_new_epoch"},
        {"from": "2026-11-16T02:00:00Z", "to": "2026-11-16T05:00:00Z", "reason": "restore_backup_older_than_replay"},
        {"from": "2026-11-16T10:00:00Z", "to": "2026-11-17T00:00:00Z", "reason": "journal_new_epoch"}])
    future_answered = lambda c: c["expected"]["reports"][17].pop("status")  # 200 for a future `from`
    from .golden_reports_negative import negative_cases as reports_negative
    return _part_one_negative_cases() + reports_negative() + [
        NegativeCase("golden: a gap of another reason splits a merged run (N-03)",
                     _mutated("23-data-gap-interval.json", split_by_other_reason), expect="data_gaps"),
        NegativeCase("golden: a future from answered instead of 422 period_in_future (m3-35)",
                     _mutated("23-data-gap-interval.json", future_answered), expect="period_in_future"),
        NegativeCase("golden: UUID in scope instead of TypeID (G-10)", _mutated("01-basic-counters.json", scope), expect='scope '),
        NegativeCase("golden: response without data_gaps (G-11)", _mutated("01-basic-counters.json", gaps), expect='data_gaps'),
        NegativeCase("golden: pageviews differ from the inputs (G-32)", _mutated("01-basic-counters.json", pageviews), expect='pageviews: value'),
        NegativeCase("golden: visit duration differs from the inputs (G-32)", _mutated("01-basic-counters.json", duration), expect='visit_duration:'),
        NegativeCase("golden: funnel step differs from the inputs (G-32)", _mutated("18-funnel-window.json", funnel), expect='funnel step visitors'),
        NegativeCase("golden: ingest result without index (G-41)", _mutated("01-basic-counters.json", no_index), expect="'index': 0"),
        NegativeCase("golden: inline goal in the query (G-25)", _mutated("04-report-timezone.json", inline_goal), True, expect='query parameter goal is not declared'),
        NegativeCase("golden: compare on a funnel report (G-25)", _mutated("11-funnel-order.json", compare_funnel), True, expect='query parameter compare is not declared'),
        NegativeCase("golden: business_key with a trailing newline", _mutated("07-conflict.json", newline_key), True, expect='business_key:'),
        NegativeCase("golden: zero instead of null inside a data gap (G-11)", _mutated("20-data-gap.json", zero_in_gap), expect='data_unavailable'),
        NegativeCase("golden: too-old event reported as accepted", _mutated("05-late-delivery.json", late_kept), expect='event_too_old'),
        NegativeCase("golden: staging usage billable", _mutated("08-environments.json", staging_bill), expect='must not be billable'),
        NegativeCase("golden: filter changes the inputs population", _mutated("01-basic-counters.json", filtered), expect="pageviews: value"),
        NegativeCase("golden: rate on an undefined funnel", _mutated("18-funnel-window.json", undefined_rate), expect="undefined funnel"),
        NegativeCase("golden: funnel report without funnel_id", _mutated("11-funnel-order.json", no_funnel), expect="without a funnel_id"),
        NegativeCase("golden: hour 24 in a date-time", _mutated("20-data-gap.json", bad_instant), True, expect="date-time"),
        NegativeCase("golden: inputs out of time order", _mutated("01-basic-counters.json", backwards), expect="time order"),
        NegativeCase("golden: previous period wholly in a data gap without previous_reason",
                     _mutated("20-data-gap.json", gap_baseline), expect="previous_reason data_unavailable"),
        NegativeCase("golden: zero instead of null previous inside a data gap",
                     _mutated("20-data-gap.json", zero_baseline), expect="previous_reason data_unavailable"),
        NegativeCase("golden: alias instead of the canonical timezone", _mutated("04-report-timezone.json", alias_tz), expect="period "),
        NegativeCase("golden: report without metrics_v", _mutated("01-basic-counters.json", no_version), expect="metrics_v"),
        NegativeCase("golden: case 12 resend 1 s later (N-04)", _mutated("12-replay.json", late_resend), expect="21#14 "),
        NegativeCase("golden: zero for today wholly in a gap up to now (N-03 a)",
                     _mutated("23-data-gap-interval.json", zero_today), expect="reason data_unavailable"),
        NegativeCase("golden: 1 ms before until ignored, previous treated as covered (N-03 c)",
                     _mutated("23-data-gap-interval.json", hole_ignored), expect="visitors: previous_reason without a null previous"),
        NegativeCase("golden: zeros for a funnel wholly in a gap (N-03 e)",
                     _mutated("23-data-gap-interval.json", funnel_zeros), expect="funnel step visitors"),
        NegativeCase("golden: foreign timezone before data_unavailable in a funnel (N-03 e)",
                     _mutated("23-data-gap-interval.json", tz_over_gap), expect="!= model data_unavailable"),
        NegativeCase("golden: adjacent gaps not merged in data_gaps (N-03 d)",
                     _mutated("23-data-gap-interval.json", unmerged), expect="data_gaps"),
        NegativeCase("golden: staging gap in a production report (N-03 f)",
                     _mutated("23-data-gap-interval.json", foreign_env_gap), expect="data_gaps"),
        NegativeCase("golden: accepted event inside a declared gap",
                     _mutated("23-data-gap-interval.json", event_in_gap), expect="inside a declared gap"),
        NegativeCase("golden: late flag missing (m-25)", _mutated("05-late-delivery.json", lost_flag), expect="stored flags"),
        NegativeCase("golden: is_complete before the watermark passed the end of the period (m-06)",
                     _mutated("01-basic-counters.json", open_day_complete), expect="freshness.is_complete must be False"),
        NegativeCase("golden: processed_until not pinned to the report moment (N3-17)",
                     _mutated("01-basic-counters.json", unpinned_watermark), expect="report moment − 31 s"),
    ]


def _part_one_negative_cases() -> list[NegativeCase]:
    """3-09: wrong expectations must fail the rule being exercised, without schema help."""
    def broken(file_name: str, mutate, expected: str) -> NegativeCase:
        return NegativeCase(f"golden 3-09: {file_name}: {expected}", _mutated(file_name, mutate), expect=expected)

    return [
        broken("24-dst-comparison.json", lambda c: _set(c["expected"]["reports"][0]["response"]["data"]["comparison"],
                                                       until="2026-03-28T02:30:00Z"), "comparison "),
        broken("24-dst-comparison.json", lambda c: _set(c["expected"]["reports"][1]["response"]["data"]["comparison"],
                                                       until="2026-10-24T01:30:00Z"), "comparison "),
        broken("24-dst-comparison.json", lambda c: _set(c["expected"]["reports"][2]["response"]["data"]["comparison"],
                                                       until="2026-10-24T21:30:00Z"), "comparison "),
        broken("24-dst-comparison.json", lambda c: c["expected"]["reports"][3]["response"]["data"]["comparison"].pop("until"),
               "comparison "),
        broken("25-repeated-funnel-steps.json", lambda c: _set(
            c["expected"]["reports"][1]["response"]["data"]["funnel"]["steps"][1], visitors=30, dropoff=0), "funnel step visitors"),
        broken("25-repeated-funnel-steps.json", lambda c: _set(
            c["expected"]["reports"][2]["response"]["data"]["funnel"], conversion_rate=0), "funnel with no step-1 visitors"),
        broken("25-repeated-funnel-steps.json", lambda c: _set(_metric(c, 0, "views_per_visit"), low_sample=True), "low_sample must be False"),
        broken("25-repeated-funnel-steps.json", lambda c: _set(
            c["expected"]["reports"][1]["response"]["data"]["funnel"], low_sample=True), "funnel low_sample is wrong"),
        broken("26-goal-matching.json", lambda c: _set(_metric(c, 0, "conversion_rate"), numerator=2, value=1), "!= model 1/2"),
        broken("26-goal-matching.json", lambda c: _set(_metric(c, 0, "goal_events"), value=3), "goal_events: value 3 != model 2"),
        broken("26-goal-matching.json", lambda c: _set(_metric(c, 1, "goal_events"), value=4), "goal_events: value 4 != model 2"),
        broken("27-foreign-visit-date.json", lambda c: _set(_metric(c, 0, "visits"), value=0), "visits: value 0 != model 1"),
        broken("28-future-clamp.json", lambda c: _set(_metric(c, 0, "visit_duration"), numerator=480, value=480), "visit_duration: 480/1 != model 180/1"),
        broken("28-future-clamp.json", lambda c: _set(c["inputs"][1], flags=[["clock_skew"]]), "stored flags"),
        broken("29-fingerprint-fields.json", lambda c: _set(c["expected"]["ingest"][-1]["results"][0], status="duplicate"), "status': 'accepted'"),
        broken("30-rounding-ties.json", lambda c: _set(_metric(c, 0, "visit_duration"), value=0.0002), "value 0.0002 != 0.0003"),
        broken("30-rounding-ties.json", lambda c: _set(_metric(c, 0, "bounce_rate"), change=-0.0312), "change -0.0312 != -0.0313"),
        broken("31-overlapping-gap-end.json", lambda c: _set(c["expected"]["reports"][0]["response"], data_gaps=[
            {k: v for k, v in gap.items() if k != "environment"} for gap in c["project"]["data_gaps"]]), "data_gaps"),
        broken("31-overlapping-gap-end.json", lambda c: _set(_metric(c, 1, "pageviews"), value=0), "pageviews: value 0 != model 1"),
        broken("32-timezone-change.json", lambda c: _set(_metric(c, 1, "pageviews"), value=0), "pageviews: value 0 != model 1"),
        broken("32-timezone-change.json", lambda c: _set(c["project"]["timezone_history"][0], until="2026-11-12T00:01:00Z"),
               "switch must be at the old timezone's midnight"),
        broken("32-timezone-change.json", lambda c: _set(c["project"]["timezone_history"][0], until="2026-11-12T00:00:00"),
               "until must have a UTC offset"),
        broken("32-timezone-change.json", lambda c: _set(c["project"], timezone_history=[
            {"timezone": "UTC", "until": "2026-11-12T00:00:00Z"},
            {"timezone": "UTC", "until": "2026-11-11T00:00:00Z"}]), "until must strictly increase"),
        broken("21-dedup-order.json", lambda c: _set(c["inputs"][0], flags=[[]]), "stored flags"),
        broken("21-dedup-order.json", lambda c: _set(c["inputs"][5], flags=[[]]), "stored flags"),
    ]
