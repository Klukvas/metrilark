"""Waiting until ingest admits freshly paid organizations; shared by the load and the drill setup.

Both setups pay the way a customer does, so a paid plan applies its limits at
once: an upgrade during the trial (the load organizations,
crates/billing/src/dates.rs:27-35) or, with no version yet, a first paid
version that starts in the current hour (the drill organization,
dates::first_paid_start; fixed on 2026-12-21, ADR-0004 п. 10). What is left is
ingest learning it, bounded by ADMISSION_BOUND_S:

- plan cache: a record read before the payment lives PLAN_CACHE_TTL_S
  (crates/billing/src/dates.rs:6);
- quota windows: an organization the budget sampler does not know asks an early
  read on the next 5 s tick, but only three early reads go between normal ones
  (crates/ingestion/src/budget_sampler/quota_cache.rs:16,40); with seven new
  organizations the later ones wait for the normal read every 60 s (:13), up to a
  tick later, then 1 s read (quota.rs:229-231), 5 s publish cycle and 2 s
  snapshot reread (budget_sampler/config.rs:18,20): 60 + 5 + 1 + 5 + 2 = 73 s;
- margin: 47 s for clocks and the 5 s poll, chosen so the bound is three minutes.

Meanwhile ingest answers 503 budget_snapshot_missing; any other 503 reason
stops the wait. cp_snapshot_inconsistent was the late quota window of a first
paid version before the fix: a stand built before it says so instead of waiting
up to an hour (docs/backlog/stage-5.md 5-03).

A setup writes its target file before the wait, marked `admitted: false`, so a
setup that timed out or was interrupted is continued by the next one with the
same organizations instead of creating more.
"""
from __future__ import annotations

import json
import math
import os
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

# Ingestion's plan cache TTL (crates/billing/src/dates.rs:6).
PLAN_CACHE_TTL_S = 60
# Normal quota-window read 60 s + tick 5 s + read 1 s + publish cycle 5 s + snapshot reread 2 s (docstring).
WINDOW_READ_S = 73
# Chosen: clocks and the poll interval.
ADMISSION_MARGIN_S = 47
ADMISSION_BOUND_S = PLAN_CACHE_TTL_S + WINDOW_READ_S + ADMISSION_MARGIN_S
ADMISSION_POLL_S = 5.0
ADMISSION_WAITING = frozenset({429, 503})
# No budget snapshot for the organization until the budget sampler has read its window.
SNAPSHOT_REASON = "budget_snapshot_missing"
# The late quota window of a first paid version, fixed on 2026-12-21 (pg_control/quota.rs:65-68).
OLD_BUILD_REASON = "cp_snapshot_inconsistent"
PROGRESS_EVERY_S = 60.0

# Cumulative ingest_responses_total{status="503"} by reason, per ingest replica that answered;
# a replica whose /metrics could not be read is left out.
UnavailableCounts = Callable[[], "dict[str, dict[str, float]]"]


def response_code(body: bytes) -> str:
    """The `code` of an ingest error body, or "-" when the body has none."""
    try:
        document = json.loads(body)
    except ValueError:
        return "-"
    code = document.get("code") if isinstance(document, dict) else None
    return code if isinstance(code, str) and code else "-"


def grown_reasons(before: dict[str, dict[str, float]], after: dict[str, dict[str, float]]) -> frozenset[str] | None:
    """Reasons that grew on a replica read both before and after the probe; None when no replica was.
    A replica read only once would make its whole counter look new (or vanish) and name a false cause."""
    replicas = before.keys() & after.keys()
    if not replicas:
        return None
    return frozenset(reason for replica in replicas for reason, value in after[replica].items()
                     if value > before[replica].get(reason, 0.0))


@dataclass
class Watch:
    """What one setup has seen of the refusals: names their cause, stops on a cause other than the missing
    budget snapshot, and prints a progress line on the first refusal, on each change and every PROGRESS_EVERY_S."""
    say: Callable[[str], None]
    clock: Callable[[], float]
    deadline: float
    counts: UnavailableCounts | None = None
    last: tuple[int, str, str] | None = field(default=None, init=False)
    said_at: float = field(default=-math.inf, init=False)

    def probe(self, post: Callable[[], tuple[int, bytes]]) -> tuple[int, bytes, frozenset[str] | None]:
        if self.counts is None:
            status, body = post()
            return status, body, None
        before = self.counts()
        status, body = post()
        return status, body, grown_reasons(before, self.counts())

    def refused(self, public_id: str, status: int, body: bytes, grown: frozenset[str] | None) -> None:
        now = self.clock()
        if status == 503 and grown:
            unexpected = sorted(grown - {SNAPSHOT_REASON})
            if OLD_BUILD_REASON in unexpected:
                raise RuntimeError(f"admission of {public_id}: ingest answered 503 for {OLD_BUILD_REASON}, the late "
                                   f"quota window of a first paid version fixed on 2026-12-21: is the stand built "
                                   f"from an older commit? stopping")
            if unexpected:
                raise RuntimeError(f"admission of {public_id}: ingest answered 503 for {', '.join(unexpected)} "
                                   f"(ingest_responses_total), not for a missing budget snapshot: stopping")
        current = (status, response_code(body), self.reason(grown))
        if current != self.last or now - self.said_at >= PROGRESS_EVERY_S:
            self.say(f"{utc(now)} {public_id}: still {status}, code {current[1]}, reason {current[2]}; "
                     f"{max(0, round(self.deadline - now))} s left")
            self.last, self.said_at = current, now

    def reason(self, grown: frozenset[str] | None) -> str:
        if self.counts is None:
            return "not read"
        if grown is None:
            return "metrics unreadable"
        return ",".join(sorted(grown)) or "not seen"


