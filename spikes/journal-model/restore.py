"""Finite immutable restore MODEL for ADR-0001 §4a/8/9 and ADR-0008 §14.

TRUST AXIOMS: actual physical fence/drain, local peer identity, WAL image/disk
continuity and complete model snapshot enumeration. Typed receipts constrain those
assumptions; Python does not prove hardware, SQL privileges or live WAL facts.
"""

from __future__ import annotations

import hashlib
from dataclasses import asdict, dataclass, replace
from datetime import datetime, timedelta

from model_types import Closed, Origin, Position, min_position, position_key, validate_position
from proof_store import Actor, Body, Cut, ProofHeader, ProofRow, ProofStore, canonical_json, utc6


@dataclass(frozen=True)
class ProcessingCycle:
    cycle_id: str
    origin: Origin
    previous_h: Position
    next_h: Position
    closed_h: int
    snapshot_rows: tuple[ProofRow, ...]
    processed: tuple[tuple[int, int], ...]
    open_xids: tuple[int, ...] = ()

    def validate(self) -> None:
        if not self.cycle_id or self.next_h is None:
            raise Closed("processed certificate requires exact original cycle")
        validate_position(self.previous_h)
        validate_position(self.next_h)
        if (
            type(self.closed_h) is not int
            or not 1 <= self.closed_h < 1 << 64
            or any(type(xid) is not int or xid < 1 for xid in self.open_xids)
        ):
            raise Closed("invalid original horizon")
        horizon = min(self.open_xids, default=self.closed_h)
        if self.closed_h > horizon or self.next_h[0] >= self.closed_h:
            raise Closed("original cycle crossed an unresolved transaction horizon")
        positions = tuple(row.position for row in self.snapshot_rows)
        if positions != tuple(sorted(set(positions))):
            raise Closed("original processing snapshot is not exact ordered inventory")
        expected = tuple(
            position
            for position in positions
            if position_key(self.previous_h) < position <= self.next_h
        )
        if (
            not expected
            or expected[-1] != self.next_h
            or expected != self.processed
            or position_key(self.next_h) <= position_key(self.previous_h)
        ):
            raise Closed("unproved processed prefix or skipped original row")


@dataclass(frozen=True)
class Highwater:
    origin: Origin
    position: Position
    closed_h: int | None
    cycle: ProcessingCycle | None
    bootstrap_receipt: str | None = None

    def validate(self) -> None:
        validate_position(self.position)
        if self.position is None:
            if (
                self.closed_h is not None
                or self.cycle is not None
                or self.bootstrap_receipt != f"trusted-new-empty:{self.origin.dataset}"
            ):
                raise Closed("bottom requires original proven-new-empty dataset receipt")
        else:
            if self.bootstrap_receipt is not None or self.cycle is None:
                raise Closed("scalar highwater is not a processed-prefix certificate")
            self.cycle.validate()
            if (
                self.origin != self.cycle.origin
                or self.position != self.cycle.next_h
                or self.closed_h != self.cycle.closed_h
            ):
                raise Closed("H is not bound to original processed cycle/origin/horizon")


def processing_cas(highwater: Highwater, cycle: ProcessingCycle) -> Highwater:
    """Same-origin replayed H never regresses when a restored cursor advances below H."""
    highwater.validate()
    cycle.validate()
    if cycle.origin != highwater.origin:
        raise Closed("cross-origin processing requires a verified ancestry transition")
    if position_key(cycle.next_h) <= position_key(highwater.position):
        return highwater
    if cycle.previous_h != highwater.position:
        raise Closed("advancing H cannot skip previous certified prefix")
    return Highwater(cycle.origin, cycle.next_h, cycle.closed_h, cycle)


@dataclass(frozen=True)
class Partition:
    name: str
    lower: str
    upper: str
    rows: tuple[ProofRow, ...]

    def validate(self) -> None:
        if not self.name or utc6(self.lower) >= utc6(self.upper):
            raise Closed("invalid attached partition")
        if any(not self.lower <= row.accepted_at < self.upper for row in self.rows):
            raise Closed("row does not belong to declared attached partition bounds")

    @property
    def catalog_entry(self) -> tuple[str, str, str]:
        return self.name, self.lower, self.upper


