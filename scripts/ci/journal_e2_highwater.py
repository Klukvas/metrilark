"""E2 R2/R7 vectors: commit_processing CAS, sticky H exposure, provenance and rights."""
from __future__ import annotations

import importlib.util
import sys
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
DAY = "2026-01-01"


def ready(db: Any) -> None:
    """Trusted e1 bootstrap, one hourly leaf range and worker accounting rows."""
    s.bootstrap(db)
    s.leaf(db, "e2_leaf", f"{DAY} 00:00Z", "2026-01-03 00:00Z")
    s.run(db, f"INSERT INTO journal.org_processed_bytes VALUES ('{s.ORG_A}',1,0);"
              f"INSERT INTO journal.worker_restart VALUES ('{s.dataset(db)}','{s.activation(db)}',1,NULL,NULL,2,now())")


def at(clock: str) -> str:
    return f"{DAY}T{clock}:00+00:00"


def position(row: dict[str, Any], prefix: str = "") -> tuple[str, int] | None:
    txid = row[prefix + "txid"]
    return None if txid is None else (str(txid), row[prefix + "seq"])


def planned(db: Any, mode: str, label: str, *, to: tuple[str, int] | None = None, next_at: str | None = None,
            until: str | None = None, rows: int = 0, min_at: str | None = None, registry: int | None = None,
            reason: str | None = None, closed_h: str | None = None, **exposure_overrides: Any) -> Any:
    """Build one cycle from the committed cursor/H exactly as a 3-02 producer would."""
    cursor, high, meta = s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), s.record(db, "journal_meta")
    expected, cut = position(cursor), position(high, "exposure_")
    closed = closed_h or s.horizon(db)
    cycle = s.uuid_for("y", label)
    if mode in ("empty", "unavailable"):
        to, next_at, target = cut, cursor["accepted_at"], expected
        until = cursor["processed_until"] if mode == "unavailable" else until
    else:
        target = to
    body = s.exposure(mode, cut=cut, to=to if mode in ("advancing", "already_covered") else cut, rows=rows, min_at=min_at,
                      observed_h=closed, floor=high["qualified_floor_p"], cycle=cycle, reason=reason,
                      dataset=meta["dataset_id"], activation=meta["activation_id"], epoch=meta["generation"])
    return s.Cycle(expected=expected, next=target, next_at=next_at, until=until,
                   registry=cursor["registry_seq"] if registry is None else registry, closed_h=closed, cycle=cycle,
                   exposure={**body, **exposure_overrides}, dataset=meta["dataset_id"], activation=meta["activation_id"],
                   epoch=meta["generation"])


def advance(db: Any, label: str, events: list[tuple[tuple[str, int], str]], until: str, **kwargs: Any) -> bool:
    """Advancing cycle over the complete positional interval (cut, last event]."""
    last, last_at = events[-1]
    return s.commit(db, planned(db, "advancing", label, to=last, next_at=last_at, until=until, rows=len(events),
                                min_at=min(event_at for _, event_at in events), **kwargs))


def event(db: Any, clock: str, label: str) -> tuple[tuple[str, int], str]:
    return s.insert_event(db, at(clock), label), at(clock)


def counters(db: Any) -> tuple[str, str]:
    return (s.value(db, "SELECT bytes FROM journal.org_processed_bytes"), s.value(db, "SELECT restarts FROM journal.worker_restart"))


def xmins(db: Any) -> tuple[str, str]:
    return (s.value(db, "SELECT xmin::text FROM journal.journal_cursor"), s.value(db, "SELECT xmin::text FROM journal.processing_highwater"))


def case_commit_bottom_to_first101(db: Any) -> None:
    ready(db)
    assert s.run(db, "SELECT nextval('journal.event_seq') FROM generate_series(1,100)").split()[-1] == "100"
    first = event(db, "00:00", "first101")
    assert first[0][1] == 101
    assert advance(db, "first101", [first], at("00:05"))
    cursor, high = s.record(db, "journal_cursor"), s.record(db, "processing_highwater")
    assert (cursor["seq"], cursor["timestamp_state"], cursor["certificate_kind"], cursor["accepted_at"]) == (101, "known", "processed", first[1]), cursor
    assert (high["seq"], high["exposure_seq"], high["exposure_state"], high["origin_activation_id"]) == (101, 101, "known_clear", s.activation(db)), high
    assert high["qualified_floor_p"] == at("00:05") and str(high["txid"]) == first[0][0]
    assert counters(db) == ("122", "0")


