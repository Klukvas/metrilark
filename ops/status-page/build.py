#!/usr/bin/env python3
"""Static status page builder (4-08 S17): index.html and status.json.

    python3 -I ops/status-page/build.py --prometheus http://127.0.0.1:9090 --out DIR

Sources, and nothing else (no customer data reaches the page):
- degradation windows from the journal guard gauges in Prometheus (D-5);
- announced maintenance from ops/status-page/maintenance.json.

A degradation window must be on the page within 15 minutes of its start
(docs/operations/README.md «Окна деградации»): run this every 5 minutes; the
scrape adds 15 s. Publishing the directory is the owner's (O-12), not here.
"""
from __future__ import annotations

import argparse
import html
import json
import os
import sys
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "observability"))
import maintenance  # noqa: E402
import prometheus_api as prom  # noqa: E402

HISTORY = timedelta(days=30)
STEP_SECONDS = 60.0
STATUS_TEXT = {
    "operational": "Приём событий работает штатно",
    "degraded": "Пониженная надёжность записи: подтверждённое событие хранится на одном узле",
    "maintenance": "Плановое обслуживание",
    "unknown": "Нет данных о режиме журнала",
}


def iso(at: float | datetime | None) -> str | None:
    if at is None:
        return None
    moment = at if isinstance(at, datetime) else datetime.fromtimestamp(at, timezone.utc)
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def collect(client: prom.PrometheusClient, windows: list[maintenance.MaintenanceWindow], now: datetime) -> dict:
    end = now.timestamp()
    start = end - HISTORY.total_seconds()
    degraded = prom.degradation_windows(client, start, end, STEP_SECONDS)
    in_maintenance = any(w.start <= now < w.end for w in windows)
    if in_maintenance:
        status = "maintenance"
    elif degraded and degraded[-1].end is None:
        status = "degraded"
    elif not prom.guard_seen(client, end - 15 * 60, end):
        status = "unknown"
    else:
        status = "operational"
    return {
        "generated_at": iso(now),
        "status": status,
        "degradation_windows": [{"start": iso(w.start), "end": iso(w.end)} for w in reversed(degraded)],
        "maintenance": [
            {"start": iso(w.start), "end": iso(w.end), "summary": w.summary}
            for w in windows if w.end > now - HISTORY
        ],
    }


def render_html(state: dict) -> str:
    def cell(value: str | None, missing: str) -> str:
        return html.escape(value.replace("T", " ").replace("Z", " UTC") if value else missing)

    degraded_rows = "".join(
        f"<tr><td>{cell(w['start'], '')}</td><td>{cell(w['end'], 'продолжается')}</td></tr>"
        for w in state["degradation_windows"]) or '<tr><td colspan="2">Окон не было</td></tr>'
    maintenance_rows = "".join(
        f"<tr><td>{cell(w['start'], '')}</td><td>{cell(w['end'], '')}</td><td>{html.escape(w['summary'])}</td></tr>"
        for w in state["maintenance"]) or '<tr><td colspan="3">Не запланировано</td></tr>'
    return f"""<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Metrilark — статус</title>
<style>body{{font-family:system-ui,sans-serif;max-width:46rem;margin:2rem auto;padding:0 1rem;color:#1a1a1a}}
table{{border-collapse:collapse;width:100%}}td,th{{border-bottom:1px solid #ddd;padding:.4rem;text-align:left}}
.status{{padding:1rem;border-radius:.5rem;background:#eef4ee}}.status.degraded,.status.unknown{{background:#fbf1de}}</style>
</head>
<body>
<h1>Статус Metrilark</h1>
<p class="status {html.escape(state['status'])}">{html.escape(STATUS_TEXT[state['status']])}</p>
<h2>Плановое обслуживание</h2>
<table><tr><th>Начало</th><th>Конец</th><th>Что</th></tr>{maintenance_rows}</table>
<h2>Окна деградации за 30 дней</h2>
<p>В окне деградации приём работает, но подтверждённое событие записано только на основной узел.</p>
<table><tr><th>Начало</th><th>Конец</th></tr>{degraded_rows}</table>
<p><small>Обновлено {cell(state['generated_at'], '')}</small></p>
</body>
</html>
"""


def write_atomically(path: Path, text: str) -> None:
    partial = path.with_name(f".{path.name}.partial")
    partial.write_text(text, encoding="utf-8")
    os.replace(partial, path)


def build(prometheus_url: str, out: Path, maintenance_file: Path, now: datetime) -> dict:
    windows = maintenance.load(maintenance_file)
    for window in windows:
        if window.end > now and not window.announced_in_time:
            print(f"status-page: maintenance at {iso(window.start)} was announced less than 72 h ahead:"
                  " the SLO report will not exclude it", file=sys.stderr)
    state = collect(prom.PrometheusClient(prometheus_url), windows, now)
    out.mkdir(parents=True, exist_ok=True)
    write_atomically(out / "status.json", json.dumps(state, ensure_ascii=False, indent=2) + "\n")
    write_atomically(out / "index.html", render_html(state))
    return state


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--prometheus", required=True, help="Prometheus base URL (loopback or WireGuard)")
    parser.add_argument("--out", required=True, type=Path, help="output directory")
    parser.add_argument("--maintenance", type=Path, default=maintenance.DEFAULT_FILE)
    args = parser.parse_args()
    try:
        state = build(args.prometheus, args.out, args.maintenance, datetime.fromtimestamp(time.time(), timezone.utc))
    except (ValueError, prom.PrometheusError) as error:
        print(f"status-page: {error}", file=sys.stderr)
        return 1
    print(f"status-page: {state['status']}, {len(state['degradation_windows'])} degradation windows -> {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
