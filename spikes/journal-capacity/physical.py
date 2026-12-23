"""Capture raw read-only probes; fail closed. JSON consistency is not native truth."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
import hashlib
from pathlib import Path
import subprocess
import time
from typing import Any

ROOT = Path(__file__).resolve().parent
MINUTE_US = 60_000_000


@dataclass(frozen=True)
class Probe:
    kind: str
    actor: str
    started_us: int
    ended_us: int
    sha256: str
    body: str


def snapshot(service: str, deadline_ns: int, *, native_go: str) -> Probe:
    """Future parent-approved diagnostic only; no service starts or mutations."""
    if not native_go or service not in ("primary", "standby"):
        raise ValueError(
            "physical capture: parent native GO and fixed service required"
        )
    remaining = (deadline_ns - time.monotonic_ns()) / 1e9
    if remaining <= 0 or remaining > 1800:
        raise ValueError("physical capture: expired/renewed diagnostic deadline")
    started = time.monotonic_ns() // 1000
    result = subprocess.run(
        [
            "psql",
            "-X",
            "--no-psqlrc",
            "--csv",
            "--set=ON_ERROR_STOP=1",
            f"service=journal_capacity_{service}",
            "--file",
            str(ROOT / "sql/physical_snapshot.sql"),
        ],
        capture_output=True,
        text=True,
        timeout=min(remaining, 10),
        check=True,
    )
    ended = time.monotonic_ns() // 1000
    return Probe(
        "catalog_activity_lsn",
        service,
        started,
        ended,
        hashlib.sha256(result.stdout.encode()).hexdigest(),
        result.stdout,
    )


def validate_evidence(evidence: Mapping[str, Any]) -> tuple[str, tuple[str, ...]]:
    """Native reviewers must check raw witnesses and authority, never supplied PASS flags."""
    required = (
        "clock_attestation",
        "reader_trace",
        "writer_roster",
        "round_trace",
        "relation_inventory",
        "file_observations",
        "commit_replay_trace",
        "retired_kid_trace",
        "maintenance_trace",
        "equivalence_trace",
    )
    missing = tuple(key for key in required if not evidence.get(key))
    if missing:
        return "ADR_REVIEW_REQUIRED", tuple(f"NOT_RUN: {key}" for key in missing)
    try:
        problems = (
            clock_problems(evidence["clock_attestation"])
            + reader_problems(evidence["reader_trace"], evidence["writer_roster"])
            + round_problems(evidence["round_trace"])
            + removal_problems(evidence)
            + kid_problems(evidence["retired_kid_trace"], evidence["writer_roster"])
        )
        # Maintenance/RC/atomicity need actual independent native execution review.
        if not evidence.get("native_review_id"):
            problems += (
                "native review not performed: maintenance/equivalence/authority",
            )
    except (KeyError, TypeError, ValueError) as error:
        return "ADR_REVIEW_REQUIRED", (f"invalid raw physical evidence: {error}",)
    return (
        ("ADR_REVIEW_REQUIRED", problems)
        if problems
        else (
            "CONSISTENT_NOT_NATIVE_PROVEN",
            ("parent native review and separate performance GO required",),
        )
    )


def clock_problems(clock: Mapping[str, Any]) -> tuple[str, ...]:
    offsets = clock["offset_intervals_us"]
    if (
        clock["authority_host_id"] in clock["database_host_ids"]
        or not clock["raw_attestation"]
    ):
        return ("clock: no independent external UTC authority",)
    if not offsets or any(
        len(pair) != 2
        or pair[0] > pair[1]
        or max(abs(value) for value in pair) > 1_000_000
        for pair in offsets
    ):
        return ("clock: error including uncertainty exceeds 1s",)
    return ()


def reader_problems(
    readers: Sequence[Mapping[str, Any]], roster: Sequence[str]
) -> tuple[str, ...]:
    if {row["writer_id"] for row in readers} != set(roster) or len(roster) != 48:
        return ("reader: incomplete 48-writer roster",)
    problems = tuple(
        f"reader {row['writer_id']}: unproven last READ/drain"
        for row in readers
        if not row["backend_trace"]
        or row["backend_done_us"] is None
        or row["last_read_end_us"] > row["received_us"] + 10_000_000
        or row["begin_response_us"] > row["received_us"] + 2_000_000
        or row["backend_done_us"] > row["detach_start_us"]
        or row["last_read_end_us"] > row["guard_end_us"]
    )
    return problems


def round_problems(trace: Mapping[str, Any]) -> tuple[str, ...]:
    leaves = trace["leaves"]
    if {row["table"] for row in leaves} != {"event", "business"} or len(leaves) != 2:
        return ("round: both simultaneous due leaves required",)
    start, deadline = trace["start_us"], trace["deadline_us"]
    if deadline != start + 25 * MINUTE_US or trace["end_us"] > deadline:
        return ("round: renewed/missed absolute global deadline",)
    if trace["catalog_finalize_retry_drop_commit_verify_us"] > 3 * MINUTE_US:
        return ("round: ALL short work exceeds shared 3min",)
    return tuple(
        f"round {row['table']}: missed guard/queue/wait bound"
        for row in leaves
        if row["due_us"] != row["leaf_end_us"] + row["window_us"] + MINUTE_US
        or start > row["due_us"] + MINUTE_US
        or row["detach_wait_us"] > 11 * MINUTE_US
        or any(item != deadline for item in row["restart_deadlines_us"])
    )


def parse_lsn(value: str) -> int:
    high, low = value.split("/")
    if not high or not low or len(high) > 8 or len(low) > 8:
        raise ValueError("invalid PostgreSQL LSN")
    return (int(high, 16) << 32) | int(low, 16)


def removal_problems(evidence: Mapping[str, Any]) -> tuple[str, ...]:
    inventory = evidence["relation_inventory"]
    files = evidence["file_observations"]
    trace = evidence["commit_replay_trace"]
    if not inventory or not any(row["kind"] == "heap" for row in inventory):
        return ("removal: missing original heap and ALL-index inventory",)
    expected = {
        (row["oid"], row["path"], node)
        for row in inventory
        for node in ("primary", "standby")
    }
    observed = {
        (row["oid"], row["path"], row["node"])
        for row in files
        if row["errno"] == "ENOENT"
        and row["syscall"] == "lstat"
        and row["raw_capture"]
        and row["observed_us"] >= trace["replay_confirmed_us"]
    }
    if (
        observed != expected
        or not trace["commit_response"]
        or not trace["standby_readback"]
    ):
        return (
            "removal: physical heap/index absence or committed replay witness missing",
        )
    if parse_lsn(trace["replayed_lsn"]) < parse_lsn(trace["commit_fence_lsn"]):
        return ("removal: standby has not replayed committed DROP fence",)
    if trace["replay_confirmed_us"] - evidence["round_trace"]["end_us"] > MINUTE_US:
        return ("removal: standby confirmation exceeded 1min",)
    return ()


def kid_problems(trace: Mapping[str, Any], roster: Sequence[str]) -> tuple[str, ...]:
    if (
        set(trace["drained_writers"]) != set(roster)
        or not trace["all_inflight_backend_trace"]
    ):
        return ("retired kid: incomplete writer/in-flight drain",)
    if not trace["inventory"] or trace["last_old_insert_us"] > trace["cut_us"]:
        return ("retired kid: inventory/no-old-insert cut absent",)
    if (
        trace["max_old_accepted_utc_us"] + 89 * MINUTE_US
        >= trace["rotation_utc_us"] + 240 * MINUTE_US
    ):
        return ("retired kid: max accepted+7d+89min is not below rotation+7d+4h",)
    return ()