def case_commit_exact_retry_false_no_writes(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "retry")
    cycle = planned(db, "advancing", "retry", to=first[0], next_at=first[1], until=at("00:05"), rows=1, min_at=first[1])
    assert s.commit(db, cycle)
    s.run(db, "UPDATE journal.worker_restart SET restarts=2")
    before, written = xmins(db), counters(db)
    assert s.commit(db, cycle) is False, "exact cycle retry must return false"
    assert xmins(db) == before and counters(db) == written == ("122", "2"), "retry writes no H/cursor/bytes/restart"


def case_commit_atomic_outer_rollback(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "atomic")
    cycle = planned(db, "advancing", "atomic", to=first[0], next_at=first[1], until=at("00:05"), rows=1, min_at=first[1])
    before = (s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), counters(db))
    s.fails(db, s.LEADER_LOCK + "BEGIN;\nSELECT " + cycle.call() + ";\n" + s.ACCOUNTING + "SELECT 1/0;\nCOMMIT;", "division by zero", "worker_reader")
    s.fails(db, s.LEADER_LOCK + "BEGIN;\nSELECT " + cycle.call() + ";\n" + s.ACCOUNTING +
            "SELECT pg_terminate_backend(pg_backend_pid());\nCOMMIT;", "terminat", "worker_reader")
    assert (s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), counters(db)) == before
    assert s.commit(db, cycle)
    assert s.record(db, "processing_highwater")["seq"] == first[0][1] and counters(db) == ("122", "0")


def case_commit_cycle_conflict(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "conflict")
    cycle = planned(db, "advancing", "conflict", to=first[0], next_at=first[1], until=at("00:05"), rows=1, min_at=first[1])
    assert s.commit(db, cycle)
    s.commit_fails(db, s.Cycle(**{**cycle.__dict__, "until": at("00:06")}), "cycle retry conflicts")
    # After a restore changed the committed result, the same cycle is a conflict.
    s.run(db, "UPDATE journal.journal_cursor SET txid=NULL,seq=NULL,accepted_at=NULL,timestamp_state='bottom',"
              f"certificate_kind='restore_floor',prefix_receipt_id='{s.uuid_for('r', 'conflict')}'", "failover")
    s.commit_fails(db, cycle, "cycle retry conflicts")


def case_commit_cas_leader_horizon(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "cas")
    good = planned(db, "advancing", "cas", to=first[0], next_at=first[1], until=at("00:05"), rows=1, min_at=first[1])
    replace = lambda **kw: s.Cycle(**{**good.__dict__, **kw})
    body = lambda **kw: replace(exposure={**good.exposure, **kw})
    s.commit_fails(db, good, "leader lock is not held", lock=False)
    s.commit_fails(db, good, "session_user must be worker_reader", role="postgres")
    s.commit_fails(db, replace(expected=first[0]), "expected cursor CAS failed")
    s.commit_fails(db, replace(expected=(first[0][0], None)), "partial NULL")
    s.commit_fails(db, replace(closed_h=first[0][0], exposure={**good.exposure, "observed_h": first[0][0]}), "below closed_h")
    far = str(int(good.closed_h) + 1000)
    s.commit_fails(db, replace(closed_h=far, exposure={**good.exposure, "observed_h": far}), "exceeds the current horizon")
    s.commit_fails(db, body(source_epoch=2), "does not match the protected call")
    s.commit_fails(db, body(observed_h=str(int(good.closed_h) - 1)), "does not match the protected call")
    s.commit_fails(db, body(previous_floor_p=at("00:01")), "previous floor differs")
    s.commit_fails(db, body(from_txid=first[0][0], from_seq=first[0][1]), "start at the covered cut")
    s.commit_fails(db, body(row_count=0, min_accepted_at=None), "advancing exposure is inconsistent")
    s.commit_fails(db, body(min_accepted_at=at("00:30")), "advancing exposure is inconsistent")
    s.commit_fails(db, body(reason="gap"), "type or bound")
    s.commit_fails(db, body(extra=True), "keys differ")
    s.commit_fails(db, body(cycle_id=s.uuid_for("y", "padding") + " " * 4100), "4096 bytes")
    s.commit_fails(db, replace(exposure=None), "required argument is NULL")
    before = (s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), counters(db))
    assert before[0]["txid"] is None and before[2] == ("0", "2"), before
    assert s.commit(db, good)
    second = event(db, "00:10", "cas-2")
    regress = planned(db, "advancing", "regress", to=second[0], next_at=second[1], until=at("00:04"), rows=1, min_at=second[1])
    s.commit_fails(db, regress, "not below the previous qualified floor")
    s.commit_fails(db, planned(db, "advancing", "regress-registry", to=second[0], next_at=second[1], until=at("00:11"), rows=1,
                           min_at=second[1], registry=-1), "next cursor regresses")


