"""Pure state model of the existing H writer, not SQL or clock attestation.

Times are integer UTC seconds. Inventory completeness, snapshot/horizon acquisition
and clock/deadline continuity are explicit external axioms, never inferred from MAX.
"""

from dataclasses import asdict, dataclass, replace
from hashlib import sha256
import json

from model_types import Closed, Origin, Position, position_key, validate_position


def digest(value: object) -> str:
    return sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":"), default=str).encode()
    ).hexdigest()


@dataclass(frozen=True)
class Event:
    position: tuple[int, int]
    accepted_at: int

    def __post_init__(self) -> None:
        validate_position(self.position)
        if type(self.accepted_at) is not int:
            raise Closed("accepted_at must be actual UTC seconds")


@dataclass(frozen=True)
class ExposureState:
    origin: Origin
    cursor: Position = None
    highwater: Position = None
    covered_cut: Position = None
    floor: int | None = None
    state: str = "unknown"
    continuity: str = ""
    cycle_id: str = ""
    input_digest: str = ""
    accounted_rows: int = 0
    processed_until: int | None = None


@dataclass(frozen=True)
class ContinuityReceipt:
    origin: Origin
    identity: str
    acquisition: str


@dataclass(frozen=True)
class SnapshotObservation:
    """Entire trusted RR observation, including rows missed by processing filters.

    The model derives coverage from this separate inventory. Actual RR snapshot
    acquisition and physical retention completeness are external AXIOMS.
    """

    operation: str
    origin: Origin
    from_cut: Position
    to_cut: Position
    inventory: tuple[Event, ...]
    continuity: ContinuityReceipt
    outcome: str = "observed"


@dataclass(frozen=True)
class TimeObservation:
    begin_seconds: int
    transaction_seconds: int
    clock_skew_seconds: int
    producer: str = "normal-worker"

    def supports_ordinary(self) -> bool:
        return (
            self.producer == "normal-worker"
            and 0 <= self.begin_seconds <= 2
            and 0 <= self.transaction_seconds <= 8
            and 0 <= self.clock_skew_seconds <= 1
        )


@dataclass(frozen=True)
class CycleInput:
    cycle_id: str
    origin: Origin
    expected_cursor: Position
    target: Position
    rows: tuple[Event, ...]
    snapshot: SnapshotObservation
    snapshot_next_xid: int
    open_xids: tuple[int, ...]
    anchor_t: int
    anchor_x: int
    time_observation: TimeObservation | None = None
    mode: str = "advancing"


@dataclass(frozen=True)
class NormalReceipt:
    cycle_id: str
    origin: Origin
    cut: Position
    observed_h: int
    anchor_t: int
    anchor_x: int
    processed_until: int | None
    state: str
    floor: int | None
    continuity: str
    exposure_digest: str
    row_count: int
    minimum: int | None


def trusted_new_dataset(
    origin: Origin, *, proven_new_empty: bool, receipt: str
) -> ExposureState:
    if not proven_new_empty or not receipt or origin.epoch != 1:
        raise Closed("known_clear requires trusted proven-new-dataset initialization")
    return ExposureState(origin, state="known_clear", continuity=receipt)


def _receipt(
    state: ExposureState,
    cycle: CycleInput,
    horizon: int,
    count: int,
    minimum: int | None,
) -> NormalReceipt:
    binding = (
        state.origin,
        state.covered_cut,
        state.floor,
        state.state,
        state.continuity,
        state.cycle_id,
    )
    return NormalReceipt(
        state.cycle_id,
        state.origin,
        state.cursor,
        horizon,
        cycle.anchor_t,
        cycle.anchor_x,
        state.processed_until,
        state.state,
        state.floor,
        state.continuity,
        digest(binding),
        count,
        minimum,
    )


