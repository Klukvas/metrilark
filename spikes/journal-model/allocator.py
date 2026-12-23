"""Bounded allocator MODEL, not a PostgreSQL or physical fencing implementation.

External receipts are explicit trusted-actor assumptions. Physical continuity of
both registered slots is an axiom: coherently rolled-back identical observations
cannot be distinguished here. No global rollback oracle or safety boolean exists.
"""

from dataclasses import dataclass, replace

from model_types import Binding, Closed, Meta, Origin, Position, Row, Session, bounds, digest, validate_position

SLOTS = ("slot-a", "slot-b")
ACTOR = "registered-local-pgdata-owner"
DURABILITY = ("file_fsync", "atomic_replace", "directory_fsync")


@dataclass(frozen=True)
class ActorReceipt:
    kind: str
    binding: Binding
    facts: tuple[tuple[str, str], ...]
    actor: str = ACTOR
    durability: tuple[str, ...] = DURABILITY


def _receipt(receipt: ActorReceipt, kind: str, binding: Binding, required: tuple[tuple[str, str], ...] = ()) -> None:
    if (
        receipt.kind != kind
        or receipt.binding != binding
        or receipt.actor != ACTOR
        or receipt.durability != DURABILITY
        or len(dict(receipt.facts)) != len(receipt.facts)
        or any(item not in receipt.facts for item in required)
    ):
        raise Closed(f"unbound or incomplete {kind} receipt")


@dataclass(frozen=True)
class Volume:
    slot: str
    incarnation: str
    system_id: str
    timeline: int
    meta: Meta | None
    record: str
    binding: Binding | None = None
    backup: ActorReceipt | None = None
    replay_lsn: int = 0
    inventory: tuple[str, ...] = ()
    receipts: tuple[ActorReceipt, ...] = ()


@dataclass(frozen=True)
class Registration:
    binding: Binding
    expected_assignment: str | None
    commit_lsn: int | None = None
    flush_lsn: int | None = None
    target_readback: Meta | None = None


@dataclass(frozen=True)
class Cut:
    binding: Binding
    body_digest: str
    source_origin: Origin
    highwater: Position
    suffix: tuple[tuple[int, int], ...]
    post_lsn: int
    next_xid: int
    receipt: ActorReceipt


@dataclass(frozen=True)
class RebaseReceipt:
    binding: Binding
    source_origin: Origin
    source_position: Position
    target_origin: Origin
    target_position: Position
    body_digest: str
    receipt_id: str


@dataclass(frozen=True)
class Handoff:
    binding: Binding
    phase: str = "consuming"
    promotion: ActorReceipt | None = None
    cut: Cut | None = None
    child: Origin | None = None
    cp_result: RebaseReceipt | None = None
    cp_readback: RebaseReceipt | None = None
    mirror: RebaseReceipt | None = None
    mirror_readback: RebaseReceipt | None = None
    seed: ActorReceipt | None = None
    config: Origin | None = None
    exposure: ActorReceipt | None = None


@dataclass(frozen=True)
class System:
    volumes: tuple[Volume, Volume]
    active_slot: str
    sequence_next: int
    registration: Registration | None = None
    registration_pending: Registration | None = None
    handoff: Handoff | None = None
    reservation_pending: Meta | None = None
    cp_pending: RebaseReceipt | None = None
    lineage: tuple[Cut, ...] = ()
    used_assignments: tuple[str, ...] = ()
    retired_assignments: tuple[str, ...] = ()
    sessions: tuple[Session, ...] = ()
    transactions: tuple[tuple[str, Row], ...] = ()
    published: tuple[Row, ...] = ()
    ddl_count: int = 0
    promotion_count: int = 0
    admission: bool = True
    cp_snapshot_epoch: int = 1


def volume(system: System, slot: str) -> Volume:
    if slot not in SLOTS:
        raise Closed("unknown physical slot")
    return system.volumes[SLOTS.index(slot)]