def admission_deadline(paid_at: float, now: float) -> float:
    """ADMISSION_BOUND_S after the last payment, or after now when setup continues later."""
    return max(paid_at, now) + ADMISSION_BOUND_S


def utc(epoch: float) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(epoch))


def wait_admitted(post: Callable[[], tuple[int, bytes]], public_id: str, deadline: float,
                  clock: Callable[[], float] = time.time, sleep: Callable[[float], None] = time.sleep,
                  watch: Watch | None = None) -> float:
    """One event every ADMISSION_POLL_S until a 202; 429 and 503 mean «not yet» (Watch tells the 503s apart),
    anything else fails."""
    watch = watch or Watch(say=lambda _: None, clock=clock, deadline=deadline)
    while True:
        status, body, grown = watch.probe(post)
        if status == 202:
            return clock()
        if status not in ADMISSION_WAITING:
            raise RuntimeError(f"admission of {public_id}: ingest answered {status}: {body[:200]!r}")
        watch.refused(public_id, status, body, grown)
        if clock() >= deadline:
            raise RuntimeError(f"admission of {public_id}: still {status} at {utc(deadline)}: {body[:200]!r}; "
                               f"run setup again to keep waiting for the same organizations")
        sleep(ADMISSION_POLL_S)


def save_private(path: Path, document: dict[str, Any]) -> None:
    """Replaces the file atomically with mode 0600: a run never sees half a target."""
    temporary = path.with_suffix(".tmp")
    temporary.unlink(missing_ok=True)
    with open(temporary, "x", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        sink.write(json.dumps(document, indent=1) + "\n")
    temporary.replace(path)


def read_document(path: Path, refused: type[Exception]) -> dict[str, Any]:
    """The target file as a JSON object; a damaged one refuses with its path instead of a traceback."""
    try:
        document = json.loads(path.read_text())
    except ValueError as error:
        raise refused(f"{path} is not valid JSON ({error}): remove it and run setup again") from None
    if not isinstance(document, dict):
        raise refused(f"{path} holds a JSON {type(document).__name__}, not an object: remove it and run setup again")
    return document


def pending(path: Path, required: tuple[str, ...], refused: type[Exception]) -> dict[str, Any] | None:
    """None without a file; an unfinished target to continue; a finished one refuses."""
    if not path.exists():
        return None
    document = read_document(path, refused)
    if document.get("admitted", True):
        raise refused(f"{path} exists: this stand already has its target (remove it to make a new one)")
    absent = [key for key in (*required, "paid_at") if not document.get(key)]
    if absent:
        raise refused(f"{path} is an unfinished target without {absent}: remove it and run setup again")
    return document


def check_admitted(document: dict[str, Any], path: Path, setup_command: str, refused: type[Exception]) -> None:
    """A target of an older setup has no mark and was written only after admission."""
    if not document.get("admitted", True):
        raise refused(f"setup has not seen ingest admit every site of {path} yet: run {setup_command} again "
                      f"(it continues the same organizations)")


def wait_all(post: Callable[[str], tuple[int, bytes]], public_ids: list[str], paid_at: float,
             say: Callable[[str], None] = print, clock: Callable[[], float] = time.time,
             sleep: Callable[[float], None] = time.sleep, counts: UnavailableCounts | None = None) -> float:
    """Every site in turn, under one deadline from the last payment; returns when the last one was admitted.
    With `counts` a 503 is told apart by its reason; without it every 503 waits."""
    deadline = admission_deadline(paid_at, clock())
    say(f"waiting for a 202 on {len(public_ids)} site(s) until {utc(deadline)}: ingest learns a payment within "
        f"{ADMISSION_BOUND_S} s (plan cache {PLAN_CACHE_TTL_S} s + quota-window read {WINDOW_READ_S} s + margin)")
    watch = Watch(say=say, clock=clock, deadline=deadline, counts=counts)
    admitted_at = clock()
    for public_id in public_ids:
        admitted_at = wait_admitted(lambda: post(public_id), public_id, deadline, clock, sleep, watch)
    return admitted_at
