#!/usr/bin/env python3
"""Seeded random golden cases for the property run of the e2e chain (ticket 3-07, slice S6).

    python3 -I tests/e2e-golden/property.py --seed <int> --count <n> --out <dir>

Writes `<dir>/p<seed>-<i:02d>.json` in the format of `docs/contracts/fixtures/golden/NN-*.json`.
Inputs are random; every expectation (`expected.ingest`, `expected.usage`,
`expected.reports[].response`) is computed by the reference model in
`docs/contracts/fixtures/checks/` (see `property_expect.py`), and every case is
then re-validated by `checks.golden.check_case`. The run exits non-zero if the
checker rejects any case. The same seed gives byte-identical files.

Traffic: one project per case in one of eight zones (whole, :30 and :45
offsets, northern and southern DST), clustered around a DST transition of the
zone, local midnights and, in about one case in four, a timezone switch
(`timezone_history`, one row, at the old zone's midnight). Browser pageviews and
custom events from 2–6 visitors (IPv4 and an IPv6 /64), batches, trusted_server
events with and without `business_key`, late and clock-skewed events, rejected
ones (too old, too far in the future), resent duplicates, `event_id` conflicts,
`business_key` duplicates, a bot, an event without IP, staging traffic.
Reports: overview (`compare` none / previous_period, with and without `goal_id`),
breakdown, goals, funnel and day timeseries over the DST day, both sides of each
midnight, and multi-day ranges.

Excluded on purpose (known product defects owned by another ticket, or not
modelled for generated cases):
- `timezone` query different from the project's current timezone (foreign-timezone
  reports): known product defect, owned elsewhere;
- `now` in requests: known defect of reports with an explicit `now`; every report
  runs at M = 2026-12-02T00:00:31Z (fixtures README «Часы и момент отчёта»);
- realtime, portfolio, range estimates, `filter`, `search`, breakdown with
  `goal_id`, `interval` other than day: outside this slice (filters and hour
  series have open product defects; breakdown with goal is 503 by design today);
- breakdown by browser / os / device_type: the generator does not state the UA
  classifier's output, so the model would see NULL where the product stores a class;
- reports touching days at or before a timezone switch: fragile in the product;
  a tz-history case reads only days after the switch day, plus exactly one
  overview spanning the switch, named in the case's `checks`;
- `raw_floor_date`, `data_gaps`, `additional_projects`, `domains`: not generated.
"""
from __future__ import annotations

import argparse
import json
import random
import sys
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

HERE = Path(__file__).resolve().parent
FIXTURES = HERE.parent.parent / "docs" / "contracts" / "fixtures"
sys.dont_write_bytecode = True  # keep __pycache__ out of docs/ and tests/
sys.path[:0] = [str(FIXTURES), str(HERE)]  # `python3 -I` drops the script directory

from checks import common  # noqa: E402
from checks.common import parse_instant  # noqa: E402
from checks.golden import check_case  # noqa: E402
from checks.ids import typeid  # noqa: E402
from checks.refmodel import ProjectClock, canonical_tz, day_start  # noqa: E402
from checks.refreport import CaseModel  # noqa: E402
from checks.vectors import normalize_ip, normalize_user_agent  # noqa: E402

import property_expect as expect  # noqa: E402

UTC = timezone.utc
ZONES = ("Europe/Kyiv", "America/New_York", "Australia/Adelaide", "Asia/Kolkata", "Asia/Kathmandu",
         "Pacific/Chatham", "Australia/Eucla", "America/St_Johns")
FIRST_DAY, LAST_DAY = date(2026, 10, 21), date(2026, 11, 29)  # local dates of anchors
SCAN_FROM, SCAN_TO = datetime(2026, 10, 20, tzinfo=UTC), datetime(2026, 11, 30, tzinfo=UTC)
LAST_RECEIVED = datetime(2026, 12, 1, 23, 59, tzinfo=UTC)
SAFARI = ("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_6) AppleWebKit/605.1.15 (KHTML, like Gecko) "
          "Version/18.1 Safari/605.1.15")