def _put(system: System, updated: Volume) -> System:
    first, second = system.volumes
    return replace(
        system,
        volumes=(
            updated if first.slot == updated.slot else first,
            updated if second.slot == updated.slot else second,
        ),
    )


def active_meta(system: System) -> Meta:
    if (
        tuple(v.slot for v in system.volumes) != SLOTS
        or system.volumes[0].incarnation == system.volumes[1].incarnation
        or system.volumes[0].system_id != system.volumes[1].system_id
    ):
        raise Closed("fixed slots/system identity/incarnations mismatch")
    current = volume(system, system.active_slot)
    if (
        current.meta is None
        or current.record != "active"
        or current.meta.slot != current.slot
        or current.meta.incarnation != current.incarnation
        or current.meta.phase != "active"
    ):
        raise Closed("no current proven active volume/meta/local record")
    expected = Origin(current.meta.origin.dataset, "activation-1", 1)
    for cut in system.lineage:
        if cut.binding.parent != expected:
            raise Closed("unknown/sibling/gapped lineage")
        expected = Origin(expected.dataset, f"activation-{cut.binding.operation}", expected.epoch + 1)
    if current.meta.origin != expected:
        raise Closed("local meta lacks current proven generation lineage")
    return current.meta


def bootstrap(dataset: str, incarnation_a: str, incarnation_b: str, proof: ActorReceipt) -> System:
    origin = Origin(dataset, "activation-1", 1)
    binding = Binding(origin, SLOTS[0], incarnation_a, "bootstrap", "bootstrap")
    _receipt(proof, "proven-new-empty-dataset", binding, (("namespace", "never-used"), ("rows", "0")))
    if not incarnation_a or not incarnation_b or incarnation_a == incarnation_b:
        raise Closed("distinct registered volume incarnations required")
    meta = Meta(origin, SLOTS[0], incarnation_a)
    return System(
        (
            Volume(SLOTS[0], incarnation_a, "system-1", 1, meta, "active"),
            Volume(SLOTS[1], incarnation_b, "system-1", 1, None, "retired"),
        ),
        SLOTS[0],
        bounds(1)[0],
    )


def fresh_backup(system: System, receipt: ActorReceipt) -> System:
    meta = active_meta(system)
    binding = receipt.binding
    old = volume(system, binding.slot)
    if old.backup == receipt and old.binding == binding:
        return system
    if (
        binding.parent != meta.origin
        or binding.slot == meta.slot
        or binding.incarnation in (old.incarnation, volume(system, meta.slot).incarnation)
        or old.system_id != volume(system, meta.slot).system_id
        or not binding.incarnation
        or not binding.assignment
        or not binding.operation
    ):
        raise Closed("backup must come from latest activated parent to distinct slot")
    if meta.assignment and meta.assignment not in system.retired_assignments:
        raise Closed("replacement requires prior fence and durable retirement")
    if binding.operation in tuple(c.binding.operation for c in system.lineage):
        raise Closed("operation already committed on another handoff")
    if binding.assignment in system.used_assignments + system.retired_assignments:
        raise Closed("assignment already used or retired")
    _receipt(
        receipt,
        "fresh-basebackup",
        binding,
        (
            ("source_activation", meta.origin.activation),
            ("source_phase", "active"),
            ("after_activation", "yes"),
            ("system_id", old.system_id),
            ("ancestry", "exact-parent"),
            ("wipe", "completed"),
        ),
    )
    target = Volume(
        binding.slot,
        binding.incarnation,
        old.system_id,
        volume(system, meta.slot).timeline,
        meta,
        "retired",
        binding=binding,
        backup=receipt,
    )
    return _put(system, target)


def retire_candidate(system: System, receipt: ActorReceipt) -> System:
    meta = active_meta(system)
    if receipt.binding.assignment in system.retired_assignments:
        return system
    if not meta.assignment or not meta.target:
        raise Closed("no candidate to retire")
    target = volume(system, meta.target)
    if target.binding != receipt.binding:
        raise Closed("retirement candidate mismatch")
    _receipt(
        receipt,
        "candidate-retirement",
        target.binding,
        (("fence", "positive"), ("retirement", "durable")),
    )
    return replace(
        _put(system, replace(target, record="retired")),
        retired_assignments=system.retired_assignments + (meta.assignment,),
    )


