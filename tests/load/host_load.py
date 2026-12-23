"""How busy the host was with work that is not the run: evidence for the reader, never a verdict.

A laptop stand shares its CPU with whatever else the machine does. A run disturbed by other heavy jobs
still records its numbers, but they are not clean capacity evidence, and the reader must be told.

Detection, and why this one on macOS:
- the load average is recorded (start, every sampler tick, end) next to the logical CPU count, but it
  cannot judge "busy": it counts runnable threads of every process, the Docker VM's vCPU threads and
  the stand itself included, and cannot say whose they are;
- at the first sampler tick HOST_PS_INTERVAL_S or more after the last reading (a tick takes 5 to
  10 s, so a reading every 15 to 20 s; one `ps` each) the runner reads `ps -Ao pid=,pcpu=,comm= -r`.
  On macOS `%cpu` is a decaying average over about the last minute (ps(1)), not the lifetime average
  Linux shows: a reading leans on its last seconds but still carries the minute before, so readings
  15 s apart place the start of other work to within one interval, not to the second. One reading a
  minute (before 2026-12-22, and ~2 min with slow ticks) could not be matched with a 1 s database
  stall. The sum over every process except the
  Docker VM (DOCKER_VM_PREFIXES: the stand's databases and k6 run inside it), the harness itself and
  the stand's own host processes (ingest, worker, API: the system under test) is the CPU other jobs
  took, in cores;
- the host is busy when that sum averages above BUSY_CORES over any window of BUSY_WINDOW_S that
  holds readings spanning at least BUSY_MIN_SPAN_S (the last, shorter window counts as the SLO windows
  do); the verdict line gives each busy span with its times, and facts.json pairs every database
  stall window (wait_analysis.py) with the nearest reading (stall_readings). Only the command
  basename and its %cpu are stored: no arguments, no user names, no pids;
- a failed or empty listing is a missing reading, never a quiet host. With fewer than
  MIN_READING_SHARE of the expected readings the line says "host load unknown", unless the readings
  that exist already show a busy window;
- elsewhere (procps on Linux) `ps -r` means "running processes only" and `%cpu` is a lifetime
  average, so the process sample is not taken there (process_support names why); the load average is
  kept on every platform.
"""
from __future__ import annotations

import os
import time
from collections.abc import Iterable, Mapping, Sequence
from typing import Any

# The 5-02 rule for "other work disturbed the run": more than two cores on average over five minutes.
# Informational only, so a later run's readings can move it without hiding or making any failure.
BUSY_CORES = 2.0
BUSY_WINDOW_S = 300.0
BUSY_MIN_SPAN_S = 240.0
HOST_PS_INTERVAL_S = 15.0
TOP_PROCESSES = 5
MIN_READING_SHARE = 0.8
# Command basenames of the Docker Desktop VM and its helpers (Virtualization.framework, QEMU, krun,
# HyperKit backends): what runs inside them is the stand, not other work.
DOCKER_VM_PREFIXES = ("com.apple.Virtualization.VirtualMachine", "com.docker.", "qemu-system-", "krunkit",
                      "vpnkit", "Docker Desktop", "docker")


def process_support(system: str) -> str | None:
    """None where the process sample means what this module assumes; otherwise why it is not taken."""
    if system == "Darwin":
        return None
    return (f"not supported on {system or 'an unknown system'}: there `ps -r` lists running processes only "
            "and %cpu is a lifetime average")


def reading_due(last: float | None, now: float) -> bool:
    return last is None or now - last >= HOST_PS_INTERVAL_S


def load_reading() -> dict[str, Any]:
    one, five, fifteen = os.getloadavg()
    return {"load_avg": [round(one, 2), round(five, 2), round(fifteen, 2)], "cpus": os.cpu_count()}


def basename(command: str) -> str:
    """The executable's name without its directory; macOS `comm` is the full path, spaces included."""
    return command.rstrip("/").rsplit("/", 1)[-1] or command


def parse_ps(text: str) -> list[tuple[int, float, str]]:
    """Lines of `ps -Ao pid=,pcpu=,comm=`: pid, %cpu, command (which may hold spaces and parentheses).

    A line that does not parse is skipped: a process that exits while ps reads it can leave one."""
    rows = []
    for line in text.splitlines():
        fields = line.split(None, 2)
        if len(fields) != 3:
            continue
        try:
            rows.append((int(fields[0]), float(fields[1].replace(",", ".")), basename(fields[2].strip())))
        except ValueError:
            continue
    return rows


def is_docker_vm(name: str) -> bool:
    return name.startswith(DOCKER_VM_PREFIXES)


def process_reading(text: str, own_pids: Iterable[int]) -> dict[str, Any]:
    """The top processes by CPU and the cores other work used, from one ps listing."""
    rows = parse_ps(text)
    if not rows:
        raise ValueError("ps listed no processes")
    excluded = set(own_pids)
    top = sorted(rows, key=lambda row: row[1], reverse=True)[:TOP_PROCESSES]
    other = sum(cpu for pid, cpu, name in rows if pid not in excluded and not is_docker_vm(name))
    return {"top": [{"command": name, "cpu_percent": cpu} for _, cpu, name in top],
            "other_cores": round(other / 100.0, 2)}


