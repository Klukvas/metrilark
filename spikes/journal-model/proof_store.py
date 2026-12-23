"""Immutable finite proof-store MODEL, not kernel authentication or disk durability proof.

Chunks below represent persistent storage, not a claim about Python RSS. No filesystem,
PGDATA, network, garbage collection or full-seed materialization is performed.
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, replace
from datetime import datetime
from typing import Iterable
from uuid import UUID

from model_types import Closed, Origin, Position, position_key, validate_position

FILE_LIMIT = 256 * 1024 * 1024
STORE_LIMIT = 1024 * 1024 * 1024
STREAM_LIMIT = 8 * 1024 * 1024
EMERGENCY_FREE = 2 * 1024 * 1024 * 1024
EVENT_PROJECTION_COUNT = 13_824_000
BUSINESS_KEY_COUNT = 4_838_400
DURABILITY_STEPS = ("temp_write", "file_fsync", "atomic_rename", "dir_fsync", "readback")


def utc6(value: str) -> str:
    try:
        parsed = datetime.strptime(value, "%Y-%m-%dT%H:%M:%S.%fZ")
    except (ValueError, TypeError) as error:
        raise Closed("accepted_at must be UTC with six fractional digits") from error
    if parsed.strftime("%Y-%m-%dT%H:%M:%S.%fZ") != value:
        raise Closed("accepted_at must be canonical UTC6")
    return value


def operation_path(operation: str) -> str:
    try:
        canonical = str(UUID(operation))
    except (ValueError, TypeError, AttributeError) as error:
        raise Closed("operation must be a UUID, never a path") from error
    if operation != canonical:
        raise Closed("operation UUID is not canonical")
    return f"model-proof-root/{canonical}.ndjson"


@dataclass(frozen=True)
class Actor:
    """Abstract fixed-peer policy; UID/PID inputs are trusted IPC axioms."""

    service: str
    uid: int
    pid: int
    operation: str
    scope: str

    def authorize(self, operation: str, uid: int, pid: int) -> None:
        operation_path(operation)
        if (
            self.service != "journal-local-actor"
            or self.scope != "restore-proof"
            or self.operation != operation
            or self.uid != uid
            or self.pid != pid
            or type(uid) is not int
            or uid <= 0
            or type(pid) is not int
            or pid <= 0
        ):
            raise Closed("fixed actor/peer/operation/scope mismatch")


@dataclass(frozen=True)
class Cut:
    system_identifier: str
    timeline: int
    flush_lsn: int
    fork_lsn: int

    def __post_init__(self) -> None:
        if (
            not re.fullmatch(r"[1-9][0-9]*", self.system_identifier)
            or not 1 <= int(self.system_identifier) < 1 << 64
            or type(self.timeline) is not int
            or not 1 <= self.timeline < 1 << 32
            or type(self.flush_lsn) is not int
            or type(self.fork_lsn) is not int
            or not 0 <= self.fork_lsn <= self.flush_lsn < 1 << 64
        ):
            raise Closed("invalid physical cut")


@dataclass(frozen=True)
class ProofRow:
    position: tuple[int, int]
    accepted_at: str

    def __post_init__(self) -> None:
        if validate_position(self.position) is None:
            raise Closed("proof rows cannot be bottom")
        utc6(self.accepted_at)

    def encode(self) -> bytes:
        return canonical_json([str(self.position[0]), str(self.position[1]), self.accepted_at])


def canonical_json(value: object) -> bytes:
    return (json.dumps(value, separators=(",", ":"), ensure_ascii=True) + "\n").encode("utf-8")


@dataclass(frozen=True)
class ProofHeader:
    operation: str
    origin: Origin
    h: Position
    closed_h: int | None
    cut: Cut
    catalog: tuple[tuple[str, str, str], ...]
    parent_origin: Origin | None = None
    physical_receipt_sha256: str | None = None

    def __post_init__(self) -> None:
        operation_path(self.operation)
        validate_position(self.h)
        if self.h is None:
            if self.closed_h is not None:
                raise Closed("bootstrap bottom must have null closed_h")
        elif type(self.closed_h) is not int or not self.h[0] < self.closed_h < 1 << 64:
            raise Closed("H must be strictly below its persisted closed horizon")
        names = tuple(entry[0] for entry in self.catalog)
        if names != tuple(sorted(set(names))):
            raise Closed("full catalog must be sorted and uniquely named")
        for name, lower, upper in self.catalog:
            if not name or utc6(lower) >= utc6(upper):
                raise Closed("invalid partition bounds")

    def value(self, row_count: int, row_bytes: int) -> dict[str, object]:
        return {
            "version": 1,
            "operation": self.operation,
            "dataset": self.origin.dataset,
            "activation": self.origin.activation,
            "epoch": self.origin.epoch,
            "parent_origin": vars(self.parent_origin or self.origin),
            "physical_receipt_sha256": self.physical_receipt_sha256,
            "certificate_kind": "bootstrap" if self.h is None else "monotone_processed",
            "coverage_kind": "monotone_highwater_suffix",
            "C": None if self.h is None else [str(value) for value in self.h],
            "closed_h": None if self.closed_h is None else str(self.closed_h),
            "cut": [
                self.cut.system_identifier,
                self.cut.timeline,
                str(self.cut.flush_lsn),
                str(self.cut.fork_lsn),
            ],
            "catalog": [list(entry) for entry in self.catalog],
            "row_count": row_count,
            "row_bytes": row_bytes,
        }


@dataclass(frozen=True)
class Manifest:
    header: ProofHeader
    row_count: int
    row_bytes: int
    byte_length: int
    sha256: str
    path: str


@dataclass(frozen=True)
class Body:
    manifest: Manifest
    chunks: tuple[bytes, ...]
    steps: tuple[str, ...]

    def readback(self, expected: ProofHeader | None = None) -> tuple[ProofRow, ...]:
        if self.steps != DURABILITY_STEPS:
            raise Closed("proof was not durably frozen/read back")
        manifest = self.manifest
        if any(
            type(value) is not int or value < 0
            for value in (manifest.row_count, manifest.row_bytes)
        ):
            raise Closed("manifest counts must be nonnegative exact integers")
        if manifest.path != operation_path(manifest.header.operation):
            raise Closed("proof path is not derived from operation")
        if expected is not None and manifest.header != expected:
            raise Closed("proof header/cut/origin mismatch")
        check_limits(manifest.byte_length, 0, EMERGENCY_FREE + manifest.byte_length)
        if any(not isinstance(chunk, bytes) or len(chunk) > STREAM_LIMIT for chunk in self.chunks):
            raise Closed("proof stream buffer limit exceeded")
        digest = hashlib.sha256()
        total = 0
        for chunk in self.chunks:
            digest.update(chunk)
            total += len(chunk)
        if total != manifest.byte_length or digest.hexdigest() != manifest.sha256:
            raise Closed("proof full byte length/hash mismatch or missing body")
        lines = iter(self.chunks)
        header_line = next(lines, b"")
        expected_header = canonical_json(
            manifest.header.value(manifest.row_count, manifest.row_bytes)
        )
        if header_line != expected_header:
            raise Closed("canonical proof header mismatch")
        rows: list[ProofRow] = []
        row_bytes = 0
        previous = position_key(manifest.header.h)
        for line in lines:
            if len(line) > STREAM_LIMIT or not line.endswith(b"\n"):
                raise Closed("truncated/oversize NDJSON row")
            try:
                value = json.loads(line)
                if (
                    not isinstance(value, list)
                    or len(value) != 3
                    or any(not isinstance(item, str) for item in value)
                    or any(not re.fullmatch(r"[1-9][0-9]*", item) for item in value[:2])
                ):
                    raise Closed("row must use canonical decimal strings")
                row = ProofRow((int(value[0]), int(value[1])), value[2])
            except (ValueError, TypeError, UnicodeError) as error:
                raise Closed("invalid proof row") from error
            if line != row.encode() or row.position <= previous:
                raise Closed("suffix rows must be canonical, strictly sorted and unique")
            previous = row.position
            rows.append(row)
            row_bytes += len(line)
        if len(rows) != manifest.row_count or row_bytes != manifest.row_bytes:
            raise Closed("proof row count/byte count mismatch")
        return tuple(rows)


def check_limits(
    file_bytes: int, existing_bytes: int, free_bytes: int, stream_bytes: int = STREAM_LIMIT
) -> None:
    values = (file_bytes, existing_bytes, free_bytes, stream_bytes)
    if any(type(value) is not int or value < 0 for value in values):
        raise Closed("resource sizes must be nonnegative exact integers")
    if (
        file_bytes > FILE_LIMIT
        or existing_bytes + file_bytes > STORE_LIMIT
        or stream_bytes > STREAM_LIMIT
        or free_bytes - file_bytes < EMERGENCY_FREE
    ):
        raise Closed("proof safety cap/emergency free-space reserve exceeded")


@dataclass(frozen=True)
class ProofStore:
    """Immutable storage namespace outside PG/CP rollback domains; no GC operation."""

    bodies: tuple[Body, ...] = ()
    namespace: str = "model-host-proof-volume"

    @property
    def byte_length(self) -> int:
        return sum(body.manifest.byte_length for body in self.bodies)

    def reopen(self, operation: str) -> Body:
        if self.namespace != "model-host-proof-volume":
            raise Closed("ancestor proof store is inside an unsupported rollback domain")
        operation_path(operation)
        matches = tuple(body for body in self.bodies if body.manifest.header.operation == operation)
        if len(matches) != 1:
            raise Closed("missing or ambiguous ancestor body; hash is not body")
        matches[0].readback()
        return matches[0]

    def capture(
        self,
        header: ProofHeader,
        rows: Iterable[ProofRow],
        actor: Actor,
        *,
        peer_uid: int,
        peer_pid: int,
        free_bytes: int = 4 * EMERGENCY_FREE,
        crash_after: str | None = None,
    ) -> tuple[ProofStore, Body]:
        actor.authorize(header.operation, peer_uid, peer_pid)
        if self.namespace != "model-host-proof-volume":
            raise Closed("proofs must remain outside PGDATA/basebackup/CP PITR")
        existing = tuple(
            item for item in self.bodies if item.manifest.header.operation == header.operation
        )
        reserved_existing = 0 if existing else self.byte_length
        available = EMERGENCY_FREE + FILE_LIMIT if existing else free_bytes
        encoded: list[bytes] = []
        previous = position_key(header.h)
        running_bytes = 0
        for row in rows:
            if row.position <= previous:
                raise Closed("capture suffix must be strictly sorted/unique above H")
            previous = row.position
            line = row.encode()
            running_bytes += len(line)
            check_limits(running_bytes, reserved_existing, available, len(line))
            encoded.append(line)
        row_bytes = sum(map(len, encoded))
        header_bytes = canonical_json(header.value(len(encoded), row_bytes))
        total = len(header_bytes) + row_bytes
        check_limits(total, reserved_existing, available, max(map(len, [header_bytes, *encoded])))
        chunks = (header_bytes, *encoded)
        digest = hashlib.sha256()
        for chunk in chunks:
            digest.update(chunk)
        manifest = Manifest(
            header,
            len(encoded),
            row_bytes,
            total,
            digest.hexdigest(),
            operation_path(header.operation),
        )
        if crash_after is not None:
            if crash_after not in DURABILITY_STEPS:
                raise Closed("unknown crash phase")
            steps = DURABILITY_STEPS[: DURABILITY_STEPS.index(crash_after) + 1]
        else:
            steps = DURABILITY_STEPS
        body = Body(manifest, chunks, steps)
        if existing:
            if len(existing) != 1 or existing[0] != body:
                raise Closed("immutable operation conflict")
            existing[0].readback(header)
            return self, existing[0]
        body.readback(header)
        return replace(self, bodies=(*self.bodies, body)), body

    def copy_all(
        self,
        operations: tuple[str, ...],
        target: ProofStore,
        actor: Actor,
        *,
        peer_uid: int,
        peer_pid: int,
        free_bytes: int = 4 * EMERGENCY_FREE,
        crash_after: str | None = None,
    ) -> ProofStore:
        """Copy complete bodies, then recheck entire inventory before eligibility."""
        if len(set(operations)) != len(operations):
            raise Closed("duplicate ancestry reference")
        actor.authorize(actor.operation, peer_uid, peer_pid)
        result = target
        remaining_free = free_bytes
        for operation in operations:
            source = self.reopen(operation)
            scoped_actor = replace(actor, operation=operation)
            # Actor operation is authorized by caller per exact source operation;
            # the external fixed-peer adapter must attest the whole copy request.
            if actor.operation != operation and actor.operation not in operations:
                raise Closed("copy actor is not bound to requested inventory")
            previous_size = result.byte_length
            result, _ = result.capture(
                source.manifest.header,
                source.readback(),
                scoped_actor,
                peer_uid=peer_uid,
                peer_pid=peer_pid,
                free_bytes=remaining_free,
                crash_after=crash_after,
            )
            remaining_free -= result.byte_length - previous_size
        for operation in operations:
            if result.reopen(operation) != self.reopen(operation):
                raise Closed("ancestry copy readback mismatch")
        return result


def digit_sum(first: int, count: int) -> int:
    if first < 1 or count < 0:
        raise Closed("invalid symbolic decimal range")
    last = first + count - 1
    return sum(
        max(0, min(last, 10**digits - 1) - max(first, 10 ** (digits - 1)) + 1) * digits
        for digits in range(1, len(str(max(first, last))) + 1)
    )


@dataclass(frozen=True)
class SeedEnvelope:
    events: int
    business_keys_excluded: int
    txid_start: int
    seq_start: int
    row_bytes: int
    body_bytes: int
    file_limit: int
    store_limit: int
    stream_limit: int
    emergency_free: int
    disposition: str


def full_seed_envelope(header: ProofHeader) -> SeedEnvelope:
    """Exact event i projection: (H.txid+i+1,H.seq+i+1,UTC6), bottom starts1.

    All 13,824,000 event keys have one event projection row; 4,838,400 business
    keys are deduplication keys, not additional events. Timestamp width is fixed
    (27 bytes), so actual dates within years 1000..9999 do not affect length.
    This is a logical serialization envelope, not measured full-seed hardware.
    """
    count = EVENT_PROJECTION_COUNT
    h_txid, h_seq = position_key(header.h)
    txid_start, seq_start = h_txid + 1, h_seq + 1
    validate_position((txid_start + count - 1, seq_start + count - 1))
    punctuation = len(ProofRow((1, 1), "2026-01-01T00:00:00.000000Z").encode()) - 2
    row_bytes = digit_sum(txid_start, count) + digit_sum(seq_start, count) + punctuation * count
    body_bytes = row_bytes + len(canonical_json(header.value(count, row_bytes)))
    return SeedEnvelope(
        count,
        BUSINESS_KEY_COUNT,
        txid_start,
        seq_start,
        row_bytes,
        body_bytes,
        FILE_LIMIT,
        STORE_LIMIT,
        STREAM_LIMIT,
        EMERGENCY_FREE,
        "CLOSED_FILE_CAP" if body_bytes > FILE_LIMIT else "WITHIN_LOGICAL_CAPS",
    )