def register_candidate(system: System, binding: Binding, expected_assignment: str | None) -> System:
    meta = active_meta(system)
    existing = system.registration
    if existing and existing.binding == binding:
        return system
    pending = Registration(binding, expected_assignment)
    if system.registration_pending == pending:
        return system
    target = volume(system, binding.slot)
    if (
        binding.parent != meta.origin
        or expected_assignment != meta.assignment
        or target.binding != binding
        or target.backup is None
        or target.incarnation != binding.incarnation
        or binding.slot == meta.slot
    ):
        raise Closed("registration parent/CAS/target mismatch")
    if meta.assignment and meta.assignment not in system.retired_assignments:
        raise Closed("old candidate not fenced/retired")
    return replace(system, registration_pending=pending)


def commit_registration(system: System, commit_lsn: int) -> System:
    pending = system.registration_pending
    if pending is None:
        if system.registration and system.registration.commit_lsn == commit_lsn:
            return system
        raise Closed("registration COMMIT absent")
    if type(commit_lsn) is not int or commit_lsn <= 0:
        raise Closed("invalid registration commit LSN")
    meta = active_meta(system)
    binding = pending.binding
    updated = replace(
        meta,
        assignment=binding.assignment,
        target=binding.slot,
        target_incarnation=binding.incarnation,
    )
    source = volume(system, system.active_slot)
    return replace(
        _put(system, replace(source, meta=updated)),
        registration=replace(pending, commit_lsn=commit_lsn),
        registration_pending=None,
    )


def flush_marker(system: System, primary_flush_lsn: int) -> System:
    registration = system.registration
    if registration is None or registration.commit_lsn is None:
        raise Closed("flush must be observed after registration COMMIT")
    if type(primary_flush_lsn) is not int or primary_flush_lsn < registration.commit_lsn:
        raise Closed("flush before registration COMMIT")
    if registration.flush_lsn is not None:
        if registration.flush_lsn != primary_flush_lsn:
            raise Closed("marker changed on retry")
        return system
    return replace(system, registration=replace(registration, flush_lsn=primary_flush_lsn))


def replay_registration(system: System, replay_lsn: int, readback: Meta) -> System:
    registration = system.registration
    if (
        registration is None
        or registration.flush_lsn is None
        or replay_lsn < registration.flush_lsn
        or readback != active_meta(system)
    ):
        raise Closed("exact post-COMMIT marker/readback absent")
    target = volume(system, registration.binding.slot)
    if target.binding != registration.binding:
        raise Closed("candidate volume changed")
    if registration.target_readback == readback:
        return system
    target = replace(target, meta=readback, replay_lsn=replay_lsn)
    return replace(_put(system, target), registration=replace(registration, target_readback=readback))


def copy_ancestors(system: System, receipt: ActorReceipt) -> System:
    registration = system.registration
    if registration is None or registration.target_readback is None:
        raise Closed("registration replay/readback required first")
    inventory = tuple(cut.body_digest for cut in system.lineage)
    _receipt(
        receipt,
        "ancestor-copy-readback",
        registration.binding,
        (("inventory", ",".join(inventory)), ("body_validation", "full")),
    )
    target = volume(system, registration.binding.slot)
    if receipt in target.receipts:
        return system
    return _put(system, replace(target, inventory=inventory, receipts=target.receipts + (receipt,)))


def eligible(system: System, receipt: ActorReceipt) -> System:
    registration = system.registration
    if registration is None or registration.flush_lsn is None:
        raise Closed("registration marker missing")
    target = volume(system, registration.binding.slot)
    _receipt(receipt, "eligible", registration.binding, (("marker_lsn", str(registration.flush_lsn)),))
    if (
        target.meta != active_meta(system)
        or target.replay_lsn < registration.flush_lsn
        or target.inventory != tuple(c.body_digest for c in system.lineage)
        or not any(r.kind == "ancestor-copy-readback" for r in target.receipts)
    ):
        raise Closed("target marker/body inventory not read back")
    if target.record == "eligible":
        if receipt not in target.receipts:
            raise Closed("eligibility retry changed receipt")
        return system
    if target.record != "retired":
        raise Closed("cannot re-enable consumed assignment")
    return _put(system, replace(target, record="eligible", receipts=target.receipts + (receipt,)))