CHROME = ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) "
          "Chrome/131.0.0.0 Safari/537.36")
BOT = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
USER_AGENTS = (SAFARI, SAFARI, CHROME, "Golden/1.0")
IPV4 = ("203.0.113.7", "198.51.100.23", "192.0.2.44", "203.0.113.8", "192.0.2.9", "198.51.100.61")
IPV6 = ("2001:db8:7:1::10", "2001:db8:7:1::2f")  # one /64: one visitor across both
SITE = "https://example.com"
REFERRERS = ("https://www.google.com/", "https://news.example/", "https://www.bing.com/", "https://alpha.example/")
UTM = ("google", "bing", "newsletter")
VARIANTS = ("A", "B", "C")
JOURNEYS = (("/", "/pricing", "signup", "/welcome"), ("/", "/docs", "/docs", "download"),
            ("/pricing", "/", "click"), ("/blog", "/pricing", "signup", "/welcome"), ("/welcome",),
            ("/pricing", "signup", "click", "/welcome"))
SERVER_NAMES = ("purchase", "invoice_paid", "signup")
GOALS = (("Welcome", {"type": "pageview", "path": "/welcome"}), ("Signup", {"type": "event", "name": "signup"}),
         ("Server purchase", {"type": "event", "name": "purchase", "source_class": "trusted_server"}),
         ("Pricing", {"type": "pageview", "path": "/pricing"}))
FUNNELS = (({"type": "pageview", "path": "/pricing"}, {"type": "event", "name": "signup"},
            {"type": "pageview", "path": "/welcome"}),
           ({"type": "pageview", "path": "/"}, {"type": "pageview", "path": "/pricing"}),
           ({"type": "pageview", "path": "/pricing"}, {"type": "event", "name": "signup"}))
WINDOWS = ("visit", "1h", "6h", "day")
MIN_INPUTS, MAX_INPUTS = 15, 60


def stamp(moment: datetime, zone: ZoneInfo | None = None) -> str:
    """RFC 3339 with whole seconds or milliseconds; UTC `Z` unless a zone is given."""
    local = moment.astimezone(zone or UTC)
    text = local.isoformat(timespec="milliseconds" if local.microsecond else "seconds")
    return text.replace("+00:00", "Z") if zone is None else text


def transition(zone: ZoneInfo) -> datetime | None:
    """The DST change of the zone inside the generated window, if any."""
    moment, offset = SCAN_FROM, SCAN_FROM.astimezone(zone).utcoffset()
    while moment < SCAN_TO:
        moment += timedelta(minutes=15)
        if moment.astimezone(zone).utcoffset() != offset:
            return moment
    return None


@dataclass(frozen=True)
class Visitor:
    ips: tuple[str | None, ...]
    user_agent: str


@dataclass(frozen=True)
class Plan:
    zone: str
    old_zone: str | None
    switch_day: date | None
    until: datetime | None
    anchors: tuple[tuple[str, datetime], ...]
    staging: bool


