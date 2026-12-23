"""E2 allocator vectors: R(e), register/reserve/publish, installer, evidence v1."""
from __future__ import annotations

import importlib.util
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


def _support() -> Any:
    if "journal_e2_support" not in sys.modules:
        spec = importlib.util.spec_from_file_location("journal_e2_support", Path(__file__).with_name("journal_e2_support.py"))
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules["journal_e2_support"] = module
        spec.loader.exec_module(module)
    return sys.modules["journal_e2_support"]


s = _support()
W = s.WIDTH


def registered(db: Any, label: str) -> tuple[dict[str, Any], str, str]:
    """Bootstrap e1, register slot_b; returns (meta, assignment, operation)."""
    s.bootstrap(db)
    assignment, operation = s.uuid_for("a", label), s.uuid_for("b", label)
    s.run(db, s.register_sql(epoch=1, activation=s.activation(db), expected=None, slot="slot_b",
                             incarnation=s.INCARNATION_B, assignment=assignment), "failover")
    return s.record(db, "journal_meta"), assignment, operation


def reserve(db: Any, label: str, assignment: str, operation: str, **overrides: Any) -> str:
    body = s.evidence(db, operation=operation, receipt=s.uuid_for("c", label), coverage=s.uuid_for("d", label), **overrides)
    return s.reserve_sql(1, s.activation(db), assignment, operation, body)


def meta_xmin(db: Any) -> str:
    return s.value(db, "SELECT xmin::text FROM journal.journal_meta")


def case_register_cas_readback(db: Any) -> None:
    s.bootstrap(db)
    a1, a2 = s.uuid_for("a", "reg1"), s.uuid_for("a", "reg2")
    sql = lambda **kw: s.register_sql(**{"epoch": 1, "activation": s.activation(db), "expected": None, "slot": "slot_b",
                                         "incarnation": s.INCARNATION_B, "assignment": a1, **kw})
    s.fails(db, sql(), "session_user must be failover")
    s.fails(db, sql(epoch=2), "active epoch/activation CAS failed", "failover")
    s.fails(db, sql(activation=s.uuid_for("x", "sibling")), "active epoch/activation CAS failed", "failover")
    s.fails(db, sql(slot="slot_a"), "target must differ from the active slot", "failover")
    s.fails(db, sql(slot="slot_c"), "not a registered slot", "failover")
    s.fails(db, sql(incarnation=s.incarnation(db)), "target must differ from the active slot", "failover")
    s.fails(db, sql(expected=a2), "expected assignment CAS failed", "failover")
    s.run(db, sql(), "failover")
    meta = s.record(db, "journal_meta")
    assert (meta["designated_target"], meta["target_incarnation"], meta["assignment_id"], meta["generation"]) == ("slot_b", s.INCARNATION_B, a1, 1), meta
    before = meta_xmin(db)
    s.run(db, sql(), "failover")
    assert meta_xmin(db) == before, "exact register retry must not write"
    s.fails(db, sql(incarnation=s.uuid_for("x", "other-volume")), "assignment retry conflict", "failover")
    s.fails(db, sql(assignment=a2), "blind assignment replacement denied", "failover")
    s.fails(db, sql(assignment=a2, expected=s.uuid_for("x", "stale")), "expected assignment CAS failed", "failover")
    s.run(db, sql(assignment=a2, expected=a1), "failover")
    assert s.record(db, "journal_meta")["assignment_id"] == a2
    for column in ("generation", "phase", "activation_id", "assignment_id"):
        s.fails(db, f"UPDATE journal.journal_meta SET {column}={column}", "permission denied", "failover")