def busy_windows(readings: Sequence[tuple[float, float]]) -> list[tuple[float, float]]:
    """(start, mean cores) of every window whose mean of other work exceeds BUSY_CORES."""
    ordered = sorted(readings)
    busy = []
    for index, (start, _) in enumerate(ordered):
        window = [(at, cores) for at, cores in ordered[index:] if at - start <= BUSY_WINDOW_S]
        if len(window) < 2 or window[-1][0] - start < BUSY_MIN_SPAN_S:
            continue
        mean = sum(cores for _, cores in window) / len(window)
        if mean > BUSY_CORES:
            busy.append((start, mean))
    return busy


def busy_spans(busy: Sequence[tuple[float, float]]) -> list[tuple[float, float, float]]:
    """Overlapping busy windows merged: (start, end, highest window mean)."""
    spans: list[tuple[float, float, float]] = []
    for start, mean in sorted(busy):
        if spans and start <= spans[-1][1]:
            first, _, worst = spans[-1]
            spans[-1] = (first, start + BUSY_WINDOW_S, max(worst, mean))
        else:
            spans.append((start, start + BUSY_WINDOW_S, mean))
    return spans


def clock(at: float) -> str:
    return time.strftime("%H:%M:%SZ", time.gmtime(at))


def stall_readings(windows: Iterable[Mapping[str, Any]], rows: Sequence[Mapping[str, Any]]) -> list[dict[str, Any]]:
    """Each stall window (start, duration_s, kind) with the process reading nearest its start."""
    readings = [row for row in rows if isinstance(row.get("host"), Mapping) and isinstance(row.get("at"), (int, float))]
    table = []
    for window in windows:
        nearest = min(readings, key=lambda row: abs(row["at"] - window["start"]), default=None)
        if nearest is None:
            table.append({**window, "reading": None})
            continue
        load = nearest.get("load_avg")
        table.append({**window, "reading": {
            "at": nearest["at"], "offset_s": round(nearest["at"] - window["start"], 1),
            "other_cores": nearest["host"].get("other_cores"),
            "load_avg_1m": load[0] if isinstance(load, list) and load else None,
            "top": nearest["host"].get("top")}})
    return table


def readings_of(rows: Sequence[Mapping[str, Any]]) -> list[tuple[float, float]]:
    return [(float(row["at"]), float(row["host"]["other_cores"])) for row in rows
            if isinstance(row.get("host"), Mapping) and isinstance(row["host"].get("other_cores"), (int, float))]


def summary(rows: Sequence[Mapping[str, Any]], recorded: Mapping[str, Any] | None) -> tuple[bool, str]:
    """Whether the host was busy, and the line that says what the run saw."""
    readings = readings_of(rows)
    expected = sum(1 for row in rows if "host" in row)
    loads = [row["load_avg"][0] for row in rows if isinstance(row.get("load_avg"), list) and row["load_avg"]]
    start, end = (recorded or {}).get("start") or {}, (recorded or {}).get("end") or {}
    parts = [f"{start.get('cpus', '?')} logical CPUs",
             f"load average 1 min at start {start.get('load_avg', ['?'])[0]}, peak {max(loads) if loads else '?'}, "
             f"at end {end.get('load_avg', ['?'])[0]}"]
    unsupported = (recorded or {}).get("process_sample")
    if unsupported:
        return False, "; ".join([*parts, f"host load unknown: process sample {unsupported}"])
    missing = expected - len(readings)
    if missing:
        parts.append(f"{missing} of {expected} host process readings missing")
    busy = busy_windows(readings)
    worst = max(busy, key=lambda window: window[1]) if busy else None
    if worst is None and (not readings or len(readings) < MIN_READING_SHARE * expected):
        return False, "; ".join([*parts, "host load unknown: too few process readings"])
    parts.append(f"other work peak {max(cores for _, cores in readings):.2f} cores over {len(readings)} readings")
    if worst is not None:
        spans = ", ".join(f"{clock(start)}–{clock(end)} (up to {mean:.2f})" for start, end, mean in busy_spans(busy))
        parts.append(f"{len(busy)} window(s) of {BUSY_WINDOW_S:.0f} s above {BUSY_CORES:g} cores, "
                     f"worst {worst[1]:.2f}: {spans}")
    tops = [row["host"]["top"] for row in rows if isinstance(row.get("host"), Mapping) and row["host"].get("top")]
    if tops:
        heaviest = max(tops, key=lambda top: sum(entry["cpu_percent"] for entry in top))
        parts.append("busiest listing: " + ", ".join(f"{entry['command']} {entry['cpu_percent']:.0f} %"
                                                     for entry in heaviest))
    return worst is not None, "; ".join(parts)