@dataclass(frozen=True)
class Snapshot:
    origin: Origin
    highwater: Highwater
    partitions: tuple[Partition, ...]
    start_cut: Cut
    end_cut: Cut
    start_catalog: tuple[tuple[str, str, str], ...]
    end_catalog: tuple[tuple[str, str, str], ...]
    pending_detach: tuple[str, ...] = ()
    active_sessions: tuple[str, ...] = ()
    open_xids: tuple[int, ...] = ()
    cleanup_history: tuple[ProofRow, ...] = ()

    @property
    def catalog(self) -> tuple[tuple[str, str, str], ...]:
        return tuple(partition.catalog_entry for partition in self.partitions)

    def rows(self) -> tuple[ProofRow, ...]:
        for partition in self.partitions:
            partition.validate()
        result = tuple(
            sorted(
                (row for partition in self.partitions for row in partition.rows),
                key=lambda row: row.position,
            )
        )
        if len({row.position for row in result}) != len(result):
            raise Closed("duplicate journal position across full attached inventory")
        return result


@dataclass(frozen=True)
class PhysicalReceipt:
    operation: str
    parent: Origin
    child: Origin
    assignment: str
    slot: str
    incarnation: str
    post_cut: Cut
    parent_timeline: int
    next_xid: int
    actor: Actor
    peer_uid: int
    peer_pid: int
    phases: tuple[str, ...]
    continuity: str

    @property
    def digest(self) -> str:
        return hashlib.sha256(canonical_json(asdict(self))).hexdigest()

    def validate(self) -> None:
        self.actor.authorize(self.operation, self.peer_uid, self.peer_pid)
        if (
            self.parent.dataset != self.child.dataset
            or self.child.epoch != self.parent.epoch + 1
            or self.child.activation == self.parent.activation
            or self.slot not in ("slot-a", "slot-b")
            or not self.incarnation
            or not self.assignment
            or self.parent_timeline >= self.post_cut.timeline
            or self.parent_timeline < 1
            or type(self.next_xid) is not int
            or not 1 <= self.next_xid < 1 << 64
            or self.continuity != f"physical-volume:{self.slot}:{self.incarnation}"
        ):
            raise Closed("physical lineage/identity/frontier continuity mismatch")
        if self.phases != (
            "consuming_fsynced",
            "writer_fenced",
            "pools_drained",
            "promoted",
            "recovery_complete",
            "writers_closed",
            "ddl_closed",
        ):
            raise Closed("capture requires actual post-promotion closed-writer receipt")


@dataclass(frozen=True)
class ExposureEvidence:
    """Separate exhaustive exposure gate, never a membership-prefix certificate.

    The input rows are the complete edge exposure interval supplied by the trusted
    fixed producer. Missing enumeration/continuity is represented by absence.
    """

    source: Origin
    target: Origin
    from_position: Position
    through_position: Position
    source_cut: Cut
    rows: tuple[ProofRow, ...]
    row_count: int
    minimum_accepted_at: str | None
    previous_floor: str | None
    continuity: str
    post_cut: Cut
    retained_rows: tuple[ProofRow, ...]

    def validate(self, parent: Origin, child: Origin) -> None:
        if (
            self.source != parent
            or self.target != child
            or self.source_cut.system_identifier != self.post_cut.system_identifier
            or self.source_cut.timeline >= self.post_cut.timeline
        ):
            raise Closed("exposure proof wrong edge/scope")
        validate_position(self.from_position)
        validate_position(self.through_position)
        if (
            self.continuity != f"exhaustive:{parent.activation}:{child.activation}"
            or self.row_count != len(self.rows)
            or position_key(self.from_position) > position_key(self.through_position)
        ):
            raise Closed("exposure interval/continuity not exhaustively proved")
        positions = tuple(row.position for row in self.rows)
        if positions != tuple(sorted(set(positions))):
            raise Closed("exposure rows not exact ordered inventory")
        if any(
            not position_key(self.from_position) < position <= position_key(self.through_position)
            for position in positions
        ):
            raise Closed("exposure row outside exact bound")
        actual_min = min((row.accepted_at for row in self.rows), default=None)
        if any(row not in self.rows for row in self.retained_rows):
            raise Closed("exposure enumeration omitted an actual retained postimage row")
        if self.minimum_accepted_at != actual_min:
            raise Closed("exposure minimum/count mismatch")
        if self.previous_floor is not None:
            utc6(self.previous_floor)
            if actual_min is not None and actual_min < self.previous_floor:
                raise Closed("sticky exposure poisoned by row below previous floor")