def case_reserve_first_e1_e2_seqstart1(db: Any) -> None:
    before = s.sequence(db)
    assert (before["seqmin"], before["seqmax"], before["seqstart"], before["seqcache"]) == ("1", str(W), "1", 1), before
    _, assignment, operation = registered(db, "first")
    assert s.value(db, reserve(db, "first", assignment, operation), "failover") == "2"
    low, high = s.bounds(2)
    after = s.sequence(db)
    assert (after["seqmin"], after["seqmax"], after["seqstart"], after["seqincrement"], after["seqcache"], after["seqcycle"]) == (str(low), str(high), str(low), 1, 1, False), after
    meta = s.record(db, "journal_meta")
    assert (meta["generation"], meta["epoch"], meta["phase"], meta["active_slot"], meta["incarnation"]) == (2, 2, "pending", "slot_b", s.INCARNATION_B), meta
    assert (meta["designated_target"], meta["target_incarnation"], meta["assignment_id"], meta["operation_id"]) == (None, None, None, operation), meta
    lineage = s.record(db, "generation_lineage")
    assert (lineage["parent_generation"], lineage["child_generation"], lineage["parent_activation_id"], lineage["child_activation_id"]) == (1, 2, s.activation(db), meta["activation_id"]), lineage
    assert (lineage["surviving_bottom"], lineage["certificate_kind"], lineage["closed_h"], lineage["assignment_id"]) == (True, "bootstrap", None, assignment), lineage
    assert s.record(db, "processing_highwater")["ancestry_receipt_id"] == lineage["receipt_id"]
    s.run(db, s.publish_sql(2, operation), "failover")
    s.leaf(db, "e2_first_leaf", "2026-01-01", "2026-01-02")
    assert s.insert_event(db, "2026-01-01 00:00Z", "first-e2")[1] == low, "first nextval of e2 must be seqstart=(e-1)W+1"


def case_reserve_exact_retry_no_ddl(db: Any) -> None:
    _, assignment, operation = registered(db, "retry")
    sql = reserve(db, "retry", assignment, operation)
    assert s.value(db, sql, "failover") == "2"
    sequence, meta = s.sequence(db), meta_xmin(db)
    assert s.value(db, sql, "failover") == "2"
    assert s.sequence(db) == sequence and meta_xmin(db) == meta, "exact reserve retry must not run DDL or write"
    s.run(db, s.publish_sql(2, operation), "failover")
    published = meta_xmin(db)
    first = int(s.value(db, "SELECT nextval('journal.event_seq')"))
    assert s.value(db, sql, "failover") == "2"
    s.run(db, s.publish_sql(2, operation), "failover")
    assert meta_xmin(db) == published, "exact publish retry must not write"
    assert int(s.value(db, "SELECT nextval('journal.event_seq')")) == first + 1, "retry must not RESTART the sequence"
    assert s.value(db, "SELECT count(*) FROM journal.generation_lineage") == "1"


def case_reserve_same_operation_other_evidence(db: Any) -> None:
    _, assignment, operation = registered(db, "same-op")
    body = s.evidence(db, operation=operation, receipt=s.uuid_for("c", "same-op"), coverage=s.uuid_for("d", "same-op"))
    assert s.value(db, s.reserve_sql(1, s.activation(db), assignment, operation, body), "failover") == "2"
    for changed in ({"coverage_rows": 1}, {"receipt_sha256": "00" * 32}, {"child_timeline": 3}):
        s.fails(db, s.reserve_sql(1, s.activation(db), assignment, operation, {**body, **changed}), "operation retry differs", "failover")
    # Another operation against the consumed parent is rejected.
    other = s.uuid_for("b", "other-op")
    s.fails(db, s.reserve_sql(1, s.activation(db), assignment, other, {**body, "operation_id": other}),
            "active parent epoch/activation CAS failed", "failover")
    assert s.value(db, "SELECT count(*) FROM journal.generation_lineage") == "1"


