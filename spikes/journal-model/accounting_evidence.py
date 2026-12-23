"""Immutable dimensioned evidence, arithmetic and source snapshots for accounting.

Trusted snapshot acquisition remains an explicit external axiom; coverage, scope,
interval adjacency, body hashes and the source/CP distinction are checked here.
"""
from dataclasses import asdict, dataclass
from hashlib import sha256
import json

from model_types import Closed, INT64_MAX, Origin, Position, position_key, validate_position

HOUR = 3600
MAX_WINDOW = 62 * 24 * HOUR
INT64_MIN = -(1 << 63)
I128_MIN, I128_MAX = -(1 << 127), (1 << 127) - 1


def fingerprint(value: object) -> str:
    return sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":"), default=str).encode()
    ).hexdigest()


def integer(value: int, *, signed: bool = False) -> int:
    if type(value) is not int or not (INT64_MIN if signed else 0) <= value <= INT64_MAX:
        raise Closed("count outside signed/nonnegative BIGINT range")
    return value


def checked_sum(values: tuple[int, ...], *, signed: bool = False) -> int:
    total = sum(values)
    if not I128_MIN <= total <= I128_MAX:
        raise Closed("checked-wide arithmetic overflow")
    return integer(total, signed=signed)


def correction(source: int, cp_net: int, overlap: int) -> int:
    integer(source)
    integer(cp_net, signed=True)
    integer(overlap)
    value = source - cp_net - overlap
    if not I128_MIN <= value <= I128_MAX:
        raise Closed("checked-wide subtraction overflow")
    return integer(max(0, value))


@dataclass(frozen=True)
class Scope:
    kind: str
    organization: str | None = None

    def __post_init__(self) -> None:
        if not (
            (self.kind == "All" and self.organization is None)
            or (self.kind == "One" and bool(self.organization))
        ):
            raise Closed("invalid All|One scope")

    def includes(self, organization: str) -> bool:
        return self.kind == "All" or self.organization == organization


ALL = Scope("All")


@dataclass(frozen=True, order=True)
class HourKey:
    organization: str
    project: str
    env_kind: str
    source_class: str
    hour: int

    def __post_init__(self) -> None:
        if (
            not self.organization
            or not self.project
            or self.env_kind not in {"prod", "staging"}
            or not self.source_class
            or type(self.hour) is not int
            or self.hour % HOUR
        ):
            raise Closed("invalid dimension/hour key")


@dataclass(frozen=True)
class Count:
    key: HourKey
    units: int
    diagnostic: int = 0


@dataclass(frozen=True)
class Request:
    operation: str
    origin: Origin
    start: int
    end: int
    scope: Scope
    cut: Position

    def __post_init__(self) -> None:
        if (
            not self.operation
            or self.start % HOUR
            or self.end % HOUR
            or not 0 < self.end - self.start <= MAX_WINDOW
        ):
            raise Closed("invalid bounded UTC request")
        validate_position(self.cut)


def _rows(request: Request, rows: tuple[Count, ...], *, signed: bool) -> None:
    if tuple(sorted(rows, key=lambda row: row.key)) != rows:
        raise Closed("body rows must be canonical sorted")
    if len({row.key for row in rows}) != len(rows):
        raise Closed("duplicate dimension/hour")
    for row in rows:
        if (
            not request.scope.includes(row.key.organization)
            or not request.start <= row.key.hour < request.end
        ):
            raise Closed("body outside exact scope/UTC interval")
        integer(row.units, signed=signed)
        integer(row.diagnostic)


@dataclass(frozen=True)
class SourceBody:
    """Trusted acquisition asserts a full snapshot domain, not an arbitrary [] count.

    ``observed`` is the immutable entire source snapshot, independent of requested
    projection. Origin/cut/domain acquisition remains an explicit producer axiom.
    """

    operation: str
    origin: Origin
    cut: Position
    start: int
    end: int
    scope: Scope
    snapshot: str
    observed: tuple[Count, ...]
    kind: str = "true_hourly"
    prior_seeds: int = 0


@dataclass(frozen=True)
class Covered:
    request: Request
    body: SourceBody
    rows: tuple[Count, ...]
    body_hash: str


@dataclass(frozen=True)
class Unavailable:
    request: Request
    reason: str