class CaseBuilder:
    def __init__(self, seed: int, index: int, rng: random.Random, zone: str, with_history: bool):
        self.seed, self.index, self.rng = seed, index, rng
        self.tag = rng.getrandbits(16)
        self.counter = 0
        self.drafts: list[dict] = []
        self.project = self._project(zone, with_history)
        self.clock = ProjectClock(self.project)
        self.plan = self._plan(zone)
        ips = rng.sample(IPV4, rng.randint(2, 6))
        last = Visitor(IPV6, rng.choice(USER_AGENTS)) if rng.random() < 0.5 else Visitor((ips[-1],), CHROME)
        self.visitors = [*(Visitor((ip,), rng.choice(USER_AGENTS)) for ip in ips[:-1]), last]

    # --- ids and project -------------------------------------------------------------------------

    def uuid(self) -> str:
        bits = self.rng.getrandbits
        return f"0190f5c2-{bits(16):04x}-7{bits(12):03x}-{8 + bits(2):x}{bits(12):03x}-{bits(48):012x}"

    def event_id(self) -> str:
        self.counter += 1
        return f"019b{self.tag:04x}-{self.counter:04x}-7{self.rng.getrandbits(12):03x}-8000-{self.rng.getrandbits(48):012x}"

    def _project(self, zone: str, with_history: bool) -> dict:
        rng = self.rng
        environments = {"production": self.uuid()}
        if rng.random() < 0.6:
            environments["staging"] = self.uuid()
        project = {"organization_id": self.uuid(), "project_id": self.uuid(), "timezone": zone,
                   "first_analytic_date": "2026-10-01",  # may move to the first traffic day, see build_case
                   "environments": environments}
        if with_history:
            old = rng.choice([name for name in ZONES if name != zone])
            dst = transition(ZoneInfo(zone))
            last = dst.astimezone(ZoneInfo(zone)).date() - timedelta(2) if dst else date(2026, 11, 20)
            first = FIRST_DAY if dst else date(2026, 11, 3)
            switch_day = first + timedelta(rng.randint(0, max(0, (last - first).days)))
            until = day_start(switch_day, ZoneInfo(old))
            project["timezone_history"] = [{"timezone": old, "until": stamp(until)}]
        if rng.random() < 0.75:
            chosen = rng.sample(GOALS, rng.randint(1, 3))
            project["goals"] = [{"id": typeid("goal", self.uuid()), "name": name, "match": match}
                                for name, match in chosen]
        if rng.random() < 0.75:
            project["funnels"] = [{"id": typeid("fnl", self.uuid()), "name": f"Funnel {number + 1}",
                                   "steps": list(rng.choice(FUNNELS)), "window": rng.choice(WINDOWS)}
                                  for number in range(rng.randint(1, 2))]
        return project

    def _plan(self, zone: str) -> Plan:
        rng, history = self.rng, self.project.get("timezone_history")
        old_zone = history[0]["timezone"] if history else None
        until = parse_instant(history[0]["until"]) if history else None
        switch_day = until.astimezone(ZoneInfo(old_zone)).date() if until else None
        anchors = [("switch", until)] if until else []
        floor = switch_day + timedelta(2) if switch_day else FIRST_DAY
        dst = transition(ZoneInfo(zone))
        if dst and (until is None or dst >= self.clock.day_start(switch_day + timedelta(1))):
            anchors.append(("dst", dst))
        taken = {self.clock.analytic_date(moment) for _, moment in anchors}
        candidates = [floor + timedelta(n) for n in range((LAST_DAY - floor).days + 1)]
        for day in rng.sample([day for day in candidates if day not in taken], rng.randint(1, 2)):
            anchors.append(("midnight", self.clock.day_start(day)))
        if rng.random() < 0.5:
            day = rng.choice(candidates)
            anchors.append(("midday", self.clock.day_start(day) + timedelta(hours=rng.randint(9, 15))))
        return Plan(zone, old_zone, switch_day, until, tuple(sorted(anchors, key=lambda a: a[1])),
                    "staging" in self.project["environments"])

    # --- drafts ----------------------------------------------------------------------------------

    def add(self, received: datetime, item: dict, kind: str) -> dict:
        draft = {"received": received, "order": len(self.drafts), "kind": kind, "item": item}
        self.drafts.append(draft)
        return draft

    def occurred(self, moment: datetime) -> str:
        """Mostly UTC; sometimes the project's local offset (same instant, other spelling)."""
        return stamp(moment, ZoneInfo(self.plan.zone)) if self.rng.random() < 0.15 else stamp(moment)

    def browser_item(self, visitor: Visitor, received: datetime, body: dict, environment: str = "production") -> dict:
        ip = self.rng.choice(visitor.ips)
        return {"received_at": stamp(received), "environment": environment, "source_class": "public_browser",
                "client": {"ip": ip, "user_agent": visitor.user_agent}, "body": body}

    def pageview(self, path: str, moment: datetime, entry: bool) -> dict:
        rng = self.rng
        url = SITE + path + (f"?utm_source={rng.choice(UTM)}" if entry and rng.random() < 0.3 else "")
        body = {"schema_version": 1, "event_id": self.event_id(), "name": "pageview",
                "occurred_at": self.occurred(moment), "url": url}
        if entry and rng.random() < 0.5:
            body["referrer"] = rng.choice(REFERRERS)
        if rng.random() < 0.3:
            body["properties"] = {"variant": rng.choice(VARIANTS)}
        return body

    def custom(self, name: str, page: str, moment: datetime) -> dict:
        body = {"schema_version": 1, "event_id": self.event_id(), "name": name, "occurred_at": self.occurred(moment)}
        if self.rng.random() < 0.8:
            body["url"] = SITE + page
        if self.rng.random() < 0.3:
            body["properties"] = {"variant": self.rng.choice(VARIANTS)}
        return body

    def session(self, visitor: Visitor, start: datetime, environment: str = "production") -> None:
        rng = self.rng
        journey = rng.choice(JOURNEYS)
        moment, page, events = start, "/", []
        for step in journey[:rng.randint(1, len(journey))]:
            if step.startswith("/"):
                page = step
                events.append((moment, self.pageview(page, moment, not events)))
            else:
                events.append((moment, self.custom(step, page, moment)))
            moment += timedelta(seconds=rng.randint(15, 600))
            if rng.random() < 0.12:
                moment += timedelta(minutes=rng.randint(35, 50))  # a new visit
        position = 0
        while position < len(events):
            size = rng.randint(2, 3) if rng.random() < 0.2 and len(events) - position >= 2 else 1
            group = events[position:position + size]
            received = group[-1][0] + timedelta(seconds=rng.randint(1, 5), milliseconds=rng.choice((0, 0, 250)))
            bodies = [body for _, body in group]
            body = bodies[0] if size == 1 else {"batch_id": f"b{self.counter}", "events": bodies}
            self.add(received, self.browser_item(visitor, received, body, environment), "batch" if size > 1 else "page")
            position += size

    def server(self, received: datetime, lateness: timedelta, business_key: str | None = None,
               name: str | None = None, kind: str = "server") -> dict:
        body = {"schema_version": 1, "event_id": self.event_id(), "name": name or self.rng.choice(SERVER_NAMES),
                "occurred_at": stamp(received - lateness)}
        if business_key:
            body["business_key"] = business_key
        item = {"received_at": stamp(received), "environment": "production", "source_class": "trusted_server",
                "body": body}
        return self.add(received, item, kind)

    def near(self, before: int = 120, after: int = 60) -> datetime:
        """A moment around one of the anchors, in whole seconds."""
        _, anchor = self.rng.choice(self.plan.anchors)
        return anchor + timedelta(seconds=self.rng.randint(-before * 60, after * 60))

    def single(self, received: datetime, occurred: datetime, kind: str, visitor: Visitor | None = None) -> dict:
        visitor = visitor or self.rng.choice(self.visitors)
        body = self.pageview(self.rng.choice(("/", "/pricing", "/docs", "/late")), occurred, False)
        return self.add(received, self.browser_item(visitor, received, body), kind)

    # --- traffic ---------------------------------------------------------------------------------

    def traffic(self) -> None:
        rng = self.rng
        for label, anchor in self.plan.anchors:
            before, after = (40, 40) if label == "switch" else (100, 20)
            for visitor in rng.sample(self.visitors, rng.randint(2, min(3, len(self.visitors)))):
                self.session(visitor, anchor + timedelta(seconds=rng.randint(-before * 60, after * 60)))
            if label == "switch":  # one visit across the switch instant
                self.session(rng.choice(self.visitors), anchor - timedelta(seconds=rng.randint(30, 300)))
        while len(self.drafts) > MAX_INPUTS - 24:  # room for the specials below
            self.drafts.pop(rng.randrange(len(self.drafts)))
        while len(self.drafts) < MIN_INPUTS - 8:
            self.session(rng.choice(self.visitors), self.near())
        if rng.random() < 0.6:
            _, anchor = rng.choice([a for a in self.plan.anchors if a[0] != "midday"])
            self.single(anchor, anchor - timedelta(seconds=2), "at_boundary")
        self.specials()

    def specials(self) -> None:
        rng = self.rng
        minute, hour = timedelta(minutes=1), timedelta(hours=1)
        for _ in range(rng.randint(1, 2)):
            received = self.near()
            self.single(received, received - timedelta(seconds=rng.randint(11 * 60, 23 * 3600)), "late")
        for _ in range(rng.randint(1, 2)):
            received = self.near()
            self.single(received, received + timedelta(seconds=rng.randint(11 * 60, 23 * 3600)), "clock_skew")
        for kind in rng.sample(("browser_old", "browser_future", "server_old", "server_future"), rng.randint(1, 2)):
            received = self.near()
            if kind == "browser_old":
                self.single(received, received - 24 * hour - minute * rng.randint(1, 600), "rejected")
            elif kind == "browser_future":
                self.single(received, received + 24 * hour + minute * rng.randint(1, 120), "rejected")
            elif kind == "server_old":
                self.server(received, 72 * hour + minute * rng.randint(1, 600), kind="rejected")
            else:
                self.server(received, -(15 * minute + timedelta(seconds=rng.randint(1, 3600))), kind="rejected")
        for number in range(rng.randint(2, 4)):
            late = rng.random() < 0.3
            lateness = timedelta(seconds=rng.randint(11 * 60, 71 * 3600) if late else rng.randint(1, 5))
            key = f"order-{self.tag % 1000}-{number}" if rng.random() < 0.5 else None
            self.server(self.near(), lateness, key)
        original = self.server(self.near(), timedelta(seconds=3), f"order-{self.tag % 1000}-bk", "purchase")
        again = original["received"] + timedelta(seconds=rng.randint(3600, 3 * 86400))
        if again <= LAST_RECEIVED:
            self.server(again, timedelta(seconds=2), f"order-{self.tag % 1000}-bk", "purchase", "bk_duplicate")
        self.resends()
        if rng.random() < 0.5:
            received = self.near()
            item = {**self.browser_item(Visitor((None,), SAFARI), received,
                                        self.pageview("/noip", received - timedelta(seconds=2), True))}
            self.add(received, item, "no_ip")
        if rng.random() < 0.5:
            received = self.near()
            item = {**self.browser_item(Visitor(("198.51.100.200",), BOT), received,
                                        self.pageview("/", received - timedelta(seconds=1), True)),
                    "device_type": "bot"}
            self.add(received, item, "bot")
        if self.plan.staging and rng.random() < 0.7:
            self.session(rng.choice(self.visitors), self.near(), "staging")

    def resends(self) -> None:
        """Duplicates (same body later) and conflicts (same event_id, other body) of single events."""
        rng = self.rng
        pool = [draft for draft in self.drafts if draft["kind"] in ("page", "server")
                and "events" not in draft["item"]["body"]]
        for draft, conflict in zip(rng.sample(pool, min(len(pool), 3)), (False, False, True)):
            received = draft["received"] + timedelta(seconds=rng.randint(60, 6 * 3600))
            if received > LAST_RECEIVED or (conflict and rng.random() < 0.2):
                continue
            body = dict(draft["item"]["body"])
            if conflict and "url" in body:
                body["url"] = SITE + "/changed"
            elif conflict:
                body["name"] = "refund"
            item = {**draft["item"], "received_at": stamp(received), "body": body}
            self.add(received, item, "conflict" if conflict else "duplicate")

    # --- assembly --------------------------------------------------------------------------------

    def inputs(self) -> list[dict]:
        ordered = sorted(self.drafts, key=lambda draft: (draft["received"], draft["order"]))
        aliases: dict[tuple, str] = {}
        result = []
        for seq, draft in enumerate(ordered, start=1):
            item = draft["item"]
            row = {"seq": seq, "received_at": item["received_at"], "environment": item["environment"],
                   "source_class": item["source_class"]}
            if "client" in item:
                row["client"] = item["client"]
            if "device_type" in item:
                row["device_type"] = item["device_type"]
            alias = self.alias(item, draft["received"], aliases)
            if alias:
                row["visitor"] = alias
            result.append({**row, "body": item["body"]})
        return result

    def alias(self, item: dict, received: datetime, aliases: dict[tuple, str]) -> str | None:
        """Same alias ⇔ same key of `golden.check_visitor_aliases`."""
        client = item.get("client") or {}
        if item["source_class"] != "public_browser" or item.get("device_type") == "bot" or client.get("ip") is None:
            return None
        key = (item["environment"], canonical_tz(self.clock.zone_at(received).key), self.clock.analytic_date(received),
               normalize_ip(client["ip"]), normalize_user_agent(client.get("user_agent")))
        return aliases.setdefault(key, f"v{len(aliases) + 1}")

    def focus(self) -> expect.Focus:
        floor = self.plan.switch_day + timedelta(1) if self.plan.switch_day else None
        days = set()
        for label, moment in self.plan.anchors:
            if label in ("dst", "midday"):
                days.add(self.clock.analytic_date(moment))
            elif label == "midnight":
                days |= {self.clock.analytic_date(moment - timedelta(seconds=1)), self.clock.analytic_date(moment)}
        days = tuple(sorted(day for day in days if floor is None or day >= floor))
        span = (self.plan.switch_day - timedelta(1), self.plan.switch_day + timedelta(1)) if floor else None
        dst = [self.clock.analytic_date(moment) for label, moment in self.plan.anchors if label == "dst"]
        return expect.Focus(days, floor, span, dst[0] if dst else None)