def case_evidence_v1_closed_shape(db: Any) -> None:
    _, assignment, operation = registered(db, "shape")
    body = s.evidence(db, operation=operation, receipt=s.uuid_for("c", "shape"), coverage=s.uuid_for("d", "shape"))
    assert body["receipt_id"] != body["receipt_id"].upper()
    lsn = body["fork_lsn"]
    high, low = lsn.split("/")
    noncanonical = f"{high}/{low.lstrip('0') or '0'}" if low.startswith("0") and len(low) > 1 else f"{high}/0{low}"
    pairing, bound, keys = "evidence pairing differs", "evidence field type or bound differs", "evidence keys differ"
    mutations = [
        ({"extra": 1}, keys), ({"version": 2}, bound), ({"version": "1"}, bound),
        ({"receipt_id": body["receipt_id"].upper()}, bound), ({"receipt_sha256": "AB" * 32}, bound),
        ({"system_identifier": "18446744073709551616"}, bound), ({"system_identifier": 7}, bound),
        ({"parent_timeline": 0}, bound), ({"child_timeline": 4294967296}, bound), ({"fork_lsn": lsn.lower() + "g"}, bound),
        ({"fork_lsn": noncanonical}, pairing), ({"surviving_bottom": "true"}, bound), ({"surviving_txid": 5}, bound),
        ({"surviving_txid": "18446744073709551616"}, bound), ({"surviving_seq": 9223372036854775808}, bound),
        ({"coverage_kind": "parent_inventory"}, bound), ({"certificate_kind": "restore_floor"}, bound),
        ({"coverage_bytes": 268435457}, bound), ({"coverage_bytes": -1}, bound), ({"coverage_rows": 1.5}, bound),
        ({"surviving_bottom": False}, pairing), ({"closed_h": "5"}, pairing), ({"child_timeline": 1}, pairing),
        ({"receipt_sha256": "a" * 5000}, "at most 4096 bytes"),
        ({"dataset_id": s.uuid_for("x", "cloned")}, "does not bind"), ({"target_incarnation": s.uuid_for("x", "vol")}, "does not bind"),
        ({"surviving_bottom": False, "surviving_txid": "5", "surviving_seq": 5, "certificate_kind": "monotone_processed", "closed_h": "6"}, "certificate differs"),
        ({"surviving_bottom": False, "surviving_txid": "5", "surviving_seq": -5, "certificate_kind": "monotone_processed", "closed_h": "6"}, "certificate differs"),
        ({"surviving_bottom": False, "surviving_txid": "5", "surviving_seq": -9223372036854775809, "certificate_kind": "monotone_processed", "closed_h": "6"}, bound),
    ]
    for overrides, needle in mutations:
        s.fails(db, s.reserve_sql(1, s.activation(db), assignment, operation, {**body, **overrides}), needle, "failover")
    missing = dict(body)
    del missing["coverage_rows"]
    s.fails(db, s.reserve_sql(1, s.activation(db), assignment, operation, missing), keys, "failover")
    s.fails(db, f"SELECT journal.reserve_generation(1,'{s.activation(db)}','{assignment}','{operation}','[1]'::jsonb)", "JSON object", "failover")
    s.fails(db, f"SELECT journal.reserve_generation(1,'{s.activation(db)}','{assignment}','{operation}',NULL)", "required argument is NULL", "failover")
    assert s.value(db, "SELECT count(*) FROM journal.generation_lineage") == "0"
    assert s.value(db, s.reserve_sql(1, s.activation(db), assignment, operation, body), "failover") == "2"