def consume(system: System, binding: Binding) -> System:
    if system.handoff and system.handoff.binding == binding:
        _handoff(system)
        return system
    meta = active_meta(system)
    target = volume(system, binding.slot)
    if (
        system.handoff
        and system.handoff.phase != "admitted"
        or binding.parent != meta.origin
        or binding.assignment != meta.assignment
        or target.binding != binding
        or target.record != "eligible"
        or target.incarnation != binding.incarnation
        or binding.assignment in system.used_assignments
        or target.inventory != tuple(c.body_digest for c in system.lineage)
    ):
        raise Closed("no one-shot eligible assignment with complete ancestry")
    return replace(
        _put(system, replace(target, record="consuming")),
        handoff=Handoff(binding),
        admission=False,
        used_assignments=system.used_assignments + (binding.assignment,),
    )


def fence_and_drain(system: System, receipt: ActorReceipt) -> System:
    handoff = _handoff(system)
    _receipt(
        receipt,
        "writer-fence-drain",
        handoff.binding,
        (
            ("fence", "positive"),
            ("pools", "closed"),
            ("sessions", "drained"),
            ("writers", "closed"),
            ("maint", "held"),
        ),
    )
    target = volume(system, handoff.binding.slot)
    if receipt in target.receipts:
        return system
    source = volume(system, system.active_slot)
    updated = _put(
        _put(system, replace(source, record="retired")),
        replace(target, receipts=target.receipts + (receipt,)),
    )
    return replace(
        updated,
        handoff=replace(handoff, phase="fenced"),
        sessions=tuple(replace(s, connected=False) for s in system.sessions),
        transactions=(),
    )


def _handoff(system: System) -> Handoff:
    if system.handoff is None:
        raise Closed("no durable operation")
    target = volume(system, system.handoff.binding.slot)
    expected = system.handoff.child or system.handoff.binding.parent
    record = "active" if system.handoff.phase in ("published", "admitted") else "consuming"
    if (
        target.record != record
        or target.incarnation != system.handoff.binding.incarnation
        or target.meta is None
        or target.meta.origin != expected
        or target.binding != system.handoff.binding
    ):
        raise Closed("same proven volume/PG lineage required")
    if system.handoff.phase in ("published", "admitted") and target.meta.phase != "active":
        raise Closed("published handoff requires active target meta")
    return system.handoff


def verify_consuming_ancestors(system: System, receipt: ActorReceipt) -> System:
    handoff = _handoff(system)
    target = volume(system, handoff.binding.slot)
    inventory = tuple(c.body_digest for c in system.lineage)
    _receipt(
        receipt,
        "ancestor-prepromotion-readback",
        handoff.binding,
        (("inventory", ",".join(inventory)), ("body_validation", "full")),
    )
    if target.inventory != inventory or target.record != "consuming":
        raise Closed("ancestor body missing or changed before promotion")
    if receipt in target.receipts:
        return system
    return _put(system, replace(target, receipts=target.receipts + (receipt,)))


def promote(system: System, receipt: ActorReceipt) -> System:
    handoff = _handoff(system)
    target = volume(system, handoff.binding.slot)
    facts = (
        ("system_id", target.system_id),
        ("old_timeline", str(target.timeline)),
        ("new_timeline", str(target.timeline + 1)),
        ("recovery", "complete"),
        ("history", "verified"),
        ("fork_lsn", str(target.replay_lsn)),
    )
    if handoff.promotion is not None:
        if handoff.promotion != receipt:
            raise Closed("promotion retry receipt changed")
        return system
    if (
        handoff.phase != "fenced"
        or target.record != "consuming"
        or not any(r.kind == "ancestor-prepromotion-readback" for r in target.receipts)
    ):
        raise Closed("durable consume and positive fence/drain precede promotion")
    _receipt(receipt, "verified-promotion", handoff.binding, facts)
    updated = _put(system, replace(target, timeline=target.timeline + 1))
    return replace(
        updated,
        handoff=replace(handoff, phase="promoted", promotion=receipt),
        promotion_count=system.promotion_count + 1,
    )