def case_commit_unbound_foreign_sibling_closed(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "origin")
    assert advance(db, "origin", [first], at("00:05"))
    second = event(db, "00:10", "origin-2")
    good = planned(db, "advancing", "origin-2", to=second[0], next_at=second[1], until=at("00:15"), rows=1, min_at=second[1])
    foreign, sibling = s.uuid_for("x", "foreign"), s.uuid_for("x", "sibling")
    for overrides in ({"dataset": foreign}, {"activation": sibling}):
        exposure = {**good.exposure, "source_dataset_id": overrides.get("dataset", s.dataset(db)),
                    "source_activation_id": overrides.get("activation", s.activation(db))}
        s.commit_fails(db, s.Cycle(**{**good.__dict__, **overrides, "exposure": exposure}), "cursor origin is not the active activation")
    s.commit_fails(db, s.Cycle(**{**good.__dict__, "exposure": {**good.exposure, "source_dataset_id": foreign}}), "does not match the protected call")
    # Unbound mirror: identical epoch/txid/seq but a sibling activation origin.
    s.run(db, f"UPDATE journal.journal_cursor SET activation_id='{sibling}'")
    s.commit_fails(db, good, "cursor origin is not the active activation")
    s.run(db, f"UPDATE journal.journal_cursor SET activation_id='{s.activation(db)}'")
    assert s.commit(db, good)


def case_commit_restored_missing_marker(db: Any) -> None:
    ready(db)
    first, second = event(db, "00:00", "missing-1"), event(db, "00:05", "missing-2")
    assert advance(db, "missing-1", [first], at("00:02"))
    receipt = s.uuid_for("r", "missing")
    s.run(db, "UPDATE journal.journal_cursor SET accepted_at=NULL,timestamp_state='restored_missing',"
              f"certificate_kind='restore_floor',prefix_receipt_id='{receipt}'", "failover")
    guessed = planned(db, "empty", "missing-guess", until=at("00:03"))
    s.commit_fails(db, s.Cycle(**{**guessed.__dict__, "next_at": first[1]}), "must keep the cursor and cut")
    assert s.commit(db, planned(db, "empty", "missing-empty", until=at("00:03"), registry=7))
    cursor = s.record(db, "journal_cursor")
    assert (cursor["timestamp_state"], cursor["certificate_kind"], cursor["prefix_receipt_id"], cursor["accepted_at"]) == ("restored_missing", "restore_floor", receipt, None), cursor
    assert (cursor["processed_until"], cursor["registry_seq"], cursor["seq"]) == (at("00:03"), 7, first[0][1]), cursor
    assert advance(db, "missing-2", [second], at("00:08"))
    assert s.record(db, "journal_cursor")["timestamp_state"] == "known"


