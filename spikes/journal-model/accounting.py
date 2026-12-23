"""Dimensioned pure accounting/seed model; external DB/IPC facts are axioms.

Source bodies and CP snapshots are separate immutable inputs. No SQL, filesystem
permission, real LOGIN, fsync or kernel credential enforcement is claimed here.
"""

from dataclasses import asdict, dataclass, replace
from hashlib import sha256
import json

from exposure import (
    ExposureState,
    NormalReceipt,
    RecoveryReceipt,
    recovery_clear,
    validate_receipt,
)
from model_types import (
    Closed,
    INT64_MAX,
    Origin,
    Position,
    position_key,
    validate_position,
)

from accounting_evidence import (
    HOUR, MAX_WINDOW, ALL, Scope, HourKey, Count, Request, SourceBody, Covered,
    Unavailable, CPEntry, CPActuals, Retained, IncrementBody, HeldSource,
    fingerprint, integer, checked_sum, correction, hourly, validate_covered,
    cp_actuals, validate_actuals, hold_old_source, advance_hourly, validate_held,
)

@dataclass(frozen=True)
class Certificate:
    certificate_id: str
    origin: Origin
    cut: Position
    ordinary_until: int
    cycle_id: str
    exposure_digest: str
    input_hash: str


@dataclass(frozen=True)
class CertificateRebase:
    operation: str
    source: Origin
    source_cut: Position
    target: Origin
    target_cut: Position
    body_hash: str
    receipt_hash: str


@dataclass(frozen=True)
class Ledger:
    origin: Origin
    cursor: Position
    sealed_until: int | None = None
    units: int = 0
    certificate: Certificate | None = None
    violated: bool = False
    adjustments: tuple[tuple[str, HourKey, str, int], ...] = ()
    actual_rows: tuple[Count, ...] = ()
    certificate_chain: tuple[CertificateRebase, ...] = ()


def rebase_certificate(ledger: Ledger, receipt: CertificateRebase) -> Ledger:
    """Check the projection of an owner-verified immutable rebase receipt.

    Caller verifies full body/lineage in restore first; this checks the stored
    source/target/op correspondence, without creating physical authority.
    """
    for existing in ledger.certificate_chain:
        if existing.operation == receipt.operation:
            if existing != receipt or ledger.origin != receipt.target or ledger.cursor != receipt.target_cut:
                raise Closed("conflicting certificate rebase retry")
            return ledger
    if (receipt.source != ledger.origin or receipt.source_cut != ledger.cursor
            or receipt.source.dataset != receipt.target.dataset
            or not receipt.operation or not receipt.body_hash or not receipt.receipt_hash
            or (receipt.target != receipt.source and receipt.target.epoch != receipt.source.epoch + 1)):
        raise Closed("certificate source/target/op/body mismatch")
    return replace(ledger, origin=receipt.target, cursor=receipt.target_cut,
                   certificate_chain=(*ledger.certificate_chain, receipt))


def certificate_bound(ledger: Ledger, certificate: Certificate) -> int:
    current, position = certificate.origin, certificate.cut
    used: set[str] = set()
    for edge in ledger.certificate_chain:
        if (edge.operation in used or edge.source != current
                or edge.source.dataset != edge.target.dataset
                or position_key(position) > position_key(edge.source_cut)
                or not edge.body_hash or not edge.receipt_hash):
            raise Closed("missing/foreign/duplicate certificate rebase chain")
        used.add(edge.operation)
        current, position = edge.target, edge.target_cut
    if current != ledger.origin or position_key(position) > position_key(ledger.cursor):
        raise Closed("ordinary certificate lacks current accounted ancestry")
    return certificate.ordinary_until


