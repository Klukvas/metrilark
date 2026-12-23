"""What the drills read from the stand's stores: the exact set of event ids in journal.event and
in events_raw FINAL, the durability log, and the wait for ClickHouse to hold a set of ids.

Ids are compared as sets, never as counts: a count can match while one id is
missing and another is doubled. Each read takes the ids in chunks, so a long
drill does not build one huge query.
"""
from __future__ import annotations

import http.client
import time
import urllib.parse
import uuid
from collections.abc import Callable, Iterable, Mapping, Sequence
from pathlib import Path
from types import ModuleType
from typing import Any

CHUNK = 500
POLL_S = 2.0
# ADR-0001 table "Возврат": back to synchronous only after 60 s of streaming, and not
# sooner than 5 min after the previous entry into degradation.
DEGRADED_MIN_S = 300
STREAMING_S = 60


class Degraded(RuntimeError):
    """The journal is still in degraded durability: a drill now would measure a degraded stand."""


def checked_ids(ids: Iterable[str]) -> list[str]:
    """Event ids go into SQL text and a URL: only canonical UUID strings the sender made."""
    values = list(ids)
    for value in values:
        if str(uuid.UUID(value)) != value:
            raise ValueError(f"not a canonical event id: {value!r}")
    return values


def chunks(ids: Sequence[str], size: int = CHUNK) -> list[list[str]]:
    return [list(ids[start:start + size]) for start in range(0, len(ids), size)]


def parse_counts(text: str, separator: str) -> dict[str, int]:
    """Lines of `event_id<separator>rows` into {event_id: rows}."""
    counts: dict[str, int] = {}
    for line in text.splitlines():
        if line.strip():
            event_id, rows = line.split(separator)
            counts[event_id] = counts.get(event_id, 0) + int(rows)
    return counts


def reading(counts: Mapping[str, int]) -> dict[str, Any]:
    """The verdict's store reading: which ids are there, and how many rows they have together."""
    return {"found_ids": sorted(counts), "rows": sum(counts.values())}


# --- journal ----------------------------------------------------------------------------------

def journal_ids(sql: Callable[[str], str], organization: uuid.UUID, since_epoch: float,
                ids: Sequence[str]) -> dict[str, Any]:
    """journal.event rows of the given ids, by journal-pg's own clock (accepted_at)."""
    counts: dict[str, int] = {}
    for part in chunks(checked_ids(ids)):
        listed = ",".join(part)
        text = sql(f"SELECT event_id, count(*) FROM journal.event WHERE organization_id = '{organization}' "
                   f"AND accepted_at >= to_timestamp({since_epoch - 60:.6f}) "
                   f"AND event_id = ANY('{{{listed}}}'::text[]) GROUP BY event_id")
        for event_id, rows in parse_counts(text, "|").items():
            counts[event_id] = counts.get(event_id, 0) + rows
    return reading(counts)


def degraded_rows(sql: Callable[[str], str], since_epoch: float) -> int:
    return int(sql(f"SELECT count(*) FROM journal.durability_log WHERE mode = 'degraded' "
                   f"AND at >= to_timestamp({since_epoch:.6f})"))


def last_durability(sql: Callable[[str], str]) -> tuple[str, float, float] | None:
    """(mode, at, now) of the newest durability_log row, both times on journal-pg's clock."""
    text = sql("SELECT mode, extract(epoch FROM at), extract(epoch FROM clock_timestamp()) "
               "FROM journal.durability_log ORDER BY at DESC LIMIT 1")
    if not text.strip():
        return None
    mode, at, now = text.split("|")
    return mode, float(at), float(now)


def check_not_degraded(last: tuple[str, float, float] | None) -> None:
    if last is None or last[0] != "degraded":
        return
    _, at, now = last
    clears = max(at + DEGRADED_MIN_S, now + STREAMING_S)
    raise Degraded(f"the journal is in degraded durability since {utc(at)} (journal-pg clock); it returns "
                   f"to synchronous not before {utc(clears)}: wait, then run the drill")


def utc(epoch: float) -> str:
    return time.strftime("%Y-%m-%d %H:%M:%SZ", time.gmtime(epoch))


# --- ClickHouse -------------------------------------------------------------------------------

def clickhouse_ids(portfolio: ModuleType, state_dir: Path, organization: uuid.UUID,
                   ids: Sequence[str]) -> dict[str, Any]:
    """events_raw FINAL rows of the given ids (as reports read raw, ADR-0006:31)."""
    operator = portfolio.read_env_file((state_dir / "operator.env").read_text(), "METRILARK_OPERATOR_")
    url = operator["METRILARK_OPERATOR_CLICKHOUSE_URL"]
    portfolio.require_loopback(url)
    counts: dict[str, int] = {}
    for part in chunks(checked_ids(ids)):
        text = clickhouse_query(url, operator, organization, part)
        for event_id, rows in parse_counts(text, "\t").items():
            counts[event_id] = counts.get(event_id, 0) + rows
    return reading(counts)


def clickhouse_query(url: str, operator: Mapping[str, str], organization: uuid.UUID, ids: Sequence[str]) -> str:
    listed = "[" + ",".join(f"'{value}'" for value in ids) + "]"
    query = urllib.parse.urlencode({"database": operator["METRILARK_OPERATOR_CLICKHOUSE_DATABASE"],
                                    "param_org": str(organization), "param_ids": listed})
    parsed = urllib.parse.urlsplit(url)
    connection = http.client.HTTPConnection(parsed.hostname, parsed.port or 8123, timeout=60)
    try:
        connection.request("POST", f"/?{query}", body=(
            b"SELECT event_id, count() FROM events_raw FINAL WHERE organization_id = {org:UUID} "
            b"AND event_id IN {ids:Array(String)} GROUP BY event_id FORMAT TSV"),
            headers={"X-ClickHouse-User": operator["METRILARK_OPERATOR_CLICKHOUSE_USER"],
                     "X-ClickHouse-Key": operator["METRILARK_OPERATOR_CLICKHOUSE_PASSWORD"]})
        response = connection.getresponse()
        text = response.read().decode()
    finally:
        connection.close()
    if response.status != 200:
        raise RuntimeError(f"ClickHouse read: HTTP {response.status}")
    return text


def wait_for_ids(read: Callable[[], dict[str, Any] | None], ids: Iterable[str], since: float, budget: float,
                 clock: Callable[[], float] = time.time,
                 sleep: Callable[[float], None] = time.sleep) -> float | None:
    """Seconds from `since` until a reading holds every id; None if the budget ran out.

    `read` returns None when the store could not be read this time; that is
    retried, never taken as found."""
    wanted = set(ids)
    while True:
        found = read()
        if found is not None and wanted <= set(found["found_ids"]):
            return clock() - since
        if clock() - since >= budget:
            return None
        sleep(POLL_S)