def case_commit_h_monotone_cursor_rewind(db: Any) -> None:
    ready(db)
    events = [event(db, f"00:0{index}", f"rewind-{index}") for index in range(4)]
    assert advance(db, "rewind", events, at("00:05"))
    high = s.record(db, "processing_highwater")
    # Restore rewinds the cursor (named restore fields only); H stays.
    (txid, seq), stamp = events[0]
    s.run(db, f"UPDATE journal.journal_cursor SET txid='{txid}',seq={seq},accepted_at='{stamp}',certificate_kind='restore_floor',"
              f"prefix_receipt_id='{s.uuid_for('r', 'rewind')}'", "failover")
    for sql in ("UPDATE journal.processing_highwater SET seq=1", "UPDATE journal.journal_cursor SET last_cycle_id=NULL",
                "UPDATE journal.journal_cursor SET input_sha256=NULL", "DELETE FROM journal.processing_highwater"):
        s.fails(db, sql, "permission denied", "failover")
    replay = planned(db, "already_covered", "rewind-replay", to=events[1][0], next_at=events[1][1], until=at("00:05"))
    jump = planned(db, "advancing", "rewind-jump", to=events[2][0], next_at=events[2][1], until=at("00:05"), rows=1, min_at=events[2][1],
                   from_txid=events[1][0][0], from_seq=events[1][0][1])
    s.commit_fails(db, jump, "start at the covered cut")
    assert s.commit(db, replay)
    after = s.record(db, "processing_highwater")
    assert {key: after[key] for key in ("txid", "seq", "closed_h", "exposure_state", "qualified_floor_p", "cycle_id")} == \
        {key: high[key] for key in ("txid", "seq", "closed_h", "exposure_state", "qualified_floor_p", "cycle_id")}, (high, after)
    later = event(db, "00:09", "rewind-later")
    assert s.commit(db, planned(db, "advancing", "rewind-later", to=later[0], next_at=later[1], until=at("00:10"), rows=1, min_at=later[1]))
    assert s.record(db, "processing_highwater")["seq"] == later[0][1] > high["seq"]


def poisoned_after_regression(db: Any) -> Any:
    """OLD B=12:00 qualified, then a row accepted 11:59 is read: returns that cycle."""
    ready(db)
    assert advance(db, "regress-normal", [event(db, "11:50", "regress-normal")], at("12:00"))
    late = event(db, "11:59", "regress-late")
    cycle = planned(db, "advancing", "regress-late", to=late[0], next_at=late[1], until=at("12:10"), rows=1, min_at=late[1])
    assert s.commit(db, cycle)
    return cycle


def case_r7_normal_causal_proof(db: Any) -> None:
    ready(db)
    assert advance(db, "normal-1", [event(db, "11:50", "normal-1")], at("12:00"))
    assert advance(db, "normal-2", [event(db, "12:05", "normal-2"), event(db, "12:06", "normal-3")], at("12:10"))
    high = s.record(db, "processing_highwater")
    assert (high["exposure_state"], high["qualified_floor_p"]) == ("known_clear", at("12:10")), high


def case_r7_clock_regression_1159_after_old_b12(db: Any) -> None:
    poisoned_after_regression(db)
    high = s.record(db, "processing_highwater")
    # accepted 11:59 after OLD B 12:00, outside any time filter: poisoned.
    assert (high["exposure_state"], high["qualified_floor_p"]) == ("poisoned", at("12:10")), high
    assert s.record(db, "journal_cursor")["seq"] == high["seq"]


def case_r7_below_new_not_old_floor(db: Any) -> None:
    ready(db)
    assert advance(db, "floor-1", [event(db, "11:50", "floor-1")], at("12:00"))
    assert advance(db, "floor-2", [event(db, "12:30", "floor-2")], at("13:00"))
    high = s.record(db, "processing_highwater")
    assert (high["exposure_state"], high["qualified_floor_p"]) == ("known_clear", at("13:00")), high
    assert advance(db, "floor-3", [event(db, "12:45", "floor-3")], at("13:05"))
    assert s.record(db, "processing_highwater")["exposure_state"] == "poisoned", "12:45 is below the now-previous floor 13:00"


def case_r7_poison_sticky_expiry_and_fork(db: Any) -> None:
    """Poisoned survives a stale-floor producer, row expiry, runtime DML attempts and a fork."""
    poisoned_after_regression(db)
    # A producer still holding the pre-poison floor 12:00 cannot commit against the sticky marker.
    later = event(db, "12:15", "after-poison")
    normal = planned(db, "advancing", "after-poison", to=later[0], next_at=later[1], until=at("12:20"), rows=1, min_at=later[1])
    s.commit_fails(db, s.Cycle(**{**normal.__dict__, "exposure": {**normal.exposure, "previous_floor_p": at("12:00")}}), "previous floor differs")
    assert s.commit(db, normal) and s.record(db, "processing_highwater")["exposure_state"] == "poisoned"
    # Row expiry: processed rows disappear, the sticky marker survives.
    s.run(db, "DROP TABLE journal.e2_leaf")
    for role in ("failover", "ledger_journal", "worker_reader"):
        s.fails(db, "UPDATE journal.processing_highwater SET exposure_state='known_clear'", "permission denied", role)
    s.promote(db, label="poison-fork", slot="slot_b", incarnation=s.INCARNATION_B)
    assert s.record(db, "processing_highwater")["exposure_state"] == "poisoned"
    print("journal-e2-r7_poison_sticky: CP snapshot/PITR is not modelled here (hand-off: 4-07)", flush=True)


