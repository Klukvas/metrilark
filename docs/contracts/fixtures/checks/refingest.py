"""Reference model of ingestion decisions (ADR-0002 п. 1–3, 8–10) for golden inputs.

Covers what the golden cases exercise: key lookups before time checks,
`duplicate` / `conflict` by `event_id`, `business_key_duplicate`, the format of
`business_key` (step 1), future and late windows on `occurred_at` normalized to
milliseconds (ADR-0002 п. 5), flags `late` and `clock_skew`, and the HTTP status
of a single event. The stored path is the canonical path after stage 1 of privacy.md. Payload identity is the stage-1
fingerprint object of ADR-0002 п. 6, built with the reference cleaner of
privacy.md (privacy_rules.py); `env` and `src` are constant within one key.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timedelta, timezone

from .common import parse_instant
from .privacy_rules import (business_key_codes, clean_url, referrer_is_package, referrer_source,
                            referrer_stage2, stage1_parts)
from .refmodel import Event, ProjectClock
from .vectors import jcs

FUTURE = {"public_browser": timedelta(hours=24), "trusted_server": timedelta(minutes=15)}
SKEW_FLAG = timedelta(minutes=10)
LATE_FLAG = timedelta(minutes=10)
LATE = {"public_browser": timedelta(hours=24), "trusted_server": timedelta(hours=72)}
EVENT_ID_WINDOW = timedelta(hours=96)
BUSINESS_KEY_WINDOW = timedelta(days=7)
ENGAGEMENT_KEYS = ("pageview_id", "engaged_ms")  # ADR-0011
SINGLE_STATUS = {"accepted": 202, "duplicate": 202, "conflict": 409, "rejected": 400}


@dataclass(frozen=True)
class Decision:
    index: int
    event_id: str
    status: str
    code: str | None = None
    accepted_at: datetime | None = None  # of the original for duplicates
    original_event_id: str | None = None
    flags: tuple[str, ...] = ()  # stored flags of an accepted event (ADR-0002 п. 2, 3)


@dataclass
class _Original:
    fingerprint: str
    accepted_at: datetime
    event_id: str


def normalized_occurred_at(text: str) -> datetime:
    """UTC instant truncated (not rounded) to the millisecond (ADR-0002 п. 5); up to 9 fraction digits."""
    head, dot, rest = text.partition(".")
    if dot:
        digits = len(rest) - len(rest.lstrip("0123456789"))
        text = f"{head}.{rest[:digits][:3].ljust(3, '0')}{rest[digits:]}"
    return parse_instant(text).astimezone(timezone.utc)


def fingerprint(body: dict) -> str:
    """JCS of the stage-1 fingerprint object without env/src (ADR-0002 п. 6)."""
    occurred = normalized_occurred_at(body["occurred_at"])
    occurred_ms = int(occurred.timestamp()) * 1000 + occurred.microsecond // 1000
    engagement = {key: body[key] for key in ENGAGEMENT_KEYS if key in body}  # absent from any other event's tag
    return jcs({"fp_v": 1, "schema_version": body["schema_version"], "name": body["name"],
                "occurred_at_ms": occurred_ms, **stage1_parts(body), **engagement})


def time_rejection(source_class: str, occurred: datetime, received: datetime) -> str | None:
    if occurred - received > FUTURE[source_class]:
        return "invalid_occurred_at"
    if received - occurred > LATE[source_class]:
        return "event_too_old"
    return None


class Ingestion:
    """Stateful over one golden case; feed inputs in `seq` order."""

    def __init__(self, case: dict):
        self._clock = ProjectClock(case["project"])
        self._domains = case["project"].get("domains", [])
        self._by_event_id: dict[tuple, _Original] = {}
        self._by_business_key: dict[tuple, _Original] = {}
        self.accepted: list[Event] = []

    def submit(self, item: dict) -> list[Decision]:
        body = item["body"]
        events = body["events"] if "events" in body else [body]
        return [self._one(item, index, event) for index, event in enumerate(events)]

    def _one(self, item: dict, index: int, body: dict) -> Decision:
        received = parse_instant(item["received_at"]).astimezone(timezone.utc)
        environment, source = item["environment"], item["source_class"]
        if body.get("business_key") is not None and business_key_codes(body["business_key"], source):
            return Decision(index, body["event_id"], "rejected", "invalid_payload")
        if "pageview_id" in body and source != "public_browser":
            return Decision(index, body["event_id"], "rejected", "invalid_payload")
        key = (environment, source, body["event_id"])
        body_print = fingerprint(body)
        original = self._live(self._by_event_id, key, received, EVENT_ID_WINDOW)
        if original:
            status = "duplicate" if original.fingerprint == body_print else "conflict"
            code = None if status == "duplicate" else "event_conflict"
            return Decision(index, body["event_id"], status, code, original.accepted_at if status == "duplicate" else None)
        bk_key = (environment, body["name"], body.get("business_key")) if source == "trusted_server" else None
        original = self._live(self._by_business_key, bk_key, received, BUSINESS_KEY_WINDOW) if body.get("business_key") else None
        if original:
            return Decision(index, body["event_id"], "duplicate", "business_key_duplicate",
                            original.accepted_at, original.event_id)
        occurred = normalized_occurred_at(body["occurred_at"])
        rejection = time_rejection(source, occurred, received)
        if rejection:
            return Decision(index, body["event_id"], "rejected", rejection)
        record = _Original(body_print, received, body["event_id"])
        self._by_event_id[key] = record
        if bk_key and body.get("business_key"):
            self._by_business_key[bk_key] = record
        event = self._event(item, index, body, received, occurred)
        self.accepted.append(event)
        flags = tuple(flag for flag, raised in (("late", received - occurred > LATE_FLAG),
                                                ("clock_skew", event.clock_skew)) if raised)
        return Decision(index, body["event_id"], "accepted", None, received, flags=flags)

    @staticmethod
    def _live(store: dict, key, received: datetime, window: timedelta) -> _Original | None:
        original = store.get(key) if key else None
        return original if original and original.accepted_at >= received - window else None

    def _event(self, item: dict, index: int, body: dict, received: datetime, occurred: datetime) -> Event:
        browser = item["source_class"] == "public_browser"
        # A report is stored without a visitor and without the parsed User-Agent (ADR-0011).
        is_report = "pageview_id" in body
        has_visitor = browser and not is_report and (item.get("client") or {}).get("ip") is not None
        analytic_date = self._clock.analytic_date(received)
        return Event(
            environment=item["environment"], source_class=item["source_class"], name=body["name"],
            path=clean_url(body["url"])["path"] if body.get("url") else None,
            occurred_at=occurred, accepted_at=received, batch_index=index, event_id=body["event_id"],
            visitor=item.get("visitor") if has_visitor else None,
            analytic_date=analytic_date,
            analytic_day_start=self._clock.day_start(analytic_date),
            clock_skew=browser and occurred - received > SKEW_FLAG,
            is_bot=not is_report and item.get("device_type") == "bot", dimensions=self._dimensions(item, body),
            pageview_id=body.get("pageview_id"), engaged_ms=int(body.get("engaged_ms", 0)))

    def _dimensions(self, item: dict, body: dict) -> tuple:
        """Stored dimensions after privacy cleaning; UA classification is a harness input."""
        parts = stage1_parts(body)
        host = referrer_stage2(parts["referrer_host"], self._domains)
        values = {"referrer_host": host,
                  "referrer_source": referrer_source(host, referrer_is_package(body.get("referrer", ""))),
                  **{key: None if "pageview_id" in body else item.get(key) for key in ("browser", "os", "device_type")}}
        values.update({f"prop:{key}": value for key, value in parts.get("properties", {}).items()})
        url = clean_url(body["url"]) if body.get("url") else {}
        values.update({key: value or None for key, value in url.items() if key.startswith("utm_")})
        return tuple(sorted(values.items()))