def offset_kind(zone: str) -> str:
    minutes = {int(ZoneInfo(zone).utcoffset(datetime(2026, month, 15)).total_seconds() // 60) % 60 for month in (1, 7)}
    return "minutes-45" if 45 in minutes else "minutes-30" if 30 in minutes else "whole-hour"


def describe(builder: CaseBuilder, project: dict, inputs: list[dict], ingested: expect.Ingested,
             reports: list[dict]) -> list[str]:
    """Features the case actually exercises, read back from the inputs, model decisions and requests."""
    plan = builder.plan
    found = {f"offset:{offset_kind(plan.zone)}"} | {f"anchor:{label}" for label, _ in plan.anchors}
    found |= {f"ingest:{d.code or d.status}" for made in ingested.decisions.values() for d in made}
    found |= {f"flag:{flag}" for made in ingested.decisions.values() for d in made for flag in d.flags}
    for item in inputs:
        client = item.get("client") or {}
        found |= {"batch"} if "events" in item["body"] else set()
        found |= {"trusted_server"} if item["source_class"] == "trusted_server" else set()
        found |= {"bot"} if item.get("device_type") == "bot" else set()
        found |= {"no_ip"} if "client" in item and client.get("ip") is None else set()
        found |= {"ipv6"} if ":" in (client.get("ip") or "") else set()
        found |= {"staging"} if item["environment"] == "staging" else set()
        received = parse_instant(item["received_at"])
        if received == builder.clock.day_start(builder.clock.analytic_date(received)):
            found.add("received_at_day_start")
        bodies = item["body"].get("events", [item["body"]])
        found |= {"occurred_at_offset"} if any(not body["occurred_at"].endswith("Z") for body in bodies) else set()
    found |= {"goals"} if project.get("goals") else set()
    found |= {"funnels"} if project.get("funnels") else set()
    for report in reports:
        request, data = report["request"], report["response"]["data"]
        query = request["query"]
        found.add("report:" + request["operation"].removeprefix("get").removesuffix("Report").lower())
        found |= {"partial_today"} if report["response"]["period"]["is_current_interval_incomplete"] else set()
        if query.get("compare") == "previous_period":
            found.add("previous_period")
            if data["comparison"]["from"] < project["first_analytic_date"]:
                found.add("incomplete_baseline")
        if "dimension" in request.get("path", {}):
            found.add(f"breakdown:{request['path']['dimension']}")
        if "goal_id" in query:
            found.add("goal_id")
    return sorted(found)


def with_flags(item: dict, decisions) -> dict:
    """Stored flags per event of the body, as the model gives them (README `inputs[].flags`)."""
    head = {key: value for key, value in item.items() if key != "body"}
    return {**head, "flags": [list(decision.flags) for decision in decisions], "body": item["body"]}


def build_case(builder: CaseBuilder) -> tuple[dict, str]:
    builder.traffic()
    plan = builder.plan
    first_traffic = min(builder.clock.analytic_date(draft["received"]) for draft in builder.drafts)
    project = {**builder.project, "first_analytic_date": builder.rng.choice(
        (builder.project["first_analytic_date"], first_traffic.isoformat()))}
    base = {"case": 1000 + builder.index, "id": f"property-{builder.seed}-{builder.index}",
            "project": project, "inputs": builder.inputs()}
    ingested = expect.ingest(base)
    inputs = [with_flags(item, ingested.decisions[item["seq"]]) for item in base["inputs"]]
    model = CaseModel(base, ingested.ingestion.accepted)
    focus = builder.focus()
    requests, spanning = expect.Planner(builder.rng, base, model, focus).plan()
    for index, request in enumerate(requests):
        if focus.floor and index != spanning and expect.earliest_day(request, model) < focus.floor:
            raise AssertionError(f"report {index} reads a day before the switch floor {focus.floor}")
    reports = expect.reports(base, model, requests)
    features = describe(builder, project, inputs, ingested, reports)
    switch = (f"; report {spanning} (overview {requests[spanning]['query']['from']}..{requests[spanning]['query']['to']}) "
              f"spans the timezone switch {plan.old_zone} -> {plan.zone} at {stamp(plan.until)}, every other report "
              f"reads only days from {focus.floor} on" if spanning is not None else "")
    anchors = ", ".join(f"{label} {stamp(moment)}" for label, moment in plan.anchors)
    case = {"case": base["case"], "id": base["id"],
            "title": f"Property case {builder.seed}/{builder.index}: {plan.zone}"
                     + (f" after a switch from {plan.old_zone}" if plan.old_zone else ""),
            "checks": f"Seeded random traffic (seed {builder.seed}, case {builder.index}); features: "
                      f"{', '.join(features)}{switch}",
            "why": f"3-07 S6 property run: inputs around {anchors}; every expectation is computed by the "
                   "reference model in docs/contracts/fixtures/checks, not written by hand",
            "project": project, "inputs": inputs,
            "expected": {"ingest": ingested.ingest,
                         "usage": expect.usage(ingested.ingestion, list(project["environments"])),
                         "reports": reports}}
    accepted = len(ingested.ingestion.accepted)
    summary = (f"tz={plan.zone}{f' (from {plan.old_zone})' if plan.old_zone else ''} inputs={len(inputs)} "
               f"accepted_events={accepted} reports={len(reports)} features={','.join(features)}")
    return case, summary


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--count", type=int, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    if args.count < 1:
        parser.error("--count must be at least 1")
    return args


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    args.out.mkdir(parents=True, exist_ok=True)
    master = random.Random(args.seed)
    zones = list(ZONES)
    master.shuffle(zones)
    print(f"property: seed={args.seed} count={args.count}")
    rejected = []
    for index in range(args.count):
        rng = random.Random(master.getrandbits(64))
        zone = zones[index % len(zones)]
        builder = CaseBuilder(args.seed, index, rng, zone, with_history=index % 4 == 3)
        case, summary = build_case(builder)
        with common.capture() as found:
            try:
                check_case(f"p{args.seed}-{index:02d}", case, None)
            except Exception as error:  # a crash of the checker is a rejection, not a pass
                common.fail(f"p{args.seed}-{index:02d}", f"checker crashed: {error!r}")
        name = f"p{args.seed}-{index:02d}.json"
        (args.out / name).write_text(json.dumps(case, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
        print(f"{name}: {summary}{' REJECTED' if found else ''}")
        rejected.extend(found)
    if rejected:
        print("\n".join(rejected))
        print(f"FAILED: {len(rejected)} problem(s) in generated cases")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