def case_commit_retry_stale_rerun_after_crash(db: Any) -> None:
    """After a crash past COMMIT the worker's exact retry is a no-op and a stale re-run is a CAS conflict."""
    cycle = poisoned_after_regression(db)
    committed, cursor, written, rows = s.record(db, "processing_highwater"), s.record(db, "journal_cursor"), counters(db), xmins(db)
    # A later mirror write crashes before COMMIT; nothing in H/cursor depends on it.
    # Singleton already exists from bootstrap; mirror UPDATEs it (crash before COMMIT).
    s.fails(db, f"BEGIN; UPDATE journal.ledger_position SET txid='{committed['txid']}',seq={committed['seq']},at=now() "
                f"WHERE singleton; SELECT pg_terminate_backend(pg_backend_pid()); COMMIT;", "terminat")
    assert s.record(db, "processing_highwater") == committed and s.record(db, "journal_cursor") == cursor
    assert s.commit(db, cycle) is False and counters(db) == written and xmins(db) == rows
    rerun = s.Cycle(**{**cycle.__dict__, "cycle": s.uuid_for("y", "rerun"), "exposure": {**cycle.exposure, "cycle_id": s.uuid_for("y", "rerun")}})
    s.commit_fails(db, rerun, "expected cursor CAS failed")
    assert counters(db) == written and xmins(db) == rows
    print("journal-e2-commit_retry_after_crash: CP accounting/mirror ordering itself is 3-03 (hand-off)", flush=True)


def case_commit_retry_session_datestyle_timezone(db: Any) -> None:
    """Exact retry digest is independent of the session DateStyle/TimeZone/IntervalStyle."""
    ready(db)
    first = event(db, "00:00", "datestyle")
    cycle = planned(db, "advancing", "datestyle", to=first[0], next_at=first[1], until=at("00:05"), rows=1, min_at=first[1])
    assert s.commit(db, cycle, session="SET DateStyle='ISO, MDY'; SET TimeZone='UTC';\n")
    rows, written = xmins(db), counters(db)
    assert s.commit(db, cycle, session="SET DateStyle='SQL, DMY'; SET TimeZone='Asia/Kolkata'; SET IntervalStyle='sql_standard';\n") is False
    assert xmins(db) == rows and counters(db) == written, "retry from another session style must not write"


def case_commit_retry_exposure_timestamp_forms(db: Any) -> None:
    """The same instants written as +05:30 and as Z give the same retry digest."""
    ready(db)
    assert advance(db, "forms-floor", [event(db, "00:00", "forms-floor")], at("00:05"))
    second = event(db, "00:10", "forms")
    zulu = planned(db, "advancing", "forms", to=second[0], next_at=second[1], until=at("00:15"), rows=1, min_at="2026-01-01T00:10:00Z")
    india = s.Cycle(**{**zulu.__dict__, "exposure": {**zulu.exposure, "min_accepted_at": "2026-01-01T05:40:00+05:30",
                                                     "previous_floor_p": "2026-01-01T05:35:00+05:30"}})
    assert zulu.exposure["previous_floor_p"] != india.exposure["previous_floor_p"]
    assert s.commit(db, india)
    rows, written = xmins(db), counters(db)
    assert s.commit(db, zulu) is False and xmins(db) == rows and counters(db) == written