@dataclass(frozen=True)
class FrozenCut:
    operation: str
    parent: Origin
    child: Origin
    highwater: Highwater
    body: Body
    physical: PhysicalReceipt
    ancestor_operations: tuple[str, ...]
    exposure: ExposureEvidence | None = None

    @property
    def suffix(self) -> tuple[ProofRow, ...]:
        return self.body.readback()

    @property
    def restore_floor(self) -> Position:
        return self.suffix[-1].position if self.suffix else self.highwater.position

    def verify(self, store: ProofStore) -> None:
        self.highwater.validate()
        self.physical.validate()
        if (
            self.physical.parent != self.parent
            or self.physical.child != self.child
            or self.operation != self.physical.operation
            or store.reopen(self.operation) != self.body
        ):
            raise Closed("frozen cut/physical/body binding mismatch")
        header = self.body.manifest.header
        if (
            header.operation != self.operation
            or header.origin != self.highwater.origin
            or header.h != self.highwater.position
            or header.closed_h != self.highwater.closed_h
            or header.cut != self.physical.post_cut
            or header.parent_origin != self.parent
            or header.physical_receipt_sha256 != self.physical.digest
        ):
            raise Closed("frozen highwater/header/cut mismatch")
        frontier = max(
            (row.position[0] for row in self.suffix),
            default=position_key(self.highwater.position)[0],
        )
        frontier = max(frontier, position_key(self.highwater.position)[0])
        if self.physical.next_xid <= frontier:
            raise Closed("child next-xid must exceed H and every frozen survivor")
        for operation in self.ancestor_operations:
            store.reopen(operation)
        if self.exposure is not None:
            self.exposure.validate(self.parent, self.child)
            if (
                self.exposure.post_cut != self.physical.post_cut
                or self.exposure.source_cut.timeline != self.physical.parent_timeline
                or self.exposure.retained_rows != self.suffix
                or self.exposure.from_position != self.highwater.position
                or position_key(self.exposure.through_position) < position_key(self.restore_floor)
            ):
                raise Closed("exposure is not bound to exact frozen retained postimage/cut/H")


def verify_chain(
    chain: tuple[FrozenCut, ...],
    store: ProofStore,
    start: Origin,
    end: Origin,
    *,
    exposure: bool = False,
) -> None:
    if start == end and not chain:
        return
    current = start
    operations: tuple[str, ...] = ()
    for edge in chain:
        edge.verify(store)
        if edge.parent != current or edge.ancestor_operations != operations:
            raise Closed("missing/skipped/sibling or reordered immutable ancestry")
        if edge.child.dataset != start.dataset:
            raise Closed("foreign dataset ancestry")
        if exposure:
            if edge.exposure is None:
                raise Closed("every fork edge requires independent exhaustive exposure evidence")
            edge.exposure.validate(edge.parent, edge.child)
        operations = (*operations, edge.operation)
        current = edge.child
    if current != end:
        raise Closed("unproved final provenance")


