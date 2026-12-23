"""What the journal wait probe's samples say (wait_probe.py records them). Diagnostic only.

Writers. A writer is a client backend of a member of ingest_writer. Per sample (Sample):
- waits: wait class → wait event → writers that are not idle and wait on it. A writer that is
  `active` with no wait event is on a CPU or queued for one: on a one-CPU database that is the
  starvation case, counted as the event CPU_WAIT and judged like any other;
- writers: every writer backend present;
- working: writers neither idle nor waiting for their client (Client:ClientRead): the ones the
  database is busy with.

Wait classes. An event belongs to the class of its wait type, except the COMMIT_PATH events, which
form one class. A commit passes through them in turn (COMMIT_PATH says why each one is on the path),
so a pool blocked on commits splits between them as the queue moves: on the 2026-12-22 16:21Z run the
writers sat on WALWrite and SyncRep together at 16:44:00 and no single type reached the threshold.

Pool and threshold. The pool is the number of writers working at once in the POOL_MIN_SAMPLES-th
busiest sample (the third-largest working count); a stall needs max(STALL_MIN_BACKENDS,
ceil(STALL_SHARE × pool)) writers.
Not the writer backends present: that run kept 11 connected and never more than 10 working at once
(the ingest pool), so 80 % of 11 set the bar at 9 and missed 8 writers on WALWrite for 1.5 s. Not a
plain maximum either: a backend that works for one or two samples would raise the bar for the whole
run.

Stall: the samples in which one class holds at least the threshold, joined into one window while the
next such sample comes at most STALL_MAX_GAP_S after the last (a dip below the threshold for a sample
or two, or a missing sample, is the same stall), then kept if it lasts at least STALL_MIN_S from its
first to its last sample. The window reports its start, its length and the composition at its peak.

Database idle under load: at least IDLE_MIN_S of samples in which no writer works, between the first
and the last sample in which one did (the load phase as the database sees it). At 500 requests a
second over ten writers a healthy path never leaves the database waiting that long on its client: the
stall is upstream of the database (the ingest process, the network or the host). Writers waiting for
their client are counted per sample (working against writers); the database alone cannot say why.

WAL fsync latency: from the WAL rows of pg_stat_io, kept every SNAPSHOT_EVERY_S, the mean per interval
is Δfsync_time / Δfsyncs (track_wal_io_timing is on on the stand). Backends flush these counters to
shared memory about once a second, not per call, so an interval mean can spread over its neighbours.
"""
from __future__ import annotations

import math
import time
from collections import Counter
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

# The steady_500 run of 2026-12-22 14:38Z released 10 writer connections at one instant in a burst;
# 8 of them waiting together is the writer pool blocked, not a few slow requests.
STALL_MIN_BACKENDS = 8
STALL_SHARE = 0.8
POOL_MIN_SAMPLES = 3
STALL_MIN_S = 0.2
STALL_MAX_GAP_S = 0.5
IDLE_MIN_S = 0.5
IDLE_SHOWN_MIN_S = 1.0  # the verdict line names only these; facts.json keeps every idle window
SILENCE_S = 2.0  # a gap between samples longer than this is counted as missing time
SHOWN_WINDOWS = 15
WORST_FSYNC_INTERVALS = 5
FSYNC_MAX_INTERVAL_S = 6.0  # two snapshot intervals: a longer one spans a gap in the samples, not one mean
CPU_WAIT = ("CPU", "active-not-waiting")
CLIENT_READ = "Client:ClientRead"
COMMIT_PATH_CLASS = "commit path"
COMMIT_PATH = {
    "LWLock:WALWrite": "queued behind the backend writing WAL out to the local disk",
    "IO:WalWrite": "writing its own WAL out to the local disk",
    "IO:WalSync": "fsync of the local WAL file",
    "IPC:SyncRep": "waiting for the synchronous standby to confirm the flush (synchronous_commit)",
}
IDLE_UNDER_LOAD = ("database idle ≥ 0.5 s under load (the stall is upstream of the database: ingest process, "
                   "network or host)")


@dataclass(frozen=True)
class Sample:
    at: float
    waits: dict[str, dict[str, int]] = field(default_factory=dict)
    writers: int = 0
    working: int = 0


def wait_class(wait_type: str, event: str) -> str:
    return COMMIT_PATH_CLASS if f"{wait_type}:{event}" in COMMIT_PATH else wait_type


def sample_of(raw: Mapping[str, Any]) -> Sample:
    """One probe line → its writer counts; entries of other backend classes are ignored."""
    waits: dict[str, dict[str, int]] = {}
    writers = working = 0
    for entry in raw.get("a") or []:
        if not (isinstance(entry, list) and len(entry) == 5 and entry[0] == "writer" and isinstance(entry[4], int)):
            continue
        _, state, wait_type, event, count = entry
        writers += count
        if state == "idle":
            continue
        if not wait_type:
            if state != "active":
                continue
            wait_type, event = CPU_WAIT
        key = f"{wait_type}:{event or '?'}"
        working += 0 if key == CLIENT_READ else count
        events = waits.setdefault(wait_class(wait_type, event or "?"), {})
        events[key] = events.get(key, 0) + count
    return Sample(float(raw["at"]), waits, writers, working)