def case_commit_processed_until_floor_rule(db: Any) -> None:
    """advancing/already_covered need a processed_until that is set and not below the PREVIOUS floor."""
    ready(db)
    assert advance(db, "until-1", [event(db, "00:00", "until-1")], at("00:05"))
    second = event(db, "00:10", "until-2")
    s.commit_fails(db, planned(db, "advancing", "until-null", to=second[0], next_at=second[1], until=None, rows=1, min_at=second[1]),
                   "processed_until must be set")
    # A restore rewound the cursor watermark; the sticky floor 00:05 still bounds the next value.
    s.run(db, f"UPDATE journal.journal_cursor SET processed_until='{at('00:01')}',certificate_kind='restore_floor',"
              f"prefix_receipt_id='{s.uuid_for('r', 'until')}'", "failover")
    s.commit_fails(db, planned(db, "advancing", "until-low", to=second[0], next_at=second[1], until=at("00:03"), rows=1, min_at=second[1]),
                   "not below the previous qualified floor")
    assert s.commit(db, planned(db, "advancing", "until-ok", to=second[0], next_at=second[1], until=at("00:05"), rows=1, min_at=second[1]))



def case_commit_timestamps_finite_and_not_future(db: Any) -> None:
    """S2 follow-up: ±infinity and values ahead of the primary clock are refused before any write."""
    ready(db)
    first = event(db, "00:00", "finite-1")
    before = (s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), counters(db), xmins(db))
    future = s.value(db, "SELECT to_char((clock_timestamp() + interval '1 minute') AT TIME ZONE 'UTC', "
                         "'YYYY-MM-DD\"T\"HH24:MI:SS.US\"+00:00\"')")
    vectors = (("inf-at", "infinity", at("00:05"), "not finite"), ("ninf-at", "-infinity", at("00:05"), "not finite"),
               ("inf-until", first[1], "infinity", "not finite"), ("ninf-until", first[1], "-infinity", "not finite"),
               ("future-at", future, at("00:05"), "ahead of the primary clock"),
               ("future-until", first[1], future, "ahead of the primary clock"))
    for label, next_at, until, reason in vectors:
        error = s.fails(db, s.LEADER_LOCK + "\\set VERBOSITY verbose\nBEGIN;\nSELECT " + planned(
            db, "advancing", label, to=first[0], next_at=next_at, until=until, rows=1, min_at=first[1]).call() + ";\nCOMMIT;\n",
            reason, "worker_reader")
        assert "22023" in error, (label, error)
    assert before == (s.record(db, "journal_cursor"), s.record(db, "processing_highwater"), counters(db), xmins(db)), "no write on refusal"
    assert advance(db, "finite-ok", [first], at("00:05")), "the same cycle with finite past values commits"

def case_r7_init_clear_missing(db: Any) -> None:
    ready(db)
    for role in ("worker_reader", "failover"):
        s.fails(db, f"INSERT INTO journal.processing_highwater(dataset_id,origin_activation_id,epoch,cycle_id,exposure_state) "
                    f"VALUES ('{s.dataset(db)}','{s.activation(db)}',1,'{s.uuid_for('x', 'forged-h')}','known_clear')", "permission denied", role)
    s.run(db, "UPDATE journal.processing_highwater SET exposure_dataset_id=NULL,exposure_activation_id=NULL,exposure_epoch=NULL")
    s.commit_fails(db, planned(db, "empty", "corrupt", until=at("00:01")), "exposure cut is missing or corrupt")
    saved = s.run(db, "SELECT row_to_json(h) FROM journal.processing_highwater h")
    s.run(db, "DELETE FROM journal.processing_highwater")
    s.commit_fails(db, planned_without_high(db), "highwater is missing")
    s.run(db, f"INSERT INTO journal.processing_highwater SELECT * FROM json_populate_record(NULL::journal.processing_highwater, {s.literal(saved)}::json)")
    s.run(db, f"UPDATE journal.processing_highwater SET exposure_dataset_id='{s.dataset(db)}',exposure_activation_id='{s.activation(db)}',exposure_epoch=1")
    assert s.commit(db, planned(db, "unavailable", "init-gap", reason="unknown_continuity")) is False
    assert advance(db, "init-after", [event(db, "00:00", "init-after")], at("00:01"))
    assert s.record(db, "processing_highwater")["exposure_state"] == "unknown", "a new healthy cycle never clears UNKNOWN"


def planned_without_high(db: Any) -> Any:
    closed = s.horizon(db)
    cycle = s.uuid_for("y", "no-high")
    origin = {"dataset": s.dataset(db), "activation": s.activation(db)}
    return s.Cycle(expected=None, next=None, next_at=None, until=at("00:01"), registry=0, closed_h=closed, cycle=cycle,
                   exposure=s.exposure("empty", cut=None, to=None, observed_h=closed, cycle=cycle, **origin), **origin)