def freeze(
    snapshot: Snapshot,
    physical: PhysicalReceipt,
    prior_chain: tuple[FrozenCut, ...],
    store: ProofStore,
    exposure: ExposureEvidence | None = None,
) -> tuple[FrozenCut, ProofStore]:
    """Scan ALL attached rows after promotion; no time pruning or complete=True shortcut."""
    physical.validate()
    snapshot.highwater.validate()
    if snapshot.origin != physical.parent:
        raise Closed("post-promotion image is not expected parent lineage")
    if (
        snapshot.start_cut != snapshot.end_cut
        or snapshot.start_cut != physical.post_cut
        or snapshot.catalog != snapshot.start_catalog
        or snapshot.catalog != snapshot.end_catalog
        or snapshot.pending_detach
        or snapshot.active_sessions
        or snapshot.open_xids
    ):
        raise Closed("post snapshot/cut/catalog is changing, unquiesced or incomplete")
    highwater_origin = snapshot.highwater.origin
    start = prior_chain[0].parent if prior_chain else snapshot.origin
    verify_chain(prior_chain, store, start, snapshot.origin)
    known_origins = (start, *(edge.child for edge in prior_chain))
    if highwater_origin not in known_origins:
        raise Closed("processed H origin has no immutable path to postimage")
    if prior_chain:
        previous_h = prior_chain[-1].highwater
        if position_key(snapshot.highwater.position) < position_key(previous_h.position):
            raise Closed("inherited monotone H regressed")
        if snapshot.highwater.position == previous_h.position and snapshot.highwater != previous_h:
            raise Closed("same H cannot be relabeled as a new processed origin")
    if exposure is not None:
        exposure.validate(physical.parent, physical.child)
    if any(
        row.position > position_key(snapshot.highwater.position) for row in snapshot.cleanup_history
    ):
        raise Closed("retention/purge removed an uncertified >H suffix row")
    all_rows = snapshot.rows()
    suffix = tuple(
        row for row in all_rows if row.position > position_key(snapshot.highwater.position)
    )
    header = ProofHeader(
        physical.operation,
        highwater_origin,
        snapshot.highwater.position,
        snapshot.highwater.closed_h,
        physical.post_cut,
        snapshot.catalog,
        snapshot.origin,
        physical.digest,
    )
    updated_store, body = store.capture(
        header, suffix, physical.actor, peer_uid=physical.peer_uid, peer_pid=physical.peer_pid
    )
    frozen = FrozenCut(
        physical.operation,
        physical.parent,
        physical.child,
        snapshot.highwater,
        body,
        physical,
        tuple(edge.operation for edge in prior_chain),
        exposure,
    )
    frozen.verify(updated_store)
    return frozen, updated_store


@dataclass(frozen=True)
class ConsumerPosition:
    consumer: str
    origin: Origin
    position: Position
    accepted_at: str | None = None

    def __post_init__(self) -> None:
        validate_position(self.position)
        if self.consumer not in ("clickhouse", "ledger", "worker", "sampler", "ledger_history"):
            raise Closed("unknown position consumer")
        if self.accepted_at is not None:
            utc6(self.accepted_at)
        if self.position is None and self.accepted_at is not None:
            raise Closed("bottom cannot have accepted_at")


@dataclass(frozen=True)
class RebaseReceipt:
    operation: str
    consumer: str
    source_origin: Origin
    source_position: Position
    target_origin: Origin
    target_position: Position
    body_sha256: str
    path: tuple[str, ...]
    digest: str


def rebase_position(
    source: ConsumerPosition, edge: FrozenCut, store: ProofStore
) -> tuple[ConsumerPosition, RebaseReceipt]:
    edge.verify(store)
    # Provenance deliberately precedes every tuple comparison, including equal numerics/bottom.
    if source.origin != edge.parent:
        raise Closed("consumer origin is foreign/sibling/unbound before tuple comparison")
    if edge.exposure is None:
        raise Closed("unproved edge exposure; preserve raw and usage")
    edge.exposure.validate(edge.parent, edge.child)
    source_key = position_key(source.position)
    h = edge.highwater.position
    if source_key > position_key(h) and source_key > position_key(edge.exposure.through_position):
        raise Closed("consumer position exceeds independently observed exposure interval")
    if source_key <= position_key(h):
        result = source.position
    else:
        candidates = (h, *(row.position for row in edge.suffix if row.position <= source_key))
        result = max(candidates, key=position_key)
    row_time = next((row.accepted_at for row in edge.suffix if row.position == result), None)
    accepted_at = source.accepted_at if result == source.position else row_time
    target = ConsumerPosition(source.consumer, edge.child, result, accepted_at)
    payload = [
        edge.operation,
        source.consumer,
        vars(source.origin),
        source.position,
        vars(edge.child),
        result,
        edge.body.manifest.sha256,
        edge.ancestor_operations,
    ]
    digest = hashlib.sha256(canonical_json(payload)).hexdigest()
    receipt = RebaseReceipt(
        edge.operation,
        source.consumer,
        source.origin,
        source.position,
        edge.child,
        result,
        edge.body.manifest.sha256,
        (*edge.ancestor_operations, edge.operation),
        digest,
    )
    return target, receipt