def case_reserve_cas_and_closed_writers(db: Any) -> None:
    _, assignment, operation = registered(db, "cas")
    s.fails(db, reserve(db, "cas", assignment, operation), "session_user must be failover")
    s.fails(db, reserve(db, "cas", s.uuid_for("a", "other"), operation), "not the eligible registered assignment", "failover")
    s.fails(db, reserve(db, "cas", assignment, operation).replace("reserve_generation(1,", "reserve_generation(2,"), "CAS failed", "failover")
    writer = subprocess.Popen(db.cluster.command("worker_reader", db.name), stdin=subprocess.PIPE,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True)
    try:
        assert writer.stdin is not None
        writer.stdin.write("SELECT pg_sleep(25);\n")
        writer.stdin.close()
        deadline = time.monotonic() + 15
        while s.value(db, f"SELECT count(*) FROM pg_stat_activity WHERE datname='{db.name}' AND usename='worker_reader'") != "1":
            assert time.monotonic() < deadline, "writer session did not start"
            time.sleep(0.1)
        s.fails(db, reserve(db, "cas", assignment, operation), "SQL writers are not closed", "failover")
    finally:
        s.run(db, f"SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname='{db.name}' AND usename='worker_reader'")
        writer.wait(timeout=20)
    assert s.value(db, reserve(db, "cas", assignment, operation), "failover") == "2"
    s.run(db, s.publish_sql(2, operation), "failover")
    meta = s.record(db, "journal_meta")
    second = s.uuid_for("a", "cas-2")
    s.run(db, s.register_sql(epoch=2, activation=meta["activation_id"], expected=None, slot="slot_a",
                             incarnation=s.uuid_for("x", "fresh-a"), assignment=second), "failover")
    reused = s.evidence(db, operation=s.uuid_for("b", "cas-2"), receipt=s.uuid_for("c", "cas"), coverage=s.uuid_for("d", "cas-2"))
    s.fails(db, s.reserve_sql(2, meta["activation_id"], second, s.uuid_for("b", "cas-2"), reused),
            "receipt or coverage id is bound to another operation", "failover")


def case_publish_pending_no_restart(db: Any) -> None:
    _, assignment, operation = registered(db, "publish")
    assert s.value(db, reserve(db, "publish", assignment, operation), "failover") == "2"
    child = s.record(db, "journal_meta")
    s.fails(db, s.register_sql(epoch=2, activation=child["activation_id"], expected=None, slot="slot_a",
                               incarnation=s.incarnation(db), assignment=s.uuid_for("a", "while-pending")),
            "active epoch/activation CAS failed", "failover")
    cycle = s.Cycle(expected=None, next=None, next_at=None, until=None, registry=0, closed_h=s.horizon(db),
                    cycle=s.uuid_for("y", "pending"), dataset=child["dataset_id"], activation=child["activation_id"],
                    epoch=2, exposure={})
    s.commit_fails(db, cycle, "exposure keys differ")
    pending = s.Cycle(**{**cycle.__dict__, "exposure": s.exposure("empty", cut=None, to=None, observed_h=cycle.closed_h,
                                                                  cycle=cycle.cycle, dataset=child["dataset_id"],
                                                                  activation=child["activation_id"], epoch=2)})
    s.commit_fails(db, pending, "pending generation admits no processing")
    s.fails(db, s.publish_sql(2, operation), "session_user must be failover")
    s.fails(db, s.publish_sql(2, s.uuid_for("b", "other")), "pending epoch/operation CAS failed", "failover")
    s.fails(db, s.publish_sql(3, operation), "pending epoch/operation CAS failed", "failover")
    reserved = s.sequence(db)
    allocated = int(s.value(db, "SELECT nextval('journal.event_seq')"))
    s.run(db, s.publish_sql(2, operation), "failover")
    assert s.record(db, "journal_meta")["phase"] == "active"
    assert s.sequence(db) == reserved, "publish must not alter the sequence"
    assert int(s.value(db, "SELECT nextval('journal.event_seq')")) == allocated + 1, "publish must not RESTART"


