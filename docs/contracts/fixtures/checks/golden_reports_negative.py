"""Report fixtures: deliberately wrong outputs and invalid model inputs."""
from __future__ import annotations

from .common import NegativeCase
from .golden_negative import _mutated, _set


def negative_cases() -> list[NegativeCase]:
    def broken(file_name: str, mutate, expected: str) -> NegativeCase:
        return NegativeCase(f"golden reports: {file_name}: {expected}", _mutated(file_name, mutate), expect=expected)

    def response(case: dict, report: int = 0) -> dict:
        return case["expected"]["reports"][report]["response"]

    def block(case: dict, name: str, report: int = 0) -> dict:
        return response(case, report)["data"][name]

    def metric(case: dict, report: int, key: str) -> dict:
        return next(item for item in block(case, "metrics", report) if item["key"] == key)

    return [
        broken("54-folded-visit-attribution-until.json", lambda c: _set(block(c, "breakdown", 1), other=None), ".other"),
        broken("54-folded-visit-attribution-until.json", lambda c: _set(block(c, "breakdown", 3)["other"]["metrics"][2], previous=0), ".other.metrics[2].previous"),
        broken("52-daily-top-k-before-until.json", lambda c: _set(block(c, "breakdown", 1)["rows"][0]["metrics"][2], previous=1), ".rows[0].metrics[2].previous"),
        broken("52-daily-top-k-before-until.json", lambda c: _set(block(c, "breakdown", 4)["other"]["metrics"][2], previous=0), ".other.metrics[2].previous"),
        broken("53-daily-tail-until-raw-retention.json", lambda c: response(c).pop("errors"), "requires errors[comparison/raw_not_retained]"),
        broken("40-timezone-rollback.json", lambda c: _set(metric(c, 0, "pageviews"), value=1), "pageviews: value"),
        broken("40-timezone-rollback.json", lambda c: _set(response(c, 1)["freshness"], is_complete=True), "freshness.is_complete"),
        broken("40-timezone-rollback.json", lambda c: _set(metric(c, 2, "visitors"), value=2), "visitors: value"),
        broken("40-timezone-rollback.json", lambda c: block(c, "timeseries", 4)["points"].pop(), ".points: length"),
        broken("40-timezone-rollback.json", lambda c: _set(block(c, "comparison", 5), until="2026-11-12T10:00:00Z"), "comparison "),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown"), truncated=False), ".truncated"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown")["other"]["metrics"][0], value=1, reason=None), ".other.metrics[0]"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown")["rows"][0]["metrics"][0], suppressed=True), ".suppressed"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown")["other"]["metrics"][2], value=2), ".other.metrics[2].value"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown", 1)["other"]["metrics"][0], value=None, reason="not_available_for_other"), ".other.metrics[0]"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown", 2)["rows"][0], value="/a"), ".rows[0].value"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown", 3), daily_tail_folded=False), ".daily_tail_folded"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown", 5)["rows"][0]["metrics"][2], value=3), ".rows[0].metrics[2].value"),
        broken("33-breakdown-other.json", lambda c: _set(block(c, "breakdown", 4)["rows"][0]["metrics"][2], previous=1), ".rows[0].metrics[2].previous"),
        broken("34-hour-dst.json", lambda c: block(c, "timeseries")["points"].pop(), ".points: length"),
        broken("34-hour-dst.json", lambda c: _set(block(c, "timeseries", 2)["points"][4], start="2026-10-25T02:00:00Z"), ".points[4].start"),
        broken("34-hour-dst.json", lambda c: _set(block(c, "timeseries"), basis="daily_unique_sum", unit="visitor_days"), ".basis"),
        broken("34-hour-dst.json", lambda c: _set(block(c, "timeseries", 1)["points"][0], value=2), ".points[0].value"),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries")["points"][0], start="2026-01-26T00:00:00Z"), ".points[0].start"),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries", 1)["points"][-1], end="2026-04-01T00:00:00Z"), ".points[2].end"),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries", 2)["points"][0], incomplete=False), ".points[0].incomplete"),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries", 3)["points"][0], value=0, reason=None), ".points[0]"),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries", 4)["points"][0], value=0, reason=None), ".points[0]"),
        broken("35-calendar-series.json", lambda c: _set(response(c, 6)["period"], is_current_interval_incomplete=False), "period "),
        broken("35-calendar-series.json", lambda c: _set(block(c, "timeseries", 7)["points"][0], numerator=0), ".points[0].numerator"),
        broken("36-goals-report.json", lambda c: _set(block(c, "goals")["rows"][0]["metrics"][0], value=1), ".metrics[0].value"),
        broken("36-goals-report.json", lambda c: _set(block(c, "goals")["rows"][1]["metrics"][1], value=1, numerator=2), ".metrics[1]"),
        broken("36-goals-report.json", lambda c: _set(block(c, "goals")["rows"][2], source_class="public_browser"), ".source_class"),
        broken("36-goals-report.json", lambda c: _set(block(c, "goals", 1)["rows"][0]["metrics"][1], reason="no_denominator"), ".reason"),
        broken("36-goals-report.json", lambda c: _set(block(c, "goals", 2)["rows"][2]["metrics"][1], reason="no_visitor_identity"), ".reason"),
        broken("36-goals-report.json", lambda c: _set(block(c, "timeseries", 3)["points"][0], numerator=0, denominator=0, low_sample=True), ".points[0]"),
        broken("49-series-incomplete-baseline.json", lambda c: _set(block(c, "timeseries")["points"][0], previous=0), ".points[0].previous"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c)["totals"]["metrics"][4], denominator=5, value=0.4), ".totals.metrics[4]"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c)["totals"]["metrics"][0], previous=2, change=1.5, change_reason=None), ".totals.metrics[0]"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c)["projects"][0], comparison_until="2026-11-11T20:30:31Z"), ".comparison_until"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c)["projects"][1]["metrics"][0], value=1), ".projects[1].metrics[0].value"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c, 2)["totals"]["metrics"][0], value=0, reason=None), ".totals.metrics[0]"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c, 3)["totals"]["metrics"][4], previous=0.5), ".totals.metrics[4].previous"),
        broken("37-portfolio-timezones.json", lambda c: _set(c["additional_projects"][1]["project"]["goals"][0]["match"], source_class="trusted_server"), "primary_goal_id must name a browser goal"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c, 4)["totals"]["metrics"][0], value=None, reason="data_unavailable"), ".totals.metrics[0]"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c, 5)["projects"][1], comparison_until="2026-10-25T12:00:31Z"), ".projects[1].comparison_until"),
        broken("37-portfolio-timezones.json", lambda c: _set(response(c, 5)["projects"][1]["metrics"][0], previous=3), ".projects[1].metrics[0].previous"),
        broken("37-portfolio-timezones.json", lambda c: _set(c["additional_projects"][0]["project"], project_id=c["project"]["project_id"]), "project ids must be unique"),
        broken("37-portfolio-timezones.json", lambda c: _set(c["additional_projects"][0]["project"], environments=c["project"]["environments"]), "environment ids must be unique"),
        broken("38-realtime-window.json", lambda c: _set(response(c)["window"], to="2026-11-12T12:31:00Z"), ".window.to"),
        broken("38-realtime-window.json", lambda c: _set(response(c)["minutes"][3], pageviews=1), ".minutes[3].pageviews"),
        broken("38-realtime-window.json", lambda c: response(c)["minutes"].pop(), ".minutes: length"),
        broken("38-realtime-window.json", lambda c: response(c)["pages"].reverse(), ".pages[0]"),
        broken("38-realtime-window.json", lambda c: _set(response(c)["sources"][0], referrer_source=None), ".sources[0].referrer_source"),
        broken("38-realtime-window.json", lambda c: _set(response(c, 2)["window"], **{"from": "2026-11-12T12:00:00Z"}), ".window.from"),
        broken("38-realtime-window.json", lambda c: _set(response(c, 1)["minutes"][0], pageviews=1), ".minutes[0].pageviews"),
        broken("50-realtime-data-gaps.json", lambda c: _set(response(c)["minutes"][2], pageviews=0), ".minutes[2].pageviews"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 1, "pageviews"), value=6), "pageviews: value"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 5, "visitors"), value=2), "visitors: value"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 6, "visits"), value=1), "visits: value"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 19, "visitors"), value=2), "visitors: value"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 1, "views_per_visit"), numerator=1, value=1), "views_per_visit: 1/1 != model 2/1"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 1, "conversion_rate"), numerator=0, value=0), "conversion_rate: 0/1 != model 1/1"),
        broken("39-filter-levels.json", lambda c: _set(block(c, "filters", 2)[0], scope="event"), ".filters[0].scope"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 11, "pageviews"), value=0), "pageviews: value"),
        broken("39-filter-levels.json", lambda c: _set(metric(c, 13, "pageviews"), value=2), "pageviews: value"),
        broken("39-filter-levels.json", lambda c: _set(c["expected"]["reports"][1]["request"]["query"], filter=["path:regex:.*"]), "invalid filter expression"),
        broken("39-filter-levels.json", lambda c: _set(c["expected"]["reports"][1]["request"]["query"], filter=["path:is:" + "x" * 513]), "filter value must be 1–512 bytes"),
        broken("38-realtime-window.json", lambda c: _set(c["expected"]["reports"][0]["request"]["query"], filter=["path:is:/a"]), "not modelled"),
        broken("37-portfolio-timezones.json", lambda c: _set(c["expected"]["reports"][0]["request"]["query"], timezone="UTC"), "not modelled"),
        broken("43-negative-filter-null.json", lambda c: _set(metric(c, 2, "pageviews"), value=1), "pageviews: value"),
        broken("47-hour-visits-conversion.json", lambda c: _set(block(c, "timeseries")["points"][9], value=1), ".points[9].value"),
        broken("34-hour-dst.json", lambda c: _set(c["expected"]["reports"][0]["request"]["query"], metric="goal_events"), "goal metric requires goal_id"),
        broken("48-hour-dst-compare.json", lambda c: _set(block(c, "timeseries")["points"][-1], previous=1), ".points[22].previous"),
        broken("44-property-jcs-text.json", lambda c: _set(block(c, "breakdown")["rows"][0], value="1.0"), ".rows[0].value"),
        broken("46-daily-tail-search-filter.json", lambda c: _set(block(c, "breakdown")["other"]["metrics"][2], value=1), ".other.metrics[2].value"),
        broken("46-daily-tail-search-filter.json", lambda c: _set(block(c, "breakdown", 3)["other"]["metrics"][2], value=0), ".other.metrics[2].value"),
        broken("42-applied-filter-order.json", lambda c: block(c, "filters").reverse(), ".filters[0]"),
        broken("42-applied-filter-order.json", lambda c: block(c, "filters")[2]["values"].reverse(), ".filters[2].values[0]"),
        broken("45-breakdown-null-tie.json", lambda c: block(c, "breakdown")["rows"].reverse(), ".rows[0].value"),
        broken("47-hour-visits-conversion.json", lambda c: _set(block(c, "timeseries", 4), basis="daily_unique_sum"), ".basis"),
        broken("49-series-incomplete-baseline.json", lambda c: _set(block(c, "timeseries", 1)["points"][0], previous_numerator=0), ".points[0]"),
        broken("50-realtime-data-gaps.json", lambda c: response(c)["data_gaps"].pop(), ".data_gaps: length"),
        # S6-2: /b moved into the covered minute 12:02 counts nowhere, so an
        # answer that still ranks it is wrong (the 12:04 minute empties).
        broken("50-realtime-data-gaps.json", lambda c: (
            _set(c["inputs"][1], received_at="2026-11-12T12:02:30Z"),
            _set(c["inputs"][1]["body"], occurred_at="2026-11-12T12:02:30Z"),
            _set(response(c)["minutes"][4], pageviews=0)), ".pages"),
        broken("51-daily-tail-raw-retention.json", lambda c: _set(c["expected"]["reports"][0], status=200), "requires 422 raw_not_retained"),
        broken("51-daily-tail-raw-retention.json", lambda c: response(c, 4).pop("errors"), "requires errors[comparison/raw_not_retained]"),
        broken("51-daily-tail-raw-retention.json", lambda c: _set(metric(c, 4, "visitors"), previous=1, change=1), "unavailable comparison must omit"),
    ]