def rebase_chain(
    source: ConsumerPosition, chain: tuple[FrozenCut, ...], store: ProofStore
) -> tuple[ConsumerPosition, tuple[RebaseReceipt, ...]]:
    if not chain:
        raise Closed("rebase requires exact immutable fork path")
    verify_chain(chain, store, chain[0].parent, chain[-1].child, exposure=True)
    origins = (chain[0].parent, *(edge.child for edge in chain))
    if source.origin not in origins[:-1]:
        raise Closed("consumer has no proven origin in immutable chain")
    current = source
    receipts: tuple[RebaseReceipt, ...] = ()
    for edge in chain[origins.index(source.origin) :]:
        current, receipt = rebase_position(current, edge, store)
        receipts = (*receipts, receipt)
    return current, receipts


@dataclass(frozen=True)
class RebasedConsumers:
    clickhouse: ConsumerPosition
    ledger: ConsumerPosition
    worker: ConsumerPosition
    ledger_usage: tuple[tuple[str, int], ...]
    receipts: tuple[RebaseReceipt, ...]


def rebase_consumers(
    clickhouse: ConsumerPosition,
    ledger: ConsumerPosition,
    usage: tuple[tuple[str, int], ...],
    chain: tuple[FrozenCut, ...],
    store: ProofStore,
) -> RebasedConsumers:
    if clickhouse.consumer != "clickhouse" or ledger.consumer != "ledger":
        raise Closed("consumer identities cannot be swapped")
    ch_target, ch_receipts = rebase_chain(clickhouse, chain, store)
    ledger_target, ledger_receipts = rebase_chain(ledger, chain, store)
    worker = ConsumerPosition(
        "worker", chain[-1].child, min_position(ch_target.position, ledger_target.position)
    )
    return RebasedConsumers(
        ch_target, ledger_target, worker, usage, (*ch_receipts, *ledger_receipts)
    )


def classify_raw(
    raw: ProofRow, origin: Origin, chain: tuple[FrozenCut, ...], store: ProofStore
) -> str:
    """Only exact >H membership loss; retention/unknown never authorizes raw deletion."""
    if not chain:
        raise Closed("raw classification requires immutable ancestry path")
    verify_chain(chain, store, origin, chain[-1].child, exposure=True)
    for edge in chain:
        if raw.position <= position_key(edge.highwater.position):
            return "PRESERVE_CERTIFIED_PREFIX"
        matching = tuple(row for row in edge.suffix if row.position == raw.position)
        if not matching:
            if edge.exposure is None or raw not in edge.exposure.rows:
                raise Closed("lost raw has no exact source-row exposure observation")
            return "LOST_EXACT_MEMBERSHIP"
        if matching != (raw,):
            raise Closed("raw accepted_at/exact row identity differs from frozen source")
    return "PRESERVE_SURVIVOR"


@dataclass(frozen=True)
class CleanupRequest:
    active: Origin
    row: ProofRow
    partition_closed_at: str
    now: str
    journal: ConsumerPosition
    aged_ledger: ConsumerPosition
    sampler: ConsumerPosition
    highwater: Highwater
    chain: tuple[FrozenCut, ...]
    paused: bool = False
    break_glass: bool = False
    ledger_history_at: str | None = None


def cleanup_allowed(request: CleanupRequest, store: ProofStore) -> bool:
    request.highwater.validate()
    verify_chain(request.chain, store, request.highwater.origin, request.active)
    positions = (request.journal, request.aged_ledger, request.sampler)
    if any(position.origin != request.active for position in positions):
        raise Closed("cleanup cursor provenance must be current before minimum")
    if tuple(position.consumer for position in positions) != (
        "worker",
        "ledger_history",
        "sampler",
    ):
        raise Closed("cleanup requires all three independently typed current cursors")
    now = datetime.strptime(utc6(request.now), "%Y-%m-%dT%H:%M:%S.%fZ")
    closed = datetime.strptime(utc6(request.partition_closed_at), "%Y-%m-%dT%H:%M:%S.%fZ")
    if request.ledger_history_at is None:
        return False
    history = datetime.strptime(utc6(request.ledger_history_at), "%Y-%m-%dT%H:%M:%S.%fZ")
    if (
        request.paused
        or now - closed < timedelta(minutes=5)
        or now - history < timedelta(minutes=15)
    ):
        return False
    boundary = min_position(
        *(position.position for position in positions), request.highwater.position
    )
    return request.row.position <= position_key(boundary)