def pool_size(samples: Iterable[Sample]) -> int:
    working = sorted((sample.working for sample in samples), reverse=True)
    return working[POOL_MIN_SAMPLES - 1] if len(working) >= POOL_MIN_SAMPLES else 0


def stall_threshold(pool: int) -> int:
    return max(STALL_MIN_BACKENDS, math.ceil(STALL_SHARE * pool))


def runs(samples: Sequence[Sample], member: Any) -> list[list[Sample]]:
    """Maximal runs of consecutive samples for which member(sample) holds, split at gaps."""
    found: list[list[Sample]] = []
    current: list[Sample] = []
    for sample in samples:
        if current and (not member(sample) or sample.at - current[-1].at > STALL_MAX_GAP_S):
            found.append(current)
            current = []
        if member(sample):
            current.append(sample)
    return [*found, current] if current else found


def span(run: Sequence[Sample]) -> float:
    return round(run[-1].at - run[0].at, 6)  # float epochs: 0.3 - 0.1 < 0.2


def merged(found: Sequence[list[Sample]]) -> list[list[Sample]]:
    """Runs of one class at most STALL_MAX_GAP_S apart joined: a dip below the threshold for a sample or
    two is the same stall, not a new one (and its fragments are judged by their joint length)."""
    joined: list[list[Sample]] = []
    for run in found:
        if joined and run[0].at - joined[-1][-1].at <= STALL_MAX_GAP_S:
            joined[-1] = [*joined[-1], *run]
        else:
            joined.append(list(run))
    return joined


def stalls(samples: Sequence[Sample], threshold: int) -> list[dict[str, Any]]:
    found = []
    for name in sorted({name for sample in samples for name in sample.waits}):
        def blocked(sample: Sample, name: str = name) -> bool:
            return sum(sample.waits.get(name, {}).values()) >= threshold

        for run in merged(runs(samples, blocked)):
            if span(run) < STALL_MIN_S:
                continue
            peak = max(run, key=lambda sample: sum(sample.waits[name].values()))
            events: Counter[str] = Counter()
            for sample in run:
                events.update(sample.waits[name])
            found.append({"start": run[0].at, "duration_s": round(span(run), 3), "class": name,
                          "dominant": max(sorted(events), key=lambda key: events[key]),
                          "composition": dict(sorted(peak.waits[name].items(), key=lambda item: -item[1])),
                          "backends_max": sum(peak.waits[name].values()), "threshold": threshold})
    return sorted(found, key=lambda stall: stall["start"])


def idle_windows(samples: Sequence[Sample]) -> list[dict[str, Any]]:
    busy = [index for index, sample in enumerate(samples) if sample.working]
    if not busy:
        return []
    phase = samples[busy[0]:busy[-1] + 1]
    return [{"start": run[0].at, "duration_s": round(span(run), 3)}
            for run in runs(phase, lambda sample: sample.working == 0) if span(run) >= IDLE_MIN_S]


def percentile(values: Sequence[float], share: float) -> float:
    ordered = sorted(values)
    return ordered[max(0, math.ceil(share * len(ordered)) - 1)]


def wal_fsync(snapshots: Sequence[tuple[float, Any]]) -> dict[str, Any]:
    """Mean WAL fsync latency (ms) per snapshot interval: (time, [writes, write_time, fsyncs, fsync_time])."""
    usable = [(at, io) for at, io in snapshots if isinstance(io, list) and len(io) == 4
              and all(isinstance(value, (int, float)) for value in io)]
    intervals = [(at, (io[3] - earlier[3]) / (io[2] - earlier[2]), io[2] - earlier[2])
                 for (since, earlier), (at, io) in zip(usable, usable[1:])
                 if io[2] > earlier[2] and at - since <= FSYNC_MAX_INTERVAL_S]
    if not intervals:
        return {"intervals": 0}
    means = [mean for _, mean, _ in intervals]
    worst = sorted(intervals, key=lambda interval: -interval[1])[:WORST_FSYNC_INTERVALS]
    return {"intervals": len(intervals), "p50_ms": round(percentile(means, 0.5), 3),
            "p99_ms": round(percentile(means, 0.99), 3), "max_ms": round(max(means), 3),
            "worst": [{"end": at, "mean_ms": round(mean, 3), "fsyncs": count} for at, mean, count in worst]}


def totals(samples: Iterable[Sample]) -> dict[str, int]:
    """Writer backend-samples per wait event over the run."""
    counted: Counter[str] = Counter()
    for sample in samples:
        for events in sample.waits.values():
            counted.update(events)
    return dict(sorted(counted.items(), key=lambda item: (-item[1], item[0])))


def missing_time(times: Sequence[float]) -> float:
    return sum(later - earlier for earlier, later in zip(times, times[1:]) if later - earlier > SILENCE_S)


