"""Boundary checks independent of report rows: extreme switches and empty dates."""
from __future__ import annotations

from datetime import date, timedelta

from .common import FIXTURES, fail, load_json, parse_instant
from .refingest import Ingestion
from .refmodel import ProjectClock, t_raw
from .refreport import CaseModel
from .reftimeseries import timeseries


def check() -> None:
    case = load_json(FIXTURES / "golden/40-timezone-rollback.json")
    project = case["project"]
    day = date(2026, 11, 12)
    west = ProjectClock({**project, "timezone": "Pacific/Pago_Pago", "timezone_history": [
        {"timezone": "Pacific/Kiritimati", "until": "2026-11-11T10:00:00Z"}]})
    start, end = west.day_start(day), west.day_start(day + timedelta(days=1))
    if (start, end) != (parse_instant("2026-11-11T10:00:00Z"), parse_instant("2026-11-13T11:00:00Z")):
        fail("golden clock", "Kiritimati → Pago_Pago must have one continuous 49-hour day")
    moments = [start - timedelta(microseconds=1), start, start + timedelta(hours=24),
               start + timedelta(hours=48), end - timedelta(microseconds=1), end]
    if [west.analytic_date(moment) for moment in moments] != [day - timedelta(1), day, day, day, day, day + timedelta(1)]:
        fail("golden clock", "analytic dates must not decrease across a 25-hour offset rollback")

    empty = {**case, "project": {**project, "timezone": "Pacific/Kiritimati", "timezone_history": [
        {"timezone": "Pacific/Pago_Pago", "until": "2026-11-12T11:00:00Z"}], "data_gaps": [
        {"environment": "production", "from": "2026-11-12T10:00:00Z",
         "to": "2026-11-12T12:00:00Z", "reason": "journal_new_epoch"}]}}
    model = CaseModel(empty, [])
    query = {"environment": "production", "from": "2026-11-12", "to": "2026-11-12",
             "metric": "visitors", "interval": "day"}
    expected = [{"start": "2026-11-12T11:00:00Z", "end": "2026-11-12T11:00:00Z",
                 "value": 0.0, "incomplete": False}]
    for interval in ("day", "hour"):
        points = timeseries(model, {**query, "interval": interval}, None)["timeseries"]["points"]
        if points != expected or model.expected_gaps(query, None):
            fail("golden clock", f"a skipped date must be a zero-length zero {interval} point, never a gap")

    clock = ProjectClock(project)
    item = case["inputs"][0]
    early = {**item, "received_at": "2026-11-12T00:05:00Z",
             "body": {**item["body"], "occurred_at": "2026-11-11T23:55:00Z"}}
    ingestion = Ingestion(case)
    ingestion.submit(early)
    event = ingestion.accepted[0]
    if t_raw(event, clock.zone) != parse_instant("2026-11-12T00:00:00Z"):
        fail("golden clock", "t_eff clamp must start at the analytic day boundary")