def normal_cycle(
    state: ExposureState, cycle: CycleInput
) -> tuple[ExposureState, NormalReceipt]:
    """Atomic cursor/H/exposure/counter transition with a mandatory typed receipt."""
    if not isinstance(cycle, CycleInput) or not cycle.cycle_id:
        raise Closed("required closed exposure receipt")
    validate_position(cycle.target)
    if cycle.origin != state.origin:
        raise Closed("foreign exposure origin")
    input_hash = digest(asdict(cycle))
    horizon = min((*cycle.open_xids, cycle.snapshot_next_xid))
    if (
        any(
            type(value) is not int or not 1 <= value < 1 << 64
            for value in (*cycle.open_xids, cycle.snapshot_next_xid, cycle.anchor_x)
        )
        or type(cycle.anchor_t) is not int
        or min(horizon, cycle.anchor_x) < 1
    ):
        raise Closed("invalid snapshot horizon")
    if cycle.cycle_id == state.cycle_id:
        if input_hash != state.input_digest:
            raise Closed("conflicting cycle retry")
        selected = tuple(
            row
            for row in cycle.rows
            if position_key(row.position) > position_key(cycle.expected_cursor)
        )
        return state, _receipt(
            state,
            cycle,
            horizon,
            len(selected),
            min((row.accepted_at for row in selected), default=None),
        )
    if state.cursor != cycle.expected_cursor:
        raise Closed("cursor CAS mismatch")
    if cycle.mode not in {"advancing", "empty", "already_covered", "unavailable"}:
        raise Closed("unknown exposure mode")
    snapshot = cycle.snapshot
    inventory = snapshot.inventory
    if tuple(sorted(inventory, key=lambda row: row.position)) != inventory:
        raise Closed("inventory must be ordered")
    if len({row.position for row in inventory}) != len(inventory):
        raise Closed("duplicate inventory position")
    selected = tuple(
        row
        for row in inventory
        if position_key(state.covered_cut)
        < position_key(row.position)
        <= position_key(cycle.target)
    )
    complete = (
        snapshot.operation == cycle.cycle_id
        and snapshot.origin == state.origin
        and snapshot.from_cut == state.covered_cut
        and snapshot.to_cut == cycle.target
        and snapshot.outcome == "observed"
        and snapshot.continuity.origin == state.origin
        and snapshot.continuity.identity == state.continuity
        and bool(snapshot.continuity.acquisition)
        and bool(state.continuity)
        and cycle.rows == selected
        and cycle.mode != "unavailable"
    )
    if not complete:
        unavailable = replace(
            state, state="unknown", cycle_id=cycle.cycle_id, input_digest=input_hash
        )
        return unavailable, _receipt(unavailable, cycle, horizon, 0, None)
    if cycle.mode == "already_covered":
        if cycle.rows or position_key(cycle.target) > position_key(state.covered_cut):
            raise Closed("already covered requires same-branch covered position")
        replay = replace(
            state, cursor=cycle.target, cycle_id=cycle.cycle_id, input_digest=input_hash
        )
        return replay, _receipt(replay, cycle, horizon, 0, None)
    if position_key(cycle.target) < position_key(state.covered_cut):
        raise Closed("rewind requires explicit already-covered evidence")
    if cycle.target is not None and cycle.target[0] >= horizon:
        raise Closed("cannot process unresolved xid at or beyond horizon")
    if cycle.mode == "empty" and (cycle.rows or cycle.target != state.covered_cut):
        raise Closed("empty proof must be at covered cut")
    if cycle.mode == "advancing" and (
        not selected or selected[-1].position != cycle.target
    ):
        raise Closed("advancing endpoint not covered by actual rows")
    minimum = min((row.accepted_at for row in selected), default=None)
    wire = (
        1,
        cycle.mode,
        cycle.origin,
        state.covered_cut,
        cycle.target,
        len(selected),
        minimum,
        horizon,
        state.floor,
        cycle.cycle_id,
    )
    if len(json.dumps(wire, default=str).encode()) > 4096:
        raise Closed("closed mandatory exposure receipt exceeds 4096 bytes")
    negative = state.state
    if minimum is not None and state.floor is not None and minimum < state.floor:
        negative = "poisoned" if negative != "unknown" else "unknown"
    qualified = (
        cycle.time_observation is not None
        and cycle.time_observation.supports_ordinary()
        and horizon >= cycle.anchor_x
    )
    new_p = cycle.anchor_t - 31 if qualified else state.processed_until
    floor = (
        max(value for value in (state.floor, new_p) if value is not None)
        if (state.floor is not None or new_p is not None)
        else None
    )
    committed = replace(
        state,
        cursor=cycle.target,
        highwater=max((state.highwater, cycle.target), key=position_key),
        covered_cut=cycle.target,
        state=negative,
        floor=floor,
        processed_until=new_p,
        cycle_id=cycle.cycle_id,
        input_digest=input_hash,
        accounted_rows=state.accounted_rows + len(selected),
    )
    return committed, _receipt(committed, cycle, horizon, len(selected), minimum)