def case_cache_gt1_no_overlap(db: Any) -> None:
    _, assignment, operation = registered(db, "cache")
    s.run(db, "ALTER SEQUENCE journal.event_seq CACHE 20")
    # Production installer refuses a non-CACHE-1 readback: fail closed.
    s.fails(db, reserve(db, "cache", assignment, operation), "sequence readback differs", "failover")
    holder = subprocess.Popen(db.cluster.command("postgres", db.name), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True)
    assert holder.stdin is not None
    holder.stdin.write("SELECT nextval('journal.event_seq');\n"
                       "DO $wait$ BEGIN FOR i IN 1..300 LOOP EXIT WHEN EXISTS (SELECT FROM journal.journal_meta "
                       "WHERE generation=2 AND phase='active'); PERFORM pg_sleep(0.1); END LOOP; END $wait$;\n"
                       "SELECT nextval('journal.event_seq') FROM generate_series(1,24);\n")
    holder.stdin.close()
    deadline = time.monotonic() + 15
    while s.value(db, "SELECT is_called FROM journal.event_seq") != "t":
        assert time.monotonic() < deadline, "cache holder did not allocate"
        time.sleep(0.1)
    s.run(db, "ALTER SEQUENCE journal.event_seq CACHE 1")
    assert s.value(db, reserve(db, "cache", assignment, operation), "failover") == "2"
    s.run(db, s.publish_sql(2, operation), "failover")
    output, error = holder.communicate(timeout=60)
    assert holder.returncode == 0, error
    held = [int(line) for line in output.split() if line.isdigit()]  # skips the DO command tag
    low, high = s.bounds(2)
    # A preallocated cache may survive the bounds change or be discarded with
    # the rewritten relfilenode; either way R(1) and R(2) never intersect.
    assert held[0] == 1 and len(held) == 25 and held == sorted(set(held)), held
    assert all(value <= 20 or low <= value <= high for value in held), held
    fresh = int(s.value(db, "SELECT nextval('journal.event_seq')"))
    assert low <= fresh <= high and fresh > max(held), (fresh, held)
    print(f"journal-e2-cache_gt1: holder reused {sum(1 for value in held[1:] if value <= 20)} cached R(1) values after the fork; none in R(2)", flush=True)


def case_aborted_allocations_gap(db: Any) -> None:
    s.bootstrap(db)
    s.leaf(db, "e2_abort_leaf", "2026-01-01", "2026-01-02")
    first = s.insert_event(db, "2026-01-01 00:00Z", "abort-1")[1]
    s.run(db, "BEGIN; SELECT nextval('journal.event_seq') FROM generate_series(1,3); ROLLBACK")
    second = s.insert_event(db, "2026-01-01 00:01Z", "abort-2")[1]
    assert (first, second) == (1, 5), (first, second)
    assert s.run(db, "SELECT seq FROM journal.event ORDER BY seq").split() == ["1", "5"], "aborted numbers are gaps, never reused"


def case_durable_offsets_unchanged(db: Any) -> None:
    s.bootstrap(db)
    s.leaf(db, "e2_offset_leaf", "2026-01-01", "2026-01-02")
    old = [s.insert_event(db, f"2026-01-01 00:0{index}Z", f"durable-{index}") for index in range(3)]
    epoch, _, _ = s.promote(db, label="durable", slot="slot_b", incarnation=s.INCARNATION_B)
    assert epoch == 2
    new = s.insert_event(db, "2026-01-01 00:10Z", "durable-new")
    rows = [tuple(line.split("\t")) for line in s.run(db, "SELECT txid::text,seq FROM journal.event ORDER BY seq").splitlines()]
    assert rows[:3] == [(txid, str(seq)) for txid, seq in old], "durably published offsets must not change"
    assert max(seq for _, seq in old) <= W < s.bounds(2)[0] == new[1], (old, new)


