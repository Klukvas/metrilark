"""Lossless checkpoint projection model, not ClickHouse RowBinary runtime proof."""

from dataclasses import dataclass, replace
from io import BytesIO
import struct

from model_types import Closed, Origin, Position, validate_position


@dataclass(frozen=True)
class Checkpoint:
    stream: str
    written_at: int
    origin: Origin
    tag: str
    position: Position
    accepted_at: int | None
    processed_until: int
    registry_seq: int

    def __post_init__(self) -> None:
        validate_position(self.position)
        if not self.stream or type(self.written_at) is not int:
            raise Closed("nonnull checkpoint ordering fields required")
        if self.tag == "bootstrap_bottom":
            valid = self.position is None and self.accepted_at is None
        elif self.tag == "known":
            valid = self.position is not None and type(self.accepted_at) is int
        elif self.tag == "restored_missing":
            valid = self.position is not None and self.accepted_at is None
        else:
            valid = False
        if (
            not valid
            or type(self.processed_until) is not int
            or type(self.registry_seq) is not int
            or self.registry_seq < 0
        ):
            raise Closed("checkpoint tag/NULL/watermark invariant")


def _text(value: str) -> bytes:
    encoded = value.encode()
    if len(encoded) > 65535:
        raise Closed("checkpoint string too long")
    return struct.pack("<H", len(encoded)) + encoded


def encode(checkpoint: Checkpoint) -> bytes:
    """Explicit nullable paired projection, with nonnullable provenance/watermarks."""
    tag = {"bootstrap_bottom": 0, "known": 1, "restored_missing": 2}[checkpoint.tag]
    data = b"JCP1" + _text(checkpoint.stream) + _text(checkpoint.origin.dataset)
    data += _text(checkpoint.origin.activation)
    data += struct.pack("<IqB", checkpoint.origin.epoch, checkpoint.written_at, tag)
    for value in checkpoint.position or (None, None):
        data += b"\x01" if value is None else b"\x00" + struct.pack("<Q", value)
    data += (
        b"\x01"
        if checkpoint.accepted_at is None
        else b"\x00" + struct.pack("<q", checkpoint.accepted_at)
    )
    return data + struct.pack(
        "<qQ", checkpoint.processed_until, checkpoint.registry_seq
    )


def decode(data: bytes, expected_origin: Origin) -> Checkpoint:
    source = BytesIO(data)

    def read(size: int) -> bytes:
        result = source.read(size)
        if len(result) != size:
            raise Closed("truncated checkpoint")
        return result

    def text() -> str:
        return read(struct.unpack("<H", read(2))[0]).decode()

    def nullable(code: str) -> int | None:
        marker = read(1)
        if marker not in {b"\x00", b"\x01"}:
            raise Closed("invalid nullable marker")
        return None if marker == b"\x01" else struct.unpack(code, read(8))[0]

    try:
        if read(4) != b"JCP1":
            raise Closed("unknown checkpoint codec")
        stream, dataset, activation = text(), text(), text()
        epoch, written_at, tag = struct.unpack("<IqB", read(13))
        origin = Origin(dataset, activation, epoch)
        if origin != expected_origin:
            raise Closed("foreign checkpoint origin")
        txid, seq, accepted = nullable("<Q"), nullable("<Q"), nullable("<q")
        if (txid is None) != (seq is None):
            raise Closed("paired nullable position required")
        position = None
        if txid is not None:
            assert seq is not None
            position = (txid, seq)
        processed, registry = struct.unpack("<qQ", read(16))
        if source.read(1):
            raise Closed("trailing checkpoint fields")
        tags = {0: "bootstrap_bottom", 1: "known", 2: "restored_missing"}
        if tag not in tags:
            raise Closed("unknown checkpoint tag")
        return Checkpoint(
            stream,
            written_at,
            origin,
            tags[tag],
            position,
            accepted,
            processed,
            registry,
        )
    except (UnicodeError, struct.error) as error:
        raise Closed("malformed checkpoint binary") from error


@dataclass(frozen=True)
class CheckpointStore:
    current: Checkpoint
    inserted: tuple[bytes, ...] = ()
    trace: tuple[str, ...] = ()


def checkpoint_then_cas(
    store: CheckpointStore,
    expected: Position,
    next_checkpoint: Checkpoint,
    *,
    crash: str = ""
) -> CheckpointStore:
    if store.current.origin != next_checkpoint.origin:
        raise Closed("checkpoint provenance mismatch")
    inserted = replace(
        store,
        inserted=(*store.inserted, encode(next_checkpoint)),
        trace=(*store.trace, "checkpoint_insert"),
    )
    if crash == "after_insert":
        return inserted
    if store.current.position != expected:
        return replace(inserted, trace=(*inserted.trace, "cas_rejected"))
    return replace(inserted, current=next_checkpoint, trace=(*inserted.trace, "pg_cas"))


def lower_predicates(checkpoint: Checkpoint) -> tuple[bool, bool]:
    """Known restored missing time keeps tuple bound, omits time pruning only."""
    return checkpoint.position is not None, checkpoint.accepted_at is not None
