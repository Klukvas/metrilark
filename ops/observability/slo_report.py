#!/usr/bin/env python3
"""Monthly SLO report (4-08 S17) from the Prometheus API.

    python3 -I ops/observability/slo_report.py --prometheus http://127.0.0.1:9090 [--month 2026-11] [--json]

Every figure reads the S8 recording rules (ops/observability/rules/recording/
slo.yml) with the PromQL of QUERIES; ops/observability/rules/tests/
slo_report_test.yml runs these same queries in promtool on the S8 reference
series. Methods: docs/operations/README.md «Методика доступности ingestion»,
«Соответствие SLO за период», «Окна деградации».
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import maintenance  # noqa: E402
import prometheus_api as prom  # noqa: E402

MINUTE, WINDOW, HOUR = 60, 300, 3600
AVAILABILITY_TARGET = 0.995
WINDOW_TARGET = 0.99  # latency and freshness: share of good windows
WITHIN_TARGET_SHARE = 0.95  # latency per window and pooled; p95 of a report class
FEW_DATA_SHARE = 0.5  # «мало данных»: under half of the latency windows counted
REPORT_CLASS_FLOOR = 200
QUEUE_REJECTED_TARGET = 0.01
OUTAGE_MINUTES = 15
DEGRADED_HOURS_LIMIT, DEGRADED_WINDOWS_LIMIT = 6, 3
REPORT_CLASSES = ("aggregates_short", "aggregates_long", "raw")
PROMOTE_SOURCE_MISSING = (
    "нет источника: `metrilark failover` ещё заглушка (4-08 S18), ни метрики, ни записи этапов promote нет"
)


@dataclass(frozen=True)
class Query:
    template: str  # {range}: the period in minutes
    step: int  # resolution of the series: exclusions are widened to it


QUERIES = {
    "minutes_evaluated": Query("count_over_time(slo:ingest_minute:bad[{range}])", MINUTE),
    "minutes_bad": Query("sum_over_time(slo:ingest_minute:bad[{range}])", MINUTE),
    "ack_windows_counted": Query("count_over_time(slo:ingest_ack_window:bad[{range}:5m])", WINDOW),
    "ack_windows_bad": Query("sum_over_time(slo:ingest_ack_window:bad[{range}:5m])", WINDOW),
    "ack_pooled_good": Query("sum_over_time(slo:ingest_ack_pooled:good5m[{range}:5m])", WINDOW),
    "ack_pooled_fast": Query("sum_over_time(slo:ingest_ack_pooled:fast5m[{range}:5m])", WINDOW),
    "freshness_windows": Query("count_over_time(slo:processing_freshness_window:bad[{range}:5m])", WINDOW),
    "freshness_bad": Query("sum_over_time(slo:processing_freshness_window:bad[{range}:5m])", WINDOW),
    "report_requests": Query("sum_over_time(slo:report_requests:increase1h[{range}:1h])", HOUR),
    "report_within_target": Query("sum_over_time(slo:report_requests_within_target:increase1h[{range}:1h])", HOUR),
    # No recorded count of queue refusals: only their hourly ratio is recorded.
    "report_rejected": Query("sum_over_time((sum(increase(report_queue_rejected_total[1h])))[{range}:1h])", HOUR),
}
MINUTE_SERIES = "slo:ingest_minute:bad"


def aligned(intervals: list[tuple[float, float]], step: int) -> list[tuple[float, float]]:
    """Widen to whole steps (a window touched is excluded) and merge overlaps."""
    widened = sorted((math.floor(a / step) * step, math.ceil(b / step) * step) for a, b in intervals)
    merged: list[tuple[float, float]] = []
    for start, end in widened:
        if merged and start <= merged[-1][1]:
            merged[-1] = (merged[-1][0], max(merged[-1][1], end))
        else:
            merged.append((start, end))
    return merged


class Period:
    def __init__(self, client: prom.PrometheusClient, start: float, end: float,
                 excluded: list[tuple[float, float]]) -> None:
        self.client, self.start, self.end, self.excluded = client, start, end, excluded

    def excluded_for(self, step: int) -> list[tuple[float, float]]:
        return [(max(a, self.start), min(b, self.end)) for a, b in aligned(self.excluded, step)]

    def units(self, step: int) -> int:
        """Minutes, windows or hours of the period that are not excluded."""
        excluded = sum(b - a for a, b in self.excluded_for(step))
        return round((self.end - self.start - excluded) / step)

    def value(self, name: str) -> dict[str, float]:
        """The query over the period minus its excluded parts, by report_class
        when the result carries it ("" otherwise)."""
        query = QUERIES[name]
        totals = self._evaluate(query, self.start, self.end, sign=1.0, into={})
        for start, end in self.excluded_for(query.step):
            totals = self._evaluate(query, start, end, sign=-1.0, into=totals)
        return totals

    def _evaluate(self, query: Query, start: float, end: float, sign: float, into: dict[str, float]) -> dict[str, float]:
        result = dict(into)
        for sample in self.client.instant(query.template.format(range=prom.duration(end - start)), end):
            key = sample.labels.get("report_class", "")
            result[key] = result.get(key, 0.0) + sign * sample.value
        return result

    def total(self, name: str) -> float:
        return max(0.0, sum(self.value(name).values()))


def share(numerator: float, denominator: float) -> float | None:
    return numerator / denominator if denominator > 0 else None


def outages(period: Period) -> list[dict]:
    """Runs of bad minutes longer than 15 min; a minute without a sample is bad."""
    series = period.client.range(MINUTE_SERIES, period.start + MINUTE, period.end, MINUTE)
    good = {at for s in series for at, value in s.points if value == 0}
    excluded = period.excluded_for(MINUTE)
    found, run_start = [], None
    for minute_end in range(int(period.start) + MINUTE, int(period.end) + MINUTE, MINUTE):
        is_bad = minute_end not in good and not any(a < minute_end <= b for a, b in excluded)
        if is_bad and run_start is None:
            run_start = minute_end - MINUTE
        if not is_bad and run_start is not None:
            found.append((run_start, minute_end - MINUTE))
            run_start = None
    if run_start is not None:
        found.append((run_start, period.end))
    return [{"start": iso(a), "end": iso(b), "minutes": round((b - a) / MINUTE)}
            for a, b in found if b - a > OUTAGE_MINUTES * MINUTE]


def availability(period: Period) -> dict:
    minutes = period.units(MINUTE)
    evaluated = period.total("minutes_evaluated")
    # No evaluation at all (Prometheus down) is no evidence of a good minute.
    unevaluated = max(0, minutes - round(evaluated))
    bad = round(period.total("minutes_bad")) + unevaluated
    value = share(minutes - bad, minutes)
    return {"minutes": minutes, "excluded_minutes": round((period.end - period.start) / MINUTE) - minutes,
            "bad_minutes": bad, "unevaluated_minutes": unevaluated, "availability": value,
            "target": AVAILABILITY_TARGET, "met": value is not None and value >= AVAILABILITY_TARGET}


def latency(period: Period) -> dict:
    windows = period.units(WINDOW)
    counted = round(period.total("ack_windows_counted"))
    bad = round(period.total("ack_windows_bad"))
    pooled_good, pooled_fast = period.total("ack_pooled_good"), period.total("ack_pooled_fast")
    windows_share, pooled_share = share(counted - bad, counted), share(pooled_fast, pooled_good)
    met = (windows_share is None or windows_share >= WINDOW_TARGET) and (
        pooled_share is None or pooled_share >= WITHIN_TARGET_SHARE)
    return {"windows": windows, "counted_windows": counted, "bad_windows": bad, "good_share": windows_share,
            "pooled_good": round(pooled_good), "pooled_fast": round(pooled_fast), "pooled_share": pooled_share,
            "few_data": counted < FEW_DATA_SHARE * windows, "met": met and (counted > 0 or pooled_good > 0)}


def freshness(period: Period) -> dict:
    windows = period.units(WINDOW)
    # The rule records 1 when no instance publishes the watermark; a window
    # without any sample means Prometheus itself saw nothing: bad as well.
    missing = max(0, windows - round(period.total("freshness_windows")))
    bad = round(period.total("freshness_bad")) + missing
    good_share = share(windows - bad, windows)
    return {"windows": windows, "bad_windows": bad, "missing_windows": missing, "good_share": good_share,
            "met": good_share is not None and good_share >= WINDOW_TARGET}


def reports(period: Period) -> dict:
    requests, within = period.value("report_requests"), period.value("report_within_target")
    classes = {}
    for name in REPORT_CLASSES:
        total, fast = round(max(0.0, requests.get(name, 0.0))), round(max(0.0, within.get(name, 0.0)))
        enough = total >= REPORT_CLASS_FLOOR
        classes[name] = {"requests": total, "within_target": fast, "share": share(fast, total),
                         "enough_data": enough, "met": enough and fast >= WITHIN_TARGET_SHARE * total}
    all_requests = sum(item["requests"] for item in classes.values())
    rejected = round(period.total("report_rejected"))
    rejected_share = share(rejected, all_requests + rejected)
    return {"classes": classes, "queue_rejected": rejected, "requests_and_rejected": all_requests + rejected,
            "queue_rejected_share": rejected_share,
            "queue_met": rejected_share is None or rejected_share <= QUEUE_REJECTED_TARGET}


def degradation(period: Period) -> dict:
    if not prom.guard_seen(period.client, period.start, period.end):
        return {"source": "нет ряда journal_guard_degraded за месяц: окна неизвестны", "windows": []}
    windows = prom.degradation_windows(period.client, period.start, period.end, MINUTE)
    clipped = [(max(w.start, period.start), min(w.end or period.end, period.end)) for w in windows]
    seconds = sum(b - a for a, b in clipped)
    return {"source": "journal_guard_degraded", "seconds": seconds,
            "windows": [{"start": iso(w.start), "end": iso(w.end)} for w in windows],
            "durability_target_met": seconds <= DEGRADED_HOURS_LIMIT * HOUR and len(windows) <= DEGRADED_WINDOWS_LIMIT}


def iso(at: float | None) -> str | None:
    return None if at is None else datetime.fromtimestamp(at, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def month_bounds(month: str) -> tuple[datetime, datetime]:
    start = datetime.strptime(month, "%Y-%m").replace(tzinfo=timezone.utc)
    return start, (start + timedelta(days=32)).replace(day=1)


def build_report(client: prom.PrometheusClient, month: str, windows: list[maintenance.MaintenanceWindow]) -> dict:
    start, end = month_bounds(month)
    excluded = maintenance.excluded_intervals(windows, start, end)
    period = Period(client, start.timestamp(), end.timestamp(), [(a.timestamp(), b.timestamp()) for a, b in excluded])
    return {
        "month": month,
        "excluded_maintenance": [{"start": iso(a.timestamp()), "end": iso(b.timestamp())} for a, b in excluded],
        "availability": availability(period),
        "latency": latency(period),
        "freshness": freshness(period),
        "reports": reports(period),
        "degradation": degradation(period),
        "promote": {"stages": None, "missing": PROMOTE_SOURCE_MISSING},
        "outages_over_15m": outages(period),
    }


def percent(value: float | None) -> str:
    return "нет данных" if value is None else f"{value * 100:.3f} %"


def verdict(met: bool) -> str:
    return "выполнено" if met else "НЕ выполнено"


def render_text(report: dict) -> str:
    a, lat, fr, rep, deg = (report[k] for k in ("availability", "latency", "freshness", "reports", "degradation"))
    lines = [
        f"# Отчёт SLO за {report['month']} (UTC)",
        f"Исключено обслуживание: {len(report['excluded_maintenance'])} окон, {a['excluded_minutes']} мин",
        f"Доступность: {percent(a['availability'])} — плохих минут {a['bad_minutes']} из {a['minutes']}"
        f" (без оценки {a['unevaluated_minutes']}); цель 99,5 % {verdict(a['met'])}",
        f"Задержка приёма: плохих окон {lat['bad_windows']} из {lat['counted_windows']} учтённых"
        f" ({lat['windows']} окон периода); объединённая выборка {lat['pooled_fast']}/{lat['pooled_good']}"
        f" ≤ 200 мс; {verdict(lat['met'])}" + (" — мало данных" if lat["few_data"] else ""),
        f"Свежесть отчётов: плохих окон {fr['bad_windows']} из {fr['windows']}"
        f" (без замеров {fr['missing_windows']}); {verdict(fr['met'])}",
    ]
    for name, item in rep["classes"].items():
        status = verdict(item["met"]) if item["enough_data"] else "недостаточно данных"
        lines.append(f"Отчёты {name}: в пределах цели {item['within_target']} из {item['requests']}; {status}")
    lines.append(f"Отказы 429 очереди отчётов: {rep['queue_rejected']} из {rep['requests_and_rejected']};"
                 f" {verdict(rep['queue_met'])}")
    if deg["windows"] or "seconds" in deg:
        lines.append(f"Окна деградации: {len(deg['windows'])}, {deg['seconds'] / HOUR:.2f} ч;"
                     f" цель долговечности {verdict(deg['durability_target_met'])}")
        lines += [f"  {w['start']} — {w['end'] or 'продолжается'}" for w in deg["windows"]]
    else:
        lines.append(f"Окна деградации: {deg['source']}")
    lines.append(f"Этапы promote: {report['promote']['missing']}")
    lines.append(f"Отказы дольше {OUTAGE_MINUTES} мин: {len(report['outages_over_15m'])}")
    lines += [f"  {o['start']} — {o['end']} ({o['minutes']} мин)" for o in report["outages_over_15m"]]
    return "\n".join(lines) + "\n"


def previous_month(now: datetime) -> str:
    return (now.replace(day=1) - timedelta(days=1)).strftime("%Y-%m")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--prometheus", required=True, help="Prometheus base URL (loopback or WireGuard)")
    parser.add_argument("--month", default=previous_month(datetime.now(timezone.utc)), help="YYYY-MM, UTC")
    parser.add_argument("--maintenance", type=Path, default=maintenance.DEFAULT_FILE)
    parser.add_argument("--json", action="store_true", help="print JSON instead of text")
    args = parser.parse_args()
    try:
        report = build_report(prom.PrometheusClient(args.prometheus), args.month, maintenance.load(args.maintenance))
    except (ValueError, prom.PrometheusError) as error:
        print(f"slo-report: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, ensure_ascii=False, indent=2) if args.json else render_text(report).rstrip("\n"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