def validate_receipt(state: ExposureState, receipt: NormalReceipt) -> None:
    expected = digest(
        (
            state.origin,
            state.covered_cut,
            state.floor,
            state.state,
            state.continuity,
            state.cycle_id,
        )
    )
    if (
        receipt.origin != state.origin
        or receipt.cut != state.cursor
        or state.cursor != state.covered_cut
        or receipt.cycle_id != state.cycle_id
        or receipt.state != state.state
        or receipt.floor != state.floor
        or receipt.continuity != state.continuity
        or receipt.exposure_digest != expected
    ):
        raise Closed("stale or mismatched normal exposure receipt")


@dataclass(frozen=True)
class ExposureEdge:
    operation: str
    parent: Origin
    child: Origin
    source_inventory: tuple[Event, ...]
    surviving_inventory: tuple[Event, ...]
    source_acquisition: str
    surviving_acquisition: str

    @property
    def body_digest(self) -> str:
        return digest(asdict(self))


@dataclass(frozen=True)
class RecoveryReceipt:
    operation: str
    origin: Origin
    cut: Position
    state: ExposureState
    snapshot: SnapshotObservation
    edges: tuple[ExposureEdge, ...] = ()

    @property
    def body_hash(self) -> str:
        return digest(asdict(self))


def recovery_clear(receipt: RecoveryReceipt) -> bool:
    """No CP snapshot, seed or healthy descendant clears a surviving negative."""
    state, snapshot = receipt.state, receipt.snapshot
    if (
        state.state != "known_clear"
        or not state.continuity
        or snapshot.outcome != "observed"
        or snapshot.operation != receipt.operation
        or snapshot.origin != receipt.origin
        or snapshot.from_cut != state.covered_cut
        or snapshot.to_cut != receipt.cut
        or snapshot.continuity.identity != state.continuity
        or snapshot.continuity.origin != receipt.origin
        or not snapshot.continuity.acquisition
    ):
        return False
    current = state.origin
    for edge in receipt.edges:
        if (
            edge.parent != current
            or edge.parent.dataset != edge.child.dataset
            or edge.child.epoch != edge.parent.epoch + 1
            or edge.source_inventory != edge.surviving_inventory
            or not edge.operation
            or not edge.source_acquisition
            or not edge.surviving_acquisition
        ):
            return False
        current = edge.child
    if (
        current != receipt.origin
        or not receipt.operation
        or position_key(receipt.cut) < position_key(state.covered_cut)
    ):
        return False
    suffix = tuple(
        row
        for row in snapshot.inventory
        if position_key(state.covered_cut)
        < position_key(row.position)
        <= position_key(receipt.cut)
    )
    if (
        snapshot.inventory != suffix
        or tuple(sorted(suffix, key=lambda row: row.position)) != suffix
        or len({row.position for row in suffix}) != len(suffix)
    ):
        return False
    if receipt.cut != state.covered_cut and (
        not suffix or suffix[-1].position != receipt.cut
    ):
        return False
    return all(state.floor is None or row.accepted_at >= state.floor for row in suffix)