def case_exhaustion_last_range_overflow(db: Any) -> None:
    top = s.MAX_GENERATION
    low, high = s.bounds(top)
    assert high == s.LAST_MAX_SEQ < s.MAX_I64
    try:
        s.bounds(top + 1)
    except AssertionError:
        pass
    else:
        raise AssertionError("next generation after the last range must be refused")
    s.bootstrap(db)
    operation = s.uuid_for("b", "top")
    parent_low, parent_high = s.bounds(top - 1)
    # Trusted fixture state: pending top generation with its lineage edge.
    s.run(db, f"""BEGIN;
ALTER SEQUENCE journal.event_seq MINVALUE {parent_low} MAXVALUE {parent_high} START WITH {parent_low} RESTART WITH {parent_low};
UPDATE journal.journal_meta SET generation={top},epoch={top},phase='pending',operation_id='{operation}';
INSERT INTO journal.generation_lineage(dataset_id,parent_activation_id,child_activation_id,assignment_id,operation_id,target_slot,
  target_incarnation,coverage_kind,certificate_kind,closed_h,parent_generation,child_generation,system_identifier,parent_timeline,
  child_timeline,fork_lsn,surviving_bottom,surviving_txid,surviving_seq,receipt_id,coverage_id,coverage_bytes,coverage_rows,
  receipt_sha256,coverage_sha256) VALUES ('{s.dataset(db)}','{s.uuid_for("x", "parent")}','{s.activation(db)}','{s.uuid_for("a", "top")}',
  '{operation}','slot_a','{s.incarnation(db)}','monotone_highwater_suffix','bootstrap',NULL,{top - 1},{top},1,1,2,'0/1',true,NULL,NULL,
  '{s.uuid_for("c", "top")}','{s.uuid_for("d", "top")}',0,0,decode(repeat('ab',32),'hex'),decode(repeat('cd',32),'hex'));
COMMIT""")
    s.fails(db, f"SELECT journal.install_generation_bounds({top + 1})", "outside R(e)")
    s.run(db, f"SELECT journal.install_generation_bounds({top})")
    after = s.sequence(db)
    assert (after["seqmin"], after["seqmax"], after["seqstart"]) == (str(low), str(high), str(low)), after
    s.fails(db, f"SELECT journal.install_generation_bounds({top})", "current bounds are not the parent range")
    s.run(db, f"SELECT setval('journal.event_seq', {high})")
    s.fails(db, "SELECT nextval('journal.event_seq')", "reached maximum value")
    # An active last generation has no next range: reserve is CLOSED.
    s.run(db, f"UPDATE journal.journal_meta SET phase='active',designated_target='slot_b',target_incarnation='{s.INCARNATION_B}',"
              f"assignment_id='{s.uuid_for('a', 'after-top')}'")
    body = s.evidence(db, operation=s.uuid_for("b", "after-top"), receipt=s.uuid_for("c", "after-top"), coverage=s.uuid_for("d", "after-top"))
    s.fails(db, s.reserve_sql(top, s.activation(db), s.uuid_for("a", "after-top"), s.uuid_for("b", "after-top"), body),
            "generation range exhausted", "failover")


def case_uncertain_crash_retry(db: Any) -> None:
    _, assignment, operation = registered(db, "crash")
    sql = reserve(db, "crash", assignment, operation)
    # Crash before COMMIT: the backend dies inside the reserve transaction.
    s.fails(db, f"BEGIN;\n{sql};\nSELECT pg_terminate_backend(pg_backend_pid());\nCOMMIT;", "terminat", "failover")
    meta = s.record(db, "journal_meta")
    assert (meta["generation"], meta["phase"], meta["assignment_id"]) == (1, "active", assignment), meta
    assert s.sequence(db)["seqmin"] == "1" and s.value(db, "SELECT count(*) FROM journal.generation_lineage") == "0"
    assert s.value(db, sql, "failover") == "2"
    committed = s.sequence(db)
    # Committed but the client lost the response: retry is readback-only.
    assert s.value(db, sql, "failover") == "2" and s.sequence(db) == committed
    s.fails(db, f"BEGIN;\n{s.publish_sql(2, operation)};\nSELECT pg_terminate_backend(pg_backend_pid());\nCOMMIT;", "terminat", "failover")
    assert s.record(db, "journal_meta")["phase"] == "pending"
    s.run(db, s.publish_sql(2, operation), "failover")
    s.run(db, s.publish_sql(2, operation), "failover")
    assert s.record(db, "journal_meta")["phase"] == "active" and s.sequence(db) == committed