def freeze_cut(system: System, cut: Cut) -> System:
    handoff = _handoff(system)
    if handoff.cut is not None:
        if handoff.cut != cut:
            raise Closed("frozen postimage changed")
        return system
    if handoff.phase != "promoted" or cut.binding != handoff.binding:
        raise Closed("authoritative cut must be POST verified promotion")
    validate_position(cut.highwater)
    for position in cut.suffix:
        validate_position(position)
    known_origins = (handoff.binding.parent,) + tuple(c.source_origin for c in system.lineage)
    if (
        cut.source_origin not in known_origins
        or cut.source_origin.dataset != cut.binding.parent.dataset
        or cut.source_origin.epoch > cut.binding.parent.epoch
        or len(cut.body_digest) != 64
        or any(c not in "0123456789abcdef" for c in cut.body_digest)
        or tuple(sorted(set(cut.suffix))) != cut.suffix
        or any(p <= (cut.highwater or (0, 0)) for p in cut.suffix)
        or cut.post_lsn < volume(system, cut.binding.slot).replay_lsn
        or cut.next_xid <= max((p[0] for p in cut.suffix), default=(cut.highwater or (0, 0))[0])
        or cut.next_xid <= (cut.highwater or (0, 0))[0]
    ):
        raise Closed("invalid H/complete suffix/postimage/child frontier")
    _receipt(
        cut.receipt,
        "post-promotion-cut",
        handoff.binding,
        (
            ("body_digest", cut.body_digest),
            ("coverage", "complete-all-partitions"),
            ("highwater", "monotone-verified-origin"),
            ("catalog", "stable-no-pending"),
            ("cut_lsn", str(cut.post_lsn)),
            ("ancestry", "all-bodies-verified"),
        ),
    )
    return replace(system, handoff=replace(handoff, phase="captured", cut=cut))


def reserve(system: System, operation: str) -> System:
    handoff = _handoff(system)
    if operation != handoff.binding.operation:
        raise Closed("consumed parent belongs to another operation")
    if handoff.child is not None or system.reservation_pending is not None:
        return system
    if handoff.phase != "captured":
        raise Closed("reserve requires frozen authoritative postimage")
    parent = handoff.binding.parent
    bounds(parent.epoch + 1)
    child = Origin(parent.dataset, f"activation-{operation}", parent.epoch + 1)
    pending = Meta(child, handoff.binding.slot, handoff.binding.incarnation, "pending", operation=operation)
    return replace(system, reservation_pending=pending)


def commit_reservation(system: System) -> System:
    handoff = _handoff(system)
    pending = system.reservation_pending
    if pending is None:
        if handoff.child is not None:
            return system
        raise Closed("no transactional reservation")
    if handoff.cut is None:
        raise Closed("reservation lost authoritative cut")
    binding = handoff.binding
    expected = Meta(
        Origin(binding.parent.dataset, f"activation-{binding.operation}", binding.parent.epoch + 1),
        binding.slot,
        binding.incarnation,
        "pending",
        operation=binding.operation,
    )
    if pending != expected:
        raise Closed("transactional pending meta differs from exact operation")
    target = volume(system, pending.slot)
    return replace(
        _put(system, replace(target, meta=pending)),
        active_slot=pending.slot,
        sequence_next=bounds(pending.origin.epoch)[0],
        reservation_pending=None,
        ddl_count=system.ddl_count + 1,
        lineage=system.lineage + (handoff.cut,),
        handoff=replace(handoff, phase="pending", child=pending.origin),
    )