def normal_accounting(
    ledger: Ledger,
    source: ExposureState,
    receipt: NormalReceipt | None,
    *,
    usage_delta: int,
    candidate_bound: int | None = None
) -> tuple[Ledger, str]:
    """Accounting commits with no_certificate for supported evidence unavailability."""
    integer(usage_delta, signed=True)
    if ledger.origin != source.origin:
        raise Closed("normal accounting origin mismatch")
    sealed = (
        (source.processed_until // HOUR - 1) * HOUR
        if source.processed_until is not None
        else ledger.sealed_until
    )
    committed = replace(
        ledger,
        cursor=source.cursor,
        sealed_until=sealed,
        units=checked_sum((ledger.units, usage_delta), signed=True),
    )
    if receipt is None:
        return committed, "no_certificate"
    if not isinstance(receipt, NormalReceipt):
        raise Closed("malformed ordinary evidence")
    validate_receipt(source, receipt)
    bound = (
        candidate_bound
        if candidate_bound is not None
        else (
            receipt.processed_until // HOUR * HOUR
            if receipt.processed_until is not None
            else None
        )
    )
    if bound is not None and (type(bound) is not int or bound % HOUR):
        raise Closed("malformed ordinary bound")
    if (
        source.cursor is None
        or receipt.processed_until != receipt.anchor_t - 31
        or receipt.observed_h < receipt.anchor_x
        or source.state != "known_clear"
        or ledger.violated
        or bound is None
        or source.floor is None
        or bound > source.floor
        or sealed is None
        or bound > sealed + HOUR
        or bound != receipt.processed_until // HOUR * HOUR
    ):
        return committed, "no_certificate"
    payload = (receipt, bound)
    cert = Certificate(
        fingerprint(payload),
        source.origin,
        source.cursor,
        bound,
        receipt.cycle_id,
        receipt.exposure_digest,
        fingerprint(payload),
    )
    if ledger.certificate is not None:
        if ledger.certificate.ordinary_until > bound:
            return committed, "no_certificate"
        if (
            ledger.certificate.cycle_id == receipt.cycle_id
            and ledger.certificate != cert
        ):
            raise Closed("conflicting ordinary cycle")
    return replace(committed, certificate=cert), "certificate"


def archive_load(ledger: Ledger, sealed_until: int) -> Ledger:
    """Archive sealing never acquires ordinary lower-hour authority."""
    return replace(ledger, sealed_until=sealed_until)


@dataclass(frozen=True)
class GapProof:
    operation: str
    certificate: Certificate
    source: HeldSource
    actuals: CPActuals
    exposure: RecoveryReceipt
    expected_cp_units: int
    source_units: int
    overlap_units: int
    now: int


def restore_gap(
    ledger: Ledger,
    organization: str,
    project: str,
    env_kind: str,
    source_class: str,
    hour: int,
    units: int,
    proof: GapProof,
) -> Ledger:
    """Seven public SQL arguments are modeled after the state argument.

    Retry lookup precedes live count validation; proofs bind full operation,
    dimensions, source bodies, scope and independent CP snapshot.
    """
    if not isinstance(proof, GapProof):
        raise Closed("required seven-argument typed proof")
    key = HourKey(organization, project, env_kind, source_class, hour)
    request = proof.actuals.request
    input_hash = fingerprint((key, units, proof))
    for operation, previous_key, previous_hash, _ in ledger.adjustments:
        if operation == proof.operation and previous_key == key:
            if previous_hash != input_hash:
                raise Closed("conflicting gap retry")
            return ledger
        if previous_key == key:
            raise Closed("another operation already corrected dimension/hour")
    validate_held(proof.source)
    validate_actuals(proof.actuals)
    wire = (
        proof.operation,
        proof.certificate.certificate_id,
        request,
        proof.source.source_hash,
        proof.actuals.body_hash,
        proof.exposure.body_hash,
        proof.expected_cp_units,
        proof.source_units,
        proof.overlap_units,
    )
    if len(json.dumps(wire, default=str).encode()) > 4096:
        raise Closed("closed proof exceeds 4096-byte cap")
    if (
        ledger.certificate != proof.certificate
        or ledger.violated
        or proof.operation != request.operation
        or proof.source.operation != proof.operation
        or proof.source.evidence.request != request
        or proof.actuals.kind != "seed_gap_actuals"
        or proof.actuals.cursor != proof.source.cp_cursor
        or proof.exposure.operation != proof.operation
        or proof.exposure.origin != request.origin
        or proof.exposure.cut != request.cut
        or not recovery_clear(proof.exposure)
        or not request.scope.includes(organization)
        or not proof.certificate.ordinary_until <= hour < request.end
        or hour > proof.now
        or hour < request.start
    ):
        raise Closed("gap proof certificate/op/origin/scope/cut mismatch")
    lower = certificate_bound(ledger, proof.certificate)
    h0 = proof.source.retained[0].key.hour if proof.source.retained else request.end - HOUR
    if not lower <= hour <= h0:
        raise Closed("gap correction outside certified lower bound through actual h0")
    expected = {row.key: row.units for row in proof.actuals.rows}.get(key, 0)
    live = {row.key: row.units for row in ledger.actual_rows}.get(key, 0)
    source = {row.key: row.units for row in proof.source.evidence.rows}.get(key, 0)
    overlap = ({row.key: row.units for row in proof.source.overlap}.get(key, 0)
               if hour == h0 else 0)
    if (
        live != expected
        or expected != proof.expected_cp_units
        or source != proof.source_units
        or overlap != proof.overlap_units
        or units != correction(source, expected, overlap)
    ):
        raise Closed("gap counts/formula disagree with immutable bodies")
    current_rows = {row.key: row.units for row in ledger.actual_rows}
    current_rows = {**current_rows, key: checked_sum((live, units), signed=True)}
    return replace(
        ledger,
        units=checked_sum((ledger.units, units), signed=True),
        actual_rows=tuple(Count(k, v) for k, v in sorted(current_rows.items())),
        adjustments=(*ledger.adjustments, (proof.operation, key, input_hash, units)),
    )


@dataclass(frozen=True)
class SeedState:
    origin: Origin
    sampler_cursor: Position
    quota: tuple[Count, ...]
    phase: str = "none"
    operation: str = ""
    input_hash: str = ""
    marker: str = ""
    cut: Position = None


@dataclass(frozen=True)
class FinalSeedInput:
    operation: str
    target: Origin
    held: HeldSource
    final_cp: CPActuals
    suffix: tuple[Retained, ...]
    suffix_inventory: tuple[Retained, ...]
    step: int


def final_seed(
    state: SeedState, seed: FinalSeedInput, *, crash: str = ""
) -> tuple[SeedState, str]:
    input_hash = fingerprint(seed)
    if state.operation == seed.operation and state.phase == "verified":
        if state.input_hash != input_hash:
            raise Closed("conflicting final seed retry")
        return state, "already_verified"
    if seed.step not in {9, 10} or state.origin != seed.target:
        raise Closed("final seed only after ledger9/10 before admission11")
    validate_held(seed.held)
    if (
        seed.operation != seed.held.operation
        or seed.operation != seed.final_cp.request.operation
        or seed.final_cp.request.origin != seed.target
        or seed.suffix != seed.suffix_inventory
        or seed.final_cp.kind != "seed_input"
        or seed.final_cp.request.scope != seed.held.evidence.request.scope
    ):
        raise Closed("seed operation/snapshot/scope/full-suffix mismatch")
    validate_actuals(seed.final_cp)
    if seed.final_cp.cursor != seed.final_cp.request.cut:
        raise Closed("final seed CP cursor/cut mismatch")
    cp_cut = seed.final_cp.request.cut
    if tuple(sorted(seed.suffix, key=lambda row: row.position)) != seed.suffix:
        raise Closed("seed suffix must be ordered")
    if any(row.position <= position_key(cp_cut) for row in seed.suffix):
        raise Closed("seed suffix overlaps final CP snapshot")
    if len({row.position for row in seed.suffix}) != len(seed.suffix):
        raise Closed("seed suffix duplicates")
    buckets = {row.key: row.units for row in seed.final_cp.rows}
    for row in seed.suffix:
        if row.bill_class == "billable":
            buckets = {
                **buckets,
                row.key: checked_sum((buckets.get(row.key, 0), 1), signed=True),
            }
    quota = tuple(Count(key, integer(value)) for key, value in sorted(buckets.items()))
    cut = seed.suffix[-1].position if seed.suffix else cp_cut
    if crash == "before_commit":
        return state, "crashed_before_commit"
    marker = fingerprint((seed.operation, seed.target, input_hash, cut, quota))
    committed = SeedState(
        state.origin, cut, quota, "verified", seed.operation, input_hash, marker, cut
    )
    return committed, "crashed_after_commit" if crash == "after_commit" else "verified"


@dataclass(frozen=True)
class WindowConsistency:
    kind: str
    operation: str
    origin: Origin
    scope: Scope
    source_identity: Origin
    current_identity: Origin
    no_new_seed_operation: str = ""
    seed: SeedState | None = None
    input: FinalSeedInput | None = None


def verify_hourly(
    evidence: Covered | Unavailable,
    actuals: CPActuals,
    window: WindowConsistency,
    *,
    global_restore: bool = True
) -> str:
    if isinstance(evidence, Unavailable):
        return "INCOMPLETE"
    validate_covered(evidence)
    validate_actuals(actuals)
    request = evidence.request
    if (
        request != actuals.request
        or window.operation != request.operation
        or window.scope != request.scope
        or window.origin != request.origin
        or (global_restore and request.scope != ALL)
        or actuals.kind != "seed_verification"
    ):
        raise Closed("verification operation/origin/cut/scope mismatch")
    if actuals.cursor != request.cut:
        raise Closed("verification CP cursor/cut mismatch")
    if window.kind == "NotApplicable":
        if (
            window.source_identity != window.current_identity
            or window.current_identity != window.origin
            or not window.no_new_seed_operation
            or window.seed is not None
        ):
            raise Closed(
                "NotApplicable requires independently observed unchanged activation"
            )
    elif window.kind == "VerifiedSeed":
        if window.seed is None or window.input is None:
            raise Closed("missing verified seed/window receipts")
        if (
            window.input.held.evidence.request.scope != window.scope
            or window.input.final_cp.request.scope != window.scope
        ):
            raise Closed("seed window scope mismatch")
        rebuilt, _ = final_seed(SeedState(window.origin, None, ()), window.input)
        if (
            window.seed.phase != "verified"
            or rebuilt.marker != window.seed.marker
            or rebuilt.quota != window.seed.quota
            or rebuilt.cut != window.seed.cut
            or window.seed.operation != window.operation
        ):
            raise Closed("seed window/image/marker mismatch")
    else:
        raise Closed("unknown window consistency branch")
    source = {row.key: row.units for row in evidence.rows}
    cp = {row.key: row.units for row in actuals.rows}
    return (
        "PASS"
        if all(
            source.get(key, 0) == cp.get(key, 0) for key in source.keys() | cp.keys()
        )
        else "MISMATCH"
    )