def fixture_cut(
    *,
    suffix: tuple[int, ...] = (110,),
    h: int | None = 90,
    next_xid: int = 120,
    origin: Origin | None = None,
    prior_chain: tuple[FrozenCut, ...] = (),
    store: ProofStore | None = None,
    operation_number: int = 1,
    with_exposure: bool = True,
) -> tuple[FrozenCut, ProofStore]:
    """Directed finite scenario factory used by runner; receipts are actual model outputs."""
    parent = origin or Origin("dataset", "activation-1", 1)
    child = Origin(parent.dataset, f"activation-{parent.epoch + 1}", parent.epoch + 1)
    operation = f"00000000-0000-0000-0000-{operation_number:012d}"
    timestamp = "2026-11-13T00:10:00.000000Z"
    if prior_chain:
        highwater = prior_chain[-1].highwater
    elif h is None:
        highwater = Highwater(parent, None, None, None, f"trusted-new-empty:{parent.dataset}")
    else:
        row = ProofRow((h, h), timestamp)
        cycle = ProcessingCycle(
            "original-processed-cycle", parent, None, (h, h), h + 1, (row,), ((h, h),)
        )
        highwater = Highwater(parent, (h, h), h + 1, cycle)
    rows = tuple(ProofRow((value, value), timestamp) for value in suffix)
    partition = Partition(
        "events_00", "2026-11-13T00:00:00.000000Z", "2026-11-13T01:00:00.000000Z", rows
    )
    catalog = (partition.catalog_entry,)
    cut = Cut("12345", parent.epoch + 1, 1000 + parent.epoch, 1000)
    snapshot = Snapshot(parent, highwater, (partition,), cut, cut, catalog, catalog)
    actor = Actor("journal-local-actor", 1001, 2001, operation, "restore-proof")
    physical = PhysicalReceipt(
        operation,
        parent,
        child,
        f"assignment-{parent.epoch}",
        "slot-b",
        f"incarnation-{parent.epoch}",
        cut,
        parent.epoch,
        next_xid,
        actor,
        1001,
        2001,
        (
            "consuming_fsynced",
            "writer_fenced",
            "pools_drained",
            "promoted",
            "recovery_complete",
            "writers_closed",
            "ddl_closed",
        ),
        f"physical-volume:slot-b:incarnation-{parent.epoch}",
    )
    exposure = None
    if with_exposure:
        source_positions = sorted(
            set(suffix)
            | {value for value in (100, 105, 150) if value > position_key(highwater.position)[0]}
        )
        source_rows = tuple(ProofRow((value, value), timestamp) for value in source_positions)
        through = max(
            (row.position for row in source_rows), default=highwater.position, key=position_key
        )
        exposure = ExposureEvidence(
            parent,
            child,
            highwater.position,
            through,
            Cut("12345", parent.epoch, 1000 + parent.epoch, 1000),
            source_rows,
            len(source_rows),
            min((row.accepted_at for row in source_rows), default=None),
            None,
            f"exhaustive:{parent.activation}:{child.activation}",
            cut,
            rows,
        )
    return freeze(snapshot, physical, prior_chain, store or ProofStore(), exposure)


def directed_cases() -> tuple[tuple[str, object], ...]:
    cut, store = fixture_cut()
    origin = cut.parent
    floors = tuple(
        rebase_position(ConsumerPosition("ledger", origin, (value, value)), cut, store)[0].position
        for value in (80, 105, 150)
    )
    seed_bottom, _ = fixture_cut(suffix=(), h=None)
    return (
        ("p80/p105/p150", floors),
        ("bottom", seed_bottom.highwater.position),
        ("proof_rows", cut.body.manifest.row_count),
        ("physical_axioms", "fence/WAL/disk/peer identity are modeled, not runtime proof"),
    )