def cp_rebase(system: System, receipt: RebaseReceipt) -> System:
    handoff = _handoff(system)
    if handoff.cp_result is not None:
        if handoff.cp_result != receipt:
            raise Closed("committed CP result differs on retry")
        return system
    if handoff.phase != "pending" or handoff.cut is None:
        raise Closed("CP CAS must follow pending reservation")
    validate_position(receipt.source_position)
    validate_position(receipt.target_position)
    if (
        receipt.binding != handoff.binding
        or receipt.target_origin != handoff.child
        or receipt.source_origin != handoff.binding.parent
        or receipt.body_digest != handoff.cut.body_digest
        or not receipt.receipt_id
    ):
        raise Closed("CP rebase requires exact op/origins/positions/body binding")
    cut = handoff.cut
    source = receipt.source_position
    expected = (
        source
        if (source or (0, 0)) <= (cut.highwater or (0, 0))
        else max(
            (p for p in (cut.highwater,) + cut.suffix if (p or (0, 0)) <= (source or (0, 0))),
            key=lambda p: p or (0, 0),
        )
    )
    if receipt.target_position != expected:
        raise Closed("CP result differs from piecewise membership rebase")
    if system.cp_pending is not None and system.cp_pending != receipt:
        raise Closed("conflicting CP transaction")
    return replace(system, cp_pending=receipt)


def commit_cp(system: System) -> System:
    handoff = _handoff(system)
    if system.cp_pending is None:
        if handoff.cp_result is not None:
            return system
        raise Closed("no CP transaction")
    return replace(system, cp_pending=None, handoff=replace(handoff, cp_result=system.cp_pending))


def read_cp(system: System, actual: RebaseReceipt) -> System:
    handoff = _handoff(system)
    if actual != handoff.cp_result or actual is None:
        raise Closed("CP exact committed result readback mismatch")
    return replace(system, handoff=replace(handoff, cp_readback=actual))


def mirror(system: System, actual: RebaseReceipt) -> System:
    handoff = _handoff(system)
    if actual != handoff.cp_readback or actual is None:
        raise Closed("mirror/history must match exact committed CP result")
    return replace(system, handoff=replace(handoff, mirror=actual))


def read_mirror(system: System, actual: RebaseReceipt) -> System:
    handoff = _handoff(system)
    if actual != handoff.mirror or actual is None:
        raise Closed("mirror/history readback mismatch")
    return replace(system, handoff=replace(handoff, mirror_readback=actual))


def publish(system: System, operation: str) -> System:
    handoff = _handoff(system)
    if operation != handoff.binding.operation:
        raise Closed("wrong publish operation")
    if handoff.phase in ("published", "admitted"):
        return system
    if handoff.mirror_readback is None or handoff.child is None:
        raise Closed("exact CP/mirror/history readbacks precede publish")
    target = volume(system, handoff.binding.slot)
    if target.meta is None or target.meta.phase != "pending":
        raise Closed("publish requires exact pending meta")
    updated = replace(target, meta=replace(target.meta, phase="active"), record="active")
    return replace(_put(system, updated), registration=None, handoff=replace(handoff, phase="published"))


def final_seed(system: System, receipt: ActorReceipt) -> System:
    handoff = _handoff(system)
    if handoff.phase not in ("published", "admitted") or handoff.child is None:
        raise Closed("final seed follows publish and ledger coordination")
    _receipt(
        receipt,
        "verified-final-seed",
        handoff.binding,
        (
            ("epoch", str(handoff.child.epoch)),
            ("marker", "committed-readback"),
            ("quota_cursor", "atomic"),
            ("ledger_restore", "completed"),
        ),
    )
    if handoff.seed is not None and handoff.seed != receipt:
        raise Closed("seed retry changed receipt")
    return replace(system, handoff=replace(handoff, seed=receipt))


