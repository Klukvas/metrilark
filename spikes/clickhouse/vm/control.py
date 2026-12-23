"""Fail-closed gate, durable external receipts, and recovery comparisons."""
from __future__ import annotations

import hashlib
import json
import math
import os
import re
import signal
import struct
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from harness import ROOT

TABLES = ("events_raw", "events_raw_staging", "quarantine", "dirty_days", "ingest_checkpoint")
PROFILE_IDS = ("fsync-powercut", "powercut-negative-control", "fsync-throughput")
RUNTIME = ROOT / "vm" / "runtime"
ACK_FAULT_BOUND_NS = 250_000_000
MAX_FAULT_ATTEMPTS = 3


class Blocked(RuntimeError):
    """The experiment lacks a prerequisite; this does not refute ClickHouse."""


class Refuted(RuntimeError):
    """An acknowledged row was lost or corrupted after a valid guest power cut."""


@dataclass(frozen=True)
class Resources:
    cpus: int = 2
    memory_mib: int = 3072
    disk_gib: int = 16
    clickhouse_memory_mib: int = 1536

    def __post_init__(self) -> None:
        if not (1 <= self.cpus <= 4 and 2048 <= self.memory_mib <= 16384
                and 16 <= self.disk_gib <= 128
                and 512 <= self.clickhouse_memory_mib <= self.memory_mib - 1024):
            raise Blocked("VM resources exceed the bounded local spike envelope")


def require_gate(arguments: Any, profile: str = "powercut") -> None:
    gate_path = getattr(arguments, "parent_gate", None)
    if gate_path is None:
        raise Blocked("parent heavy execution gate not opened")
    path = Path(gate_path).resolve()
    if not path.is_relative_to(ROOT) or not path.is_file():
        raise Blocked("profile gate must be an existing file within this spike")
    try:
        gate = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        raise Blocked("unreadable profile parent gate") from error
    if (profile not in {"powercut", "full", "full-bootstrap", "full-scrub-tiny", "backup"} or not isinstance(gate, dict)
            or type(gate.get("authorized")) is not bool
            or gate != {"ticket": "3-00", "profile": profile, "authorized": True}):
        raise Blocked("invalid profile parent gate")


def owned_path(path: Path, directory: Path) -> Path:
    resolved = path.resolve()
    if not resolved.is_relative_to(directory.resolve()) or resolved == directory.resolve():
        raise Blocked("VM artifact path escapes its private runtime directory")
    if any(character in str(resolved) for character in (",", "\n", "\r")):
        raise Blocked("unsupported VM artifact path characters")
    return resolved


def validate_identity(name: str, run_id: str, disk: Path, directory: Path,
                      argv: str, expected_pid: int, actual_pid: int) -> None:
    owned_path(disk, directory)
    if not re.fullmatch(r"[0-9a-f]{32}", run_id):
        raise Blocked("invalid VM run ID")
    if name != f"metrilark-300-{run_id}" or expected_pid != actual_pid:
        raise Blocked("VM process identity mismatch")
    if name not in argv or str(disk.resolve()) not in argv or "qemu-system-aarch64" not in argv:
        raise Blocked("owned QEMU process command no longer matches")


def append_receipt(path: Path, record: dict[str, Any]) -> None:
    """Receipts live outside guest memory and disk; persist before issuing the fault."""
    with path.open("ab") as output:
        output.write(json.dumps(record, sort_keys=True).encode() + b"\n")
        output.flush()
        os.fsync(output.fileno())


def row_binary(identifier: int, payload: bytes) -> bytes:
    size = len(payload)
    length = bytearray()
    while size >= 128:
        length.append((size & 127) | 128)
        size >>= 7
    length.append(size)
    return struct.pack("<Q", identifier) + bytes(length) + payload


def compare_receipts(receipts: list[dict[str, Any]], recovered: dict[tuple[str, int], bytes]) -> dict:
    if not receipts:
        raise Blocked("cannot validate an empty acknowledged receipt set")
    failures = []
    for receipt in receipts:
        key = (receipt["table"], receipt["id"])
        actual = recovered.get(key)
        if actual is None or hashlib.sha256(actual).hexdigest() != receipt["row_binary_sha256"]:
            failures.append({"table": key[0], "id": key[1], "missing": actual is None})
    if failures:
        raise Refuted(json.dumps({"lost_or_changed_acknowledged_rows": failures}))
    return {"acknowledged_rows_checked": len(receipts), "content_matches": True}


def percentile95(samples: list[float]) -> float:
    if not samples or any(not math.isfinite(value) or value < 0 for value in samples):
        raise ValueError("latencies must be a nonempty finite nonnegative sample")
    return sorted(samples)[math.ceil(len(samples) * 0.95) - 1]


def fault_is_timely(ack_ns: int, fault: dict) -> bool:
    if fault.get("returncode") != -signal.SIGKILL or fault.get("signal") != "SIGKILL":
        raise Blocked("INVALID_FAULT: process death was not confirmed SIGKILL")
    before = fault["kill_call_before_monotonic_ns"]
    after = fault["kill_call_after_monotonic_ns"]
    confirmed = fault["confirmed_dead_monotonic_ns"]
    if not ack_ns <= before <= after <= confirmed:
        raise Blocked("INVALID_FAULT: ACK/kill/death timestamp order is inconsistent")
    # Actual signal delivery lies inside the call bracket; confirmed death is a
    # conservative upper bound on guest-memory-loss completion, including scheduling.
    return confirmed - ack_ns <= ACK_FAULT_BOUND_NS


def scheduled_coverage(samples: list[dict], interval: float = 0.5) -> dict:
    if not samples:
        raise Blocked("empty cadence evidence")
    missed = [index for index, sample in enumerate(samples)
              if sample.get("skipped") or sample.get("started_monotonic") is None
              or sample["started_monotonic"] >= sample["scheduled_monotonic"] + interval
              or sample["finished_monotonic"] > sample["scheduled_monotonic"] + interval]
    completed = [sample for sample in samples if not sample.get("skipped")]
    latest_finished = max((sample["finished_monotonic"] for sample in completed), default=samples[0]["scheduled_monotonic"])
    elapsed = max(len(samples) * interval, latest_finished - samples[0]["scheduled_monotonic"])
    return {"missed_slot_indices": missed, "scheduled_slots": len(samples),
            "completed_inserts": len(completed), "scheduled_coverage": not missed,
            "average_inserts_per_second": len(completed) / elapsed}
