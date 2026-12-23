"""Realtime window, population and attribution, from metrics.md «Realtime»."""
from __future__ import annotations

from collections import Counter
from datetime import timedelta

from .reffilter import dimension_value
from .refreport import Window
from .reftimeseries import instant


def realtime(model, environment: str, now, processed_until) -> dict:
    end = (processed_until or now).replace(second=0, microsecond=0)
    start = end - timedelta(minutes=30) if processed_until else end
    gaps = [{"from": gap.from_text, "to": gap.to_text, "reason": gap.reason}
            for gap in model._gaps(environment) if start < end and gap.start < end and gap.end > start]
    edges = [start + timedelta(minutes=index) for index in range(30)] if processed_until else []
    covered = {edge for edge in edges if model.fully_covered(
        Window(edge.date(), edge.date(), None, edge, edge + timedelta(minutes=1)), model.project_zone, environment)}
    # S6-2: a minute wholly in gaps is null and its events count nowhere, so
    # pages and sources rank only the available part of the window (OpenAPI
    # RealtimeReport «по доступной части окна»).
    selected = [event for event in model.events if event.environment == environment
                and event.is_browser and event.name == "pageview" and start <= event.accepted_at < end
                and event.accepted_at.replace(second=0, microsecond=0) not in covered]
    attributed = model.attribution(environment, processed_until)
    minutes = Counter(event.accepted_at.replace(second=0, microsecond=0) for event in selected)

    def top(dimension: str, field: str) -> list[dict]:
        counts = Counter(dimension_value(event, dimension, attributed) for event in selected)
        ordered = sorted(counts, key=lambda key: (-counts[key], key is None, key.encode("utf-8") if key else b""))
        return [{field: key, "pageviews": counts[key]} for key in ordered[:10]]

    def minute(edge) -> dict:
        unavailable = edge in covered
        return {"minute": instant(edge), "pageviews": None if unavailable else minutes[edge],
                **({"reason": "data_unavailable"} if unavailable else {})}

    return {"window": {"from": instant(start), "to": instant(end)},
            "data_gaps": gaps,
            "minutes": [minute(edge) for edge in edges],
            "pages": top("path", "path"), "sources": top("referrer_source", "referrer_source")}