def admit(system: System, config: Origin, exposure: ActorReceipt) -> System:
    handoff = _handoff(system)
    if handoff.phase not in ("published", "admitted") or handoff.seed is None or config != handoff.child:
        raise Closed("step11 requires separate verified seed marker/config")
    _receipt(
        exposure,
        "every-edge-exposure",
        handoff.binding,
        (
            ("edges", str(len(system.lineage))),
            ("coverage", "exact-no-loss-all-hours"),
            ("sticky", "known-clear"),
        ),
    )
    return replace(
        system,
        admission=True,
        handoff=replace(handoff, phase="admitted", config=config, exposure=exposure),
    )


def crash(system: System) -> System:
    """Only in-flight DB transactions roll back; durable receipts remain."""
    return replace(
        system,
        registration_pending=None,
        reservation_pending=None,
        cp_pending=None,
        transactions=(),
        sessions=tuple(replace(s, connected=False) for s in system.sessions),
    )


def resume(system: System, slot: str, incarnation: str) -> System:
    observed = volume(system, slot)
    if observed.incarnation != incarnation or observed.meta is None:
        raise Closed("same current proven volume required")
    if (
        (system.handoff is None or system.handoff.phase == "admitted")
        and observed.backup is not None
        and observed.binding is not None
        and observed.record in ("retired", "eligible")
        and observed.binding.parent == active_meta(system).origin
    ):
        return system
    if system.handoff and system.handoff.phase != "admitted":
        required_record = "active" if system.handoff.phase == "published" else "consuming"
        if slot != system.handoff.binding.slot or observed.record != required_record:
            raise Closed("wrong recovery volume/local consuming authority lost")
        _handoff(system)
    else:
        if slot != system.active_slot:
            raise Closed("stale original primary is permanently ineligible")
        active_meta(system)
    return system


def cp_pitr(system: System, snapshot_epoch: int) -> System:
    """CP snapshots never select or rewind journal allocator authority."""
    if type(snapshot_epoch) is not int or snapshot_epoch < 1:
        raise Closed("invalid CP snapshot")
    return replace(system, cp_snapshot_epoch=snapshot_epoch)


def connect(system: System, name: str, cache_size: int = 1) -> System:
    meta = active_meta(system)
    if not system.admission or any(s.name == name for s in system.sessions):
        raise Closed("admission closed or duplicate session")
    if type(cache_size) is not int or not 1 <= cache_size <= 32:
        raise Closed("bounded MODEL cache must be 1..32; production CACHE 1")
    session = Session(name, meta.origin, meta.slot, meta.incarnation, cache_size)
    return replace(system, sessions=system.sessions + (session,))


def nextval(system: System, name: str, transaction: str, txid: int) -> tuple[System, Row]:
    meta = active_meta(system)
    session = next((s for s in system.sessions if s.name == name), None)
    if (
        not system.admission
        or session is None
        or not session.connected
        or session.origin != meta.origin
        or session.slot != meta.slot
        or session.incarnation != meta.incarnation
    ):
        raise Closed("fenced/stale/disconnected session")
    cached = session.cached
    advanced = system.sequence_next
    if not cached:
        upper = bounds(meta.origin.epoch)[1]
        if advanced > upper:
            raise Closed("range exhausted; staged fenced handoff required")
        end = min(upper + 1, advanced + session.cache_size)
        cached = tuple(range(advanced, end))
        advanced = end
    row = Row(meta.origin, txid, cached[0])
    validate_position((row.txid, row.seq))
    sessions = tuple(replace(s, cached=cached[1:]) if s.name == name else s for s in system.sessions)
    return (
        replace(
            system,
            sequence_next=advanced,
            sessions=sessions,
            transactions=system.transactions + ((transaction, row),),
        ),
        row,
    )


def finish_transaction(system: System, transaction: str, commit: bool) -> System:
    rows = tuple(row for name, row in system.transactions if name == transaction)
    meta = active_meta(system)
    if commit and (not system.admission or any(r.origin != meta.origin for r in rows)):
        raise Closed("stale transaction cannot publish")
    return replace(
        system,
        transactions=tuple(item for item in system.transactions if item[0] != transaction),
        published=system.published + rows if commit else system.published,
    )