def hourly(request: Request, body: SourceBody | None) -> Covered | Unavailable:
    if body is None:
        return Unavailable(request, "missing_body")
    if body.kind != "true_hourly":
        return Unavailable(request, "folded_only")
    if body.origin != request.origin:
        return Unavailable(request, "unknown_origin")
    if body.cut != request.cut or body.operation != request.operation:
        return Unavailable(request, "cut_mismatch")
    if (
        body.scope != request.scope
        or body.start > request.start
        or body.end < request.end
    ):
        return Unavailable(request, "outside_coverage")
    domain = Request(
        body.operation, body.origin, body.start, body.end, body.scope, body.cut
    )
    _rows(domain, body.observed, signed=False)
    if not body.snapshot:
        return Unavailable(request, "insufficient_evidence")
    rows = tuple(
        row for row in body.observed if request.start <= row.key.hour < request.end
    )
    return Covered(request, body, rows, fingerprint(asdict(body)))


def validate_covered(evidence: Covered) -> None:
    recomputed = hourly(evidence.request, evidence.body)
    if not isinstance(recomputed, Covered) or recomputed != evidence:
        raise Closed("hourly header/body/hash mismatch")


@dataclass(frozen=True)
class CPEntry:
    organization: str
    environment: str
    env_kind: str
    source_class: str
    hour: int
    units: int
    kind: str
    bill_class: str = "billable"


@dataclass(frozen=True)
class CPActuals:
    request: Request
    snapshot: str
    rows: tuple[Count, ...]
    body_hash: str
    kind: str
    cursor: Position


def cp_actuals(
    request: Request,
    snapshot: str,
    entries: tuple[CPEntry, ...],
    environment_projects: tuple[tuple[str, str], ...],
    *,
    kind: str = "seed_gap_actuals",
    snapshot_cursor: Position | str = "request_cut",
) -> CPActuals:
    if not snapshot or kind not in {
        "seed_gap_actuals",
        "seed_verification",
        "seed_input",
    }:
        raise Closed("typed CP snapshot/kind required")
    mapping = dict(environment_projects)
    if len(mapping) != len(environment_projects):
        raise Closed("ambiguous tombstone environment mapping")
    buckets: dict[HourKey, tuple[int, ...]] = {}
    for entry in entries:
        integer(entry.units, signed=True)
        if entry.kind not in {"open", "sealed", "late", "correction", "credit"}:
            raise Closed("unknown CP accounting row")
        if entry.kind == "credit" or entry.bill_class != "billable":
            continue
        if (
            not request.scope.includes(entry.organization)
            or not request.start <= entry.hour < request.end
        ):
            continue
        if entry.environment not in mapping:
            raise Closed("missing environment/tombstone project mapping")
        key = HourKey(
            entry.organization,
            mapping[entry.environment],
            entry.env_kind,
            entry.source_class,
            entry.hour,
        )
        buckets = {**buckets, key: (*buckets.get(key, ()), entry.units)}
    rows = tuple(
        Count(key, checked_sum(values, signed=True))
        for key, values in sorted(buckets.items())
    )
    cursor = request.cut if snapshot_cursor == "request_cut" else snapshot_cursor
    if isinstance(cursor, str):
        raise Closed("invalid CP cursor observation")
    validate_position(cursor)
    payload = (request, snapshot, rows, kind, cursor)
    return CPActuals(request, snapshot, rows, fingerprint(payload), kind, cursor)


def validate_actuals(actuals: CPActuals) -> None:
    _rows(actuals.request, actuals.rows, signed=True)
    if actuals.body_hash != fingerprint(
        (actuals.request, actuals.snapshot, actuals.rows, actuals.kind, actuals.cursor)
    ):
        raise Closed("CP header/body/hash mismatch")


@dataclass(frozen=True)
class Retained:
    position: tuple[int, int]
    key: HourKey
    bill_class: str = "billable"


@dataclass(frozen=True)
class IncrementBody:
    operation: str
    origin: Origin
    from_cut: Position
    to_cut: Position
    scope: Scope
    snapshot: str
    rows: tuple[Retained, ...]
    inventory: tuple[Retained, ...]