def case_r7_full_gap_unknown(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "gap-1")
    assert advance(db, "gap-1", [first], at("00:01"))
    before_cursor, before_counts = s.record(db, "journal_cursor"), counters(db)
    gap = planned(db, "unavailable", "gap", reason="gap")
    s.commit_fails(db, s.Cycle(**{**gap.__dict__, "until": at("00:05")}), "must not advance the cursor")
    assert s.commit(db, gap) is False
    assert s.commit(db, gap) is False
    high, cursor = s.record(db, "processing_highwater"), s.record(db, "journal_cursor")
    assert high["exposure_state"] == "unknown" and (high["seq"], high["qualified_floor_p"]) == (first[0][1], at("00:01")), high
    assert {key: cursor[key] for key in ("txid", "seq", "processed_until", "registry_seq")} == \
        {key: before_cursor[key] for key in ("txid", "seq", "processed_until", "registry_seq")}
    assert counters(db) == before_counts, "unavailable writes no bytes/restart reset"
    assert advance(db, "gap-2", [event(db, "00:05", "gap-2")], at("00:06"))
    assert s.record(db, "processing_highwater")["exposure_state"] == "unknown"


def case_r7_lineage_forged_sibling_missing_closed(db: Any) -> None:
    """After 3 verified forks, a forged receipt, sibling origin or missing edge is CLOSED.

    This is SQL structural lineage only; a real loss of ROW+MARKER together needs the
    4-07 coverage proof (hand-off), which no SQL body can observe.
    """
    ready(db)
    assert advance(db, "fork-origin", [event(db, "00:00", "fork-origin")], at("00:01"))
    for index, slot in ((2, "slot_b"), (3, "slot_a"), (4, "slot_b")):
        s.promote(db, label=f"lost{index}", slot=slot, incarnation=s.uuid_for("x", f"lost-inc{index}"))
        s.normalize_cursor(db, receipt=s.uuid_for("r", f"lost{index}"))
    valid = planned(db, "empty", "lost-valid", until=at("00:02"))
    saved = s.record(db, "processing_highwater")
    sibling = s.uuid_for("x", "lost-sibling")
    breaks = (
        ("lost marker receipt", f"UPDATE journal.processing_highwater SET ancestry_receipt_id='{s.uuid_for('x', 'forged')}'"),
        ("sibling origin, equal numbers", f"UPDATE journal.processing_highwater SET origin_activation_id='{sibling}',exposure_activation_id='{sibling}'"),
        ("missing middle edge", "DELETE FROM journal.generation_lineage WHERE child_generation=3"),
    )
    for label, mutation in breaks:
        s.run(db, "BEGIN;\n" + mutation + ";\nCOMMIT")
        s.commit_fails(db, valid, "highwater ancestry is unknown")
        print(f"journal-e2-r7_lineage: {label} -> CLOSED (true ROW+MARKER loss: 4-07 coverage proof hand-off)", flush=True)
        if label == "missing middle edge":
            break
        s.run(db, f"UPDATE journal.processing_highwater SET ancestry_receipt_id='{saved['ancestry_receipt_id']}',"
                  f"origin_activation_id='{saved['origin_activation_id']}',exposure_activation_id='{saved['exposure_activation_id']}'")
        assert s.commit(db, s.Cycle(**{**valid.__dict__, "cycle": s.uuid_for("y", label),
                                       "exposure": {**valid.exposure, "cycle_id": s.uuid_for("y", label)}}))
        valid = planned(db, "empty", "lost-valid-" + label, until=at("00:02"))


def case_r7_retry_accounting_without_certificate(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "acct")
    bad = planned(db, "advancing", "acct", to=first[0], next_at=first[1], until=at("00:01"), rows=1, min_at=first[1], observed_h="1")
    s.fails(db, s.LEADER_LOCK + "BEGIN;\nSELECT " + bad.call() + ";\n" + s.ACCOUNTING + "COMMIT;", "does not match", "worker_reader")
    assert counters(db) == ("0", "2"), "a rejected proof never reaches accounting"
    assert s.commit(db, planned(db, "unavailable", "acct-gap", reason="resource_limit")) is False
    assert counters(db) == ("0", "2"), "unavailable is not a processed certificate"
    good = planned(db, "advancing", "acct-good", to=first[0], next_at=first[1], until=at("00:01"), rows=1, min_at=first[1])
    assert s.commit(db, good) and s.commit(db, good) is False
    assert counters(db) == ("122", "0")


