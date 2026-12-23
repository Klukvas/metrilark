"""Calls of the report canary: which routes get which caller values (see privacy_canary_reports.py)."""
from __future__ import annotations

import urllib.parse
from dataclasses import dataclass
from datetime import date

ENVIRONMENT = "production"
FILTER_OPERATORS = ("is", "contains")
HOSTILE_PREFIX = "x'\"\\ -- /* */ ; "
# What a 200 echoes of the hostile value: the tag survives every escaping of the JSON body.
HOSTILE_ECHO = "report-hostile-"
TYPEID_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"


@dataclass(frozen=True)
class CallerValues:
    """Values the canary supplies as filter, search and path/query input."""

    allowed: str
    plain: str
    hostile_tag: str

    @classmethod
    def new(cls, token: str) -> "CallerValues":
        return cls(allowed=allowed_marker(token), plain=f"report-filter-{token}", hostile_tag=f"report-hostile-{token}")

    @property
    def hostile(self) -> str:
        return HOSTILE_PREFIX + self.hostile_tag

    def never_stored(self) -> dict[str, str]:
        """Reversed needles of the values no event carries: any hit is a leak."""
        return {"report-filter": self.plain[::-1], "report-hostile": self.hostile_tag[::-1]}


@dataclass(frozen=True)
class ReportCall:
    """One GET. `echo`: a 200 must list this value under `filters`; `serves`: its rows must carry this value."""

    name: str
    path: str
    query: tuple[tuple[str, str], ...]
    expect: frozenset[int]
    echo: str = ""
    serves: str = ""

    def url_path(self) -> str:
        return self.path + "?" + urllib.parse.urlencode(self.query)


MAX_UNREDACTED_LENGTH = 31


def allowed_marker(token: str) -> str:
    """A stored utm_campaign value. privacy.md redacts a 32+ character value that looks like a secret."""
    marker = f"allowed-{token[:16]}"
    assert len(marker) <= MAX_UNREDACTED_LENGTH
    return marker


def typeid(prefix: str, value: str) -> str:
    """The API id of a database UUID, as the contract writes it."""
    number = int(value.replace("-", ""), 16)
    return f"{prefix}_" + "".join(TYPEID_ALPHABET[(number >> (5 * (25 - index))) & 31] for index in range(26))


def filter_expression(dimension: str, operator: str, value: str) -> str:
    return f"{dimension}:{operator}:{urllib.parse.quote(value, safe='')}"


def period_query(first: date, last: date) -> tuple[tuple[str, str], ...]:
    return (("environment", ENVIRONMENT), ("from", first.isoformat()), ("to", last.isoformat()))


def value_calls(base: str, query: tuple[tuple[str, str], ...], values: CallerValues,
                funnel: str) -> list[ReportCall]:
    """Filter and search values on every report route that takes them: 200 expected."""
    ok = frozenset({200})
    calls: list[ReportCall] = []
    for label, value in (("plain", values.plain), ("hostile", values.hostile)):
        for operator in FILTER_OPERATORS:
            for dimension in ("utm_campaign", "path"):
                filtered = (*query, ("filter", filter_expression(dimension, operator, value)))
                tag = f"{label} {dimension}:{operator}"
                echo = value if label == "plain" else HOSTILE_ECHO
                calls += [
                    ReportCall(f"overview {tag}", f"{base}/reports/overview", filtered, ok, echo),
                    ReportCall(f"goals {tag}", f"{base}/reports/goals", filtered, ok, echo),
                    ReportCall(f"timeseries {tag}", f"{base}/reports/timeseries", (*filtered, ("metric", "pageviews")), ok, echo),
                    ReportCall(f"breakdown {tag}", f"{base}/reports/breakdown/utm_campaign", filtered, ok, echo),
                    ReportCall(f"range-estimate {tag}", f"{base}/reports/range-estimate",
                               (*filtered, ("report", "overview")), ok),
                ]
        calls.append(ReportCall(f"breakdown {label} search", f"{base}/reports/breakdown/utm_campaign",
                                (*query, ("search", value)), ok))
        calls.append(ReportCall(f"breakdown path {label} search", f"{base}/reports/breakdown/path",
                                (*query, ("search", value), ("filter", filter_expression("utm_campaign", "is_not", value))), ok))
        # A registry key: allowed, or refused by the registry, never a server error.
        calls.append(ReportCall(f"overview {label} prop filter", f"{base}/reports/overview",
                                (*query, ("filter", filter_expression("prop:plan", "is", value))), frozenset({200, 422})))
        calls.append(ReportCall(f"funnel {label} unknown id + filter", f"{base}/reports/funnels/{funnel}",
                                (*query, ("filter", filter_expression("utm_campaign", "is", value))), frozenset({404})))
    return calls


def refusal_calls(base: str, query: tuple[tuple[str, str], ...], marker: str) -> list[ReportCall]:
    """Requests refused because of the marker itself: the error body must not echo it."""
    def without(name: str) -> tuple[tuple[str, str], ...]:
        return tuple(pair for pair in query if pair[0] != name)

    overview = f"{base}/reports/overview"
    quoted = urllib.parse.quote(marker, safe="")
    return [
        ReportCall("refused environment", overview, (*without("environment"), ("environment", marker)), frozenset({422})),
        ReportCall("refused from", overview, (*without("from"), ("from", marker)), frozenset({422})),
        ReportCall("refused timezone", overview, (*query, ("timezone", marker)), frozenset({422})),
        ReportCall("refused goal_id", overview, (*query, ("goal_id", marker)), frozenset({422})),
        ReportCall("refused filter expression", overview, (*query, ("filter", marker)), frozenset({422})),
        ReportCall("refused filter dimension", overview, (*query, ("filter", f"{marker}:is:x")), frozenset({422})),
        ReportCall("refused metric", f"{base}/reports/timeseries", (*query, ("metric", marker)), frozenset({422})),
        ReportCall("refused breakdown dimension", f"{base}/reports/breakdown/{quoted}", query, frozenset({404, 422})),
        ReportCall("refused breakdown prop dimension", f"{base}/reports/breakdown/prop%3A{quoted}", query,
                   frozenset({404, 422})),
        ReportCall("refused funnel id", f"{base}/reports/funnels/{quoted}", query, frozenset({404, 422})),
        ReportCall("refused range-estimate report", f"{base}/reports/range-estimate", (*query, ("report", marker)),
                   frozenset({422})),
    ]


def data_calls(base: str, query: tuple[tuple[str, str], ...], allowed: str) -> list[ReportCall]:
    """Filter and search paths that must find the stored allowed value, not match nothing."""
    part = allowed[:12]
    ok = frozenset({200})
    breakdown = f"{base}/reports/breakdown/utm_campaign"
    return [
        ReportCall("data breakdown is", breakdown, (*query, ("filter", filter_expression("utm_campaign", "is", allowed))),
                   ok, allowed, allowed),
        ReportCall("data breakdown contains", breakdown,
                   (*query, ("filter", filter_expression("utm_campaign", "contains", part))), ok, part, allowed),
        ReportCall("data breakdown search", breakdown, (*query, ("search", part)), ok, "", allowed),
        ReportCall("data overview is", f"{base}/reports/overview",
                   (*query, ("filter", filter_expression("utm_campaign", "is", allowed))), ok, allowed),
    ]