def case_installer_owner_and_bounds(db: Any) -> None:
    s.bootstrap(db)
    owner = s.run(db, "SELECT pg_get_userbyid(proowner),prosecdef FROM pg_proc WHERE oid='journal.install_generation_bounds(integer)'::regprocedure")
    # 4-07 S4 (K-12): the NOLOGIN journal_installer owns it; journal_maint no longer can change or run it.
    assert owner == "journal_installer\tt", owner
    rights = s.run(db, "SELECT r.rolname,has_function_privilege(r.oid,'journal.install_generation_bounds(integer)'::regprocedure,'EXECUTE') "
                       "FROM pg_roles r WHERE r.rolname IN ('journal_owner','journal_maint','journal_installer','failover','worker_reader','ledger_journal','ingest_writer') ORDER BY 1")
    assert rights.splitlines() == ["failover\tf", "ingest_writer\tf", "journal_installer\tt", "journal_maint\tf", "journal_owner\tt", "ledger_journal\tf", "worker_reader\tf"], rights
    s.fails(db, "ALTER FUNCTION journal.install_generation_bounds(integer) SECURITY INVOKER", "must be owner", "journal_maint")
    for role in ("failover", "worker_reader"):
        s.fails(db, "SELECT journal.install_generation_bounds(2)", "permission denied", role)
    s.fails(db, "SELECT journal.install_generation_bounds(1)", "outside R(e)")
    s.fails(db, "SELECT journal.install_generation_bounds(NULL)", "outside R(e)")
    s.fails(db, "SELECT journal.install_generation_bounds(2)", "no matching pending reservation")
    for role in ("failover", "worker_reader"):
        s.fails(db, "SELECT setval('journal.event_seq', 5)", "permission denied", role)
        s.fails(db, "ALTER SEQUENCE journal.event_seq RESTART", "must be owner", role)
    assert s.sequence(db)["seqmin"] == "1"


def case_three_fork_chain(db: Any) -> None:
    s.bootstrap(db)
    origin = s.record(db, "processing_highwater")
    slots = ("slot_b", "slot_a", "slot_b")
    receipts = []
    for index, slot in enumerate(slots, start=2):
        epoch, activation, _ = s.promote(db, label=f"fork{index}", slot=slot, incarnation=s.uuid_for("x", f"inc{index}"))
        assert epoch == index
        receipts.append(s.record(db, "processing_highwater")["ancestry_receipt_id"])
        s.normalize_cursor(db, receipt=s.uuid_for("r", f"floor{index}"))
    high = s.record(db, "processing_highwater")
    assert (high["origin_activation_id"], high["epoch"], high["txid"]) == (origin["origin_activation_id"], 1, None), high
    edges = s.run(db, "SELECT parent_generation,child_generation,receipt_id FROM journal.generation_lineage ORDER BY child_generation")
    assert [line.split("\t")[:2] for line in edges.splitlines()] == [["1", "2"], ["2", "3"], ["3", "4"]], edges
    assert high["ancestry_receipt_id"] == receipts[-1] == edges.splitlines()[-1].split("\t")[2]
    # Child processing after three verified forks: empty cycle on the restored floor.
    meta = s.record(db, "journal_meta")
    closed = s.horizon(db)
    cycle = s.uuid_for("y", "fork-empty")
    ok = s.commit(db, s.Cycle(expected=None, next=None, next_at=None, until="2026-01-01 00:00Z", registry=0, closed_h=closed,
                              cycle=cycle, dataset=meta["dataset_id"], activation=meta["activation_id"], epoch=4,
                              exposure=s.exposure("empty", cut=None, to=None, observed_h=closed, cycle=cycle,
                                                  dataset=meta["dataset_id"], activation=meta["activation_id"], epoch=4)))
    assert ok and s.record(db, "processing_highwater")["origin_activation_id"] == s.activation(db)


CASES = [(name.removeprefix("case_"), function) for name, function in list(globals().items()) if name.startswith("case_")]