def summarize(samples: Sequence[Sample], missing: Sequence[str], replication: Sequence[Any] = (),
              io: Sequence[tuple[float, Any]] = ()) -> dict[str, Any]:
    flush = [row[4] for snapshot in replication for row in snapshot
             if isinstance(row, list) and len(row) == 6 and isinstance(row[4], (int, float))]
    sync = sorted({row[2] for snapshot in replication for row in snapshot
                   if isinstance(row, list) and len(row) == 6 and row[2]})
    pool = pool_size(samples)
    return {"samples": len(samples), "missing": list(missing),
            "missing_s": round(missing_time([sample.at for sample in samples]), 1),
            "pool": pool, "threshold": stall_threshold(pool), "stalls": stalls(samples, stall_threshold(pool)),
            "idle_windows": idle_windows(samples), "totals": totals(samples), "wal_fsync": wal_fsync(io),
            "replication": {"flush_lag_max_s": max(flush) if flush else None, "sync_states": sync}}


def stall_windows(summary: Mapping[str, Any]) -> list[dict[str, Any]]:
    """Every stall and database-idle window of a summary, in time order: what host readings are paired with."""
    found = [{"start": row["start"], "duration_s": row["duration_s"], "kind": row["class"]}
             for row in summary.get("stalls") or []]
    found += [{"start": row["start"], "duration_s": row["duration_s"], "kind": "database idle"}
              for row in summary.get("idle_windows") or []]
    return sorted(found, key=lambda row: row["start"])


def clock(at: float) -> str:
    return f"{time.strftime('%H:%M:%S', time.gmtime(at))}Z"


def listed(items: Sequence[str]) -> str:
    shown = ", ".join(items[:SHOWN_WINDOWS])
    return shown + (f", {len(items) - SHOWN_WINDOWS} more in facts.json" if len(items) > SHOWN_WINDOWS else "")


def stall_text(stall: Mapping[str, Any]) -> str:
    if stall.get("class") == COMMIT_PATH_CLASS:
        parts = ", ".join(f"{key.split(':', 1)[1]} {count}" for key, count in stall["composition"].items())
        what = f"{COMMIT_PATH_CLASS}: {parts}"
    else:
        what = stall["dominant"]
    return f"{clock(stall['start'])} {stall['duration_s']:.2f} s {what} ({stall['backends_max']} writers)"


def fsync_text(fsync: Mapping[str, Any]) -> str:
    if not fsync.get("intervals"):
        return "WAL fsync latency: no intervals with an fsync"
    worst = ", ".join(f"{clock(row['end'])} {row['mean_ms']:.2f} ms" for row in fsync["worst"])
    return (f"WAL fsync mean per {fsync['intervals']} intervals of ~3 s: p50 {fsync['p50_ms']:.2f} ms, "
            f"p99 {fsync['p99_ms']:.2f} ms, max {fsync['max_ms']:.2f} ms; worst (interval end): {worst}")


def detail(summary: Mapping[str, Any] | None) -> str:
    if not isinstance(summary, Mapping):
        return "not recorded"
    parts = [f"{summary.get('samples', 0)} samples"]
    if summary.get("missing") or summary.get("missing_s"):
        parts.append(f"missing: {'; '.join(summary.get('missing') or []) or 'none'}, "
                     f"{summary.get('missing_s', 0)} s without samples")
    found = [stall_text(stall) for stall in summary.get("stalls") or []]
    parts.append(f"{len(found)} stall(s) of ≥ {summary.get('threshold', STALL_MIN_BACKENDS)} writers "
                 f"(max({STALL_MIN_BACKENDS}, {STALL_SHARE:.0%} of {summary.get('pool', 0)}, writers working at once "
                 f"in the sample ranked {POOL_MIN_SAMPLES} by that count)) on one wait class for ≥ "
                 f"{STALL_MIN_S:g} s, dips up to {STALL_MAX_GAP_S:g} s joined; "
                 f"{COMMIT_PATH_CLASS} = {' + '.join(COMMIT_PATH)}; {':'.join(CPU_WAIT)} = active with no wait "
                 "event" + (f": {listed(found)}" if found else ""))
    idle = summary.get("idle_windows") or []
    long_idle = [f"{clock(row['start'])} {row['duration_s']:.1f} s" for row in idle
                 if row["duration_s"] >= IDLE_SHOWN_MIN_S]
    parts.append(f"{IDLE_UNDER_LOAD}: {len(idle)} window(s), {sum(row['duration_s'] for row in idle):.1f} s in all; "
                 f"≥ {IDLE_SHOWN_MIN_S:g} s: " + (listed(long_idle) if long_idle else "none"))
    top = list((summary.get("totals") or {}).items())[:5]
    parts.append("writer wait totals (backend-samples): " + (", ".join(f"{key} {value}" for key, value in top)
                                                             or "none"))
    parts.append(fsync_text(summary.get("wal_fsync") or {}))
    replication = summary.get("replication") or {}
    parts.append(f"standby flush lag max {replication.get('flush_lag_max_s')} s, sync state "
                 f"{', '.join(replication.get('sync_states') or []) or 'unrecorded'}")
    return "; ".join(parts)