def advance_hourly(
    base: Covered, request: Request, increments: tuple[IncrementBody, ...]
) -> Covered | Unavailable:
    """Only exact adjacent positional intervals extend independent hourly truth."""
    validate_covered(base)
    old = base.request
    if (
        request.operation != old.operation
        or request.origin != old.origin
        or request.scope != old.scope
        or request.start != old.start
        or request.end != old.end
    ):
        return Unavailable(request, "unknown_origin")
    cursor = old.cut
    counts = {row.key: (row.units, row.diagnostic) for row in base.rows}
    for increment in increments:
        if (
            increment.operation != request.operation
            or increment.origin != request.origin
            or increment.scope != request.scope
            or increment.from_cut != cursor
            or not increment.snapshot
            or increment.rows != increment.inventory
            or position_key(increment.to_cut) < position_key(cursor)
        ):
            return Unavailable(request, "insufficient_evidence")
        positions = tuple(row.position for row in increment.rows)
        if positions != tuple(sorted(set(positions))):
            raise Closed("increment body order/duplicate violation")
        if increment.to_cut != cursor and (
            not positions or positions[-1] != increment.to_cut
        ):
            return Unavailable(request, "cut_mismatch")
        for row in increment.rows:
            if (
                not position_key(cursor)
                < row.position
                <= position_key(increment.to_cut)
            ):
                return Unavailable(request, "cut_mismatch")
            if not request.scope.includes(row.key.organization):
                raise Closed("increment scope mismatch")
            if request.start <= row.key.hour < request.end:
                billable, diagnostic = counts.get(row.key, (0, 0))
                counts = {
                    **counts,
                    row.key: (
                        billable + (row.bill_class == "billable"),
                        diagnostic + (row.bill_class == "diagnostic"),
                    ),
                }
        cursor = increment.to_cut
    if cursor != request.cut:
        return Unavailable(request, "cut_mismatch")
    rows = tuple(
        Count(key, integer(values[0]), integer(values[1]))
        for key, values in sorted(counts.items())
    )
    body = SourceBody(
        request.operation,
        request.origin,
        cursor,
        request.start,
        request.end,
        request.scope,
        fingerprint((base.body_hash, increments)),
        rows,
        prior_seeds=base.body.prior_seeds,
    )
    return Covered(request, body, rows, fingerprint(asdict(body)))


@dataclass(frozen=True)
class HeldSource:
    operation: str
    evidence: Covered
    sampler_cursor: Position
    retained: tuple[Retained, ...]
    frozen_cut: Position
    cp_cursor: Position
    overlap: tuple[Count, ...]
    source_hash: str


def hold_old_source(
    evidence: Covered,
    *,
    sampler_cursor: Position,
    retained: tuple[Retained, ...],
    frozen_cut: Position,
    cp_cursor: Position
) -> HeldSource:
    validate_covered(evidence)
    if evidence.request.cut != frozen_cut:
        raise Closed("held snapshot/cut mismatch")
    if tuple(sorted(retained, key=lambda row: row.position)) != retained:
        raise Closed("retained snapshot must be ordered")
    if len({row.position for row in retained}) != len(retained):
        raise Closed("duplicate retained row")
    values = {row.key: row.units for row in evidence.rows}
    overlap: dict[HourKey, int] = {}
    for row in retained:
        validate_position(row.position)
        if not position_key(cp_cursor) < row.position <= position_key(frozen_cut):
            raise Closed("retained projection outside exact positional interval")
        if row.position > position_key(sampler_cursor):
            raise Closed("pending_overlap")
        if row.bill_class == "billable":
            overlap = {**overlap, row.key: overlap.get(row.key, 0) + 1}
    if any(count > values.get(key, -1) for key, count in overlap.items()):
        raise Closed("retained overlap lacks dimensioned hourly source coverage")
    counts = tuple(Count(key, units) for key, units in sorted(overlap.items()))
    binding = (evidence, sampler_cursor, retained, frozen_cut, cp_cursor, counts)
    return HeldSource(
        evidence.request.operation,
        evidence,
        sampler_cursor,
        retained,
        frozen_cut,
        cp_cursor,
        counts,
        fingerprint(binding),
    )


def validate_held(held: HeldSource) -> None:
    rebuilt = hold_old_source(held.evidence, sampler_cursor=held.sampler_cursor,
                              retained=held.retained, frozen_cut=held.frozen_cut,
                              cp_cursor=held.cp_cursor)
    if rebuilt != held:
        raise Closed("held source/overlap/hash differs from immutable snapshot")