def case_raw_rights_negatives(db: Any) -> None:
    ready(db)
    for table in ("journal_cursor", "processing_highwater", "journal_meta", "generation_lineage"):
        s.run(db, f"SELECT count(*) FROM journal.{table}", "worker_reader")
    denied = {
        "worker_reader": [
            "UPDATE journal.journal_cursor SET registry_seq=registry_seq", "UPDATE journal.journal_cursor SET last_cycle_id=NULL",
            "UPDATE journal.processing_highwater SET seq=seq", "DELETE FROM journal.processing_highwater",
            "UPDATE journal.journal_meta SET phase=phase", "SELECT setval('journal.event_seq', 5)", "SELECT nextval('journal.event_seq')",
            "INSERT INTO journal.generation_lineage DEFAULT VALUES", "TRUNCATE journal.journal_cursor",
            "SELECT journal.install_generation_bounds(2)", f"SELECT {s.ALLOCATOR[2].split('(')[0]}(2, '{s.uuid_for('b', 'probe')}')",
        ],
        "failover": [
            "UPDATE journal.processing_highwater SET cycle_id=cycle_id", "UPDATE journal.journal_cursor SET last_cycle_id=NULL",
            "UPDATE journal.journal_cursor SET input_sha256=NULL", "UPDATE journal.journal_meta SET generation=generation",
            "UPDATE journal.generation_lineage SET receipt_id=receipt_id", "SELECT setval('journal.event_seq', 5)",
            "SELECT journal.install_generation_bounds(2)", "SELECT payload FROM journal.event",
        ],
        "ledger_journal": ["UPDATE journal.processing_highwater SET seq=seq", "UPDATE journal.journal_cursor SET seq=seq"],
    }
    total = 0
    for role, statements in denied.items():
        for sql in statements:
            s.fails(db, sql, "permission denied", role)
            total += 1
    probe = planned_without_high(db)
    for role in ("failover", "ledger_journal"):
        s.fails(db, "SELECT " + probe.call(), "permission denied", role)
        total += 1
    old_overload = "journal.commit_processing(" + ",".join(probe.arguments()[:-1]) + ")"
    s.fails(db, "SELECT " + old_overload, "does not exist", "worker_reader")
    print(f"journal-e2-raw_rights: {total} raw H/cursor/allocator/sequence denials + old 12-arg overload absent", flush=True)


def case_exposure_int64_checked(db: Any) -> None:
    ready(db)
    first = event(db, "00:00", "int64")
    good = planned(db, "advancing", "int64", to=first[0], next_at=first[1], until=at("00:01"), rows=1, min_at=first[1])
    for overrides in ({"to_seq": 9223372036854775808}, {"from_txid": "18446744073709551616", "from_seq": 1},
                      {"row_count": 9223372036854775808}, {"row_count": -1}, {"source_epoch": 8388608},
                      {"observed_h": "18446744073709551616"}, {"to_seq": 1.0}):
        s.commit_fails(db, s.Cycle(**{**good.__dict__, "exposure": {**good.exposure, **overrides}}), "type or bound")
    # Signed values that pass the shape check are refused by the body itself.
    for seq in (-5, s.MIN_I64, s.WIDTH + 1):
        signed = s.Cycle(**{**good.__dict__, "next": (first[0][0], seq),
                            "exposure": {**good.exposure, "to_seq": seq}})
        s.commit_fails(db, signed, "next_seq is outside R(1..e)")
    s.commit_fails(db, s.Cycle(**{**good.__dict__, "exposure": {**good.exposure, "to_seq": -first[0][1]}}), "advancing exposure is inconsistent")
    s.commit_fails(db, s.Cycle(**{**good.__dict__, "registry": -1}), "next cursor regresses")
    assert s.commit(db, good)


CASES = [(name.removeprefix("case_"), function) for name, function in list(globals().items()) if name.startswith("case_")]
