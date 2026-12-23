"""E2 bootstrap vectors: catalog-wide emptiness proof, receipt, refusals of every journal role."""
from __future__ import annotations

import importlib.util
import json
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
CALL = "SELECT journal.bootstrap_dataset();"
NOT_EMPTY, ALREADY = "bootstrap_dataset: not_empty", "bootstrap_dataset: already_initialized"
REFUSED = "bootstrap_dataset: journal roles may not bootstrap a dataset"
GLOBAL_SNAPSHOT = ("INSERT INTO journal.durability_log(mode,at) VALUES ('synchronous',now())",
                   "INSERT INTO journal.guard_disk(free_bytes,at) VALUES (1,now())",
                   "INSERT INTO journal.readback_manifest VALUES (gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),1,2,1,"
                   "decode(repeat('ab',32),'hex'),now(),now(),now())",
                   "INSERT INTO journal.org_accepted_bytes VALUES (gen_random_uuid(),1,0)",
                   "INSERT INTO journal.ingest_heartbeat VALUES ('probe',now())")


def refused_in_transaction(db: Any, mutation: str, needle: str) -> None:
    """Pre-state and call share one transaction that never commits."""
    s.fails(db, f"BEGIN;\n{mutation};\n{CALL}\nCOMMIT;", needle)


def journal_state(db: Any) -> str:
    return s.value(db, "SELECT (SELECT count(*) FROM journal.journal_meta)||'/'||(SELECT count(*) FROM journal.journal_cursor)"
                       "||'/'||(SELECT count(*) FROM journal.processing_highwater)")


def case_bootstrap_dataset_receipt(db: Any) -> None:
    ids = s.bootstrap(db)
    meta, high, cursor = s.record(db, "journal_meta"), s.record(db, "processing_highwater"), s.record(db, "journal_cursor")
    assert (meta["dataset_id"], meta["activation_id"], meta["incarnation"]) == (ids["dataset_id"], ids["activation_id"], ids["incarnation"]), meta
    assert (meta["generation"], meta["phase"], meta["active_slot"], meta["operation_id"], meta["assignment_id"]) == (1, "active", "slot_a", None, None), meta
    assert (high["txid"], high["closed_h"], high["exposure_state"], high["qualified_floor_p"], high["exposure_txid"]) == (None, None, "known_clear", None, None), high
    assert (high["exposure_dataset_id"], high["exposure_activation_id"], high["exposure_epoch"]) == (ids["dataset_id"], ids["activation_id"], 1), high
    assert high["cycle_id"] == high["exposure_continuity_id"] == ids["receipt_id"], high
    assert high["exposure_continuity_sha256"] == ids["receipt_sha256"] and ids["receipt_sha256"].startswith("\\x"), high
    assert (cursor["certificate_kind"], cursor["timestamp_state"], cursor["txid"], cursor["epoch"]) == ("bootstrap", "bottom", None, 1), cursor
    position = s.record(db, "ledger_position")
    assert (position["dataset_id"], position["activation_id"], position["epoch"], position["txid"], position["seq"]) == (
        ids["dataset_id"], ids["activation_id"], 1, None, None,
    ), position
    body = ids["receipt_body"]
    digest = s.value(db, f"SELECT '\\x'||encode(sha256(convert_to({s.literal(json.dumps(body))}::jsonb::text,'UTF8')),'hex')")
    assert digest == ids["receipt_sha256"], "receipt digest is sha256 of the canonical jsonb text"
    expected = {
        "version": 1, "kind": "bootstrap", "receipt_id": ids["receipt_id"], "dataset_id": ids["dataset_id"],
        "activation_id": ids["activation_id"], "epoch": 1, "active_slot": "slot_a", "incarnation": ids["incarnation"],
        "system_identifier": s.value(db, "SELECT (CASE WHEN system_identifier < 0 THEN system_identifier::numeric + 18446744073709551616 "
                                         "ELSE system_identifier::numeric END)::text FROM pg_control_system()"),
        "timeline_id": int(s.value(db, "SELECT timeline_id FROM pg_control_checkpoint()")),
        "migrations": json.loads(s.value(db, "SELECT json_agg(json_build_array(version,encode(checksum,'hex')) ORDER BY version) FROM public._sqlx_migrations")),
        "relations": json.loads(s.value(db, "SELECT json_agg(relname ORDER BY oid) FROM pg_class WHERE relnamespace='journal'::regnamespace AND relkind IN ('r','p')")),
        "sequences": ["event_seq", "privacy_incident_incident_seq_seq"],
    }
    assert {key: body[key] for key in expected} == expected and set(body) == {*expected, "observed_at"}, body
    applied = [int(path.name.split("_")[0]) for path in sorted((Path(__file__).resolve().parents[2] / "migrations/journal").glob("*.up.sql"))]
    assert [version for version, _ in body["migrations"]] == applied, (body["migrations"], applied)
    assert "dataset_bootstrap_receipt" in body["relations"] and body["observed_at"].endswith("Z"), body
    # "Crash after COMMIT": a new session recovers the exact receipt from the LOGGED table.
    stored = s.record(db, "dataset_bootstrap_receipt")
    assert (stored["dataset_id"], stored["receipt_id"], stored["receipt_sha256"], stored["receipt_body"]) == \
        (ids["dataset_id"], ids["receipt_id"], ids["receipt_sha256"], body), stored
    assert stored["receipt_sha256"] == high["exposure_continuity_sha256"] and stored["receipt_id"] == high["cycle_id"]
    assert s.value(db, "SELECT count(*) FROM journal.dataset_bootstrap_receipt WHERE receipt_sha256="
                       "sha256(convert_to(receipt_body::text,'UTF8'))") == "1"
    before = s.value(db, "SELECT xmin::text FROM journal.journal_meta")
    s.fails(db, CALL, ALREADY)
    assert s.value(db, "SELECT xmin::text FROM journal.journal_meta") == before and journal_state(db) == "1/1/1"
    assert s.value(db, "SELECT count(*) FROM journal.dataset_bootstrap_receipt") == "1"
    # One row only, and the body is bound to its columns.
    s.fails(db, "INSERT INTO journal.dataset_bootstrap_receipt(dataset_id,receipt_id,receipt_sha256,receipt_body) "
                "SELECT gen_random_uuid(),gen_random_uuid(),receipt_sha256,receipt_body FROM journal.dataset_bootstrap_receipt",
            "dataset_bootstrap_receipt_body_binding_check")
    s.fails(db, "INSERT INTO journal.dataset_bootstrap_receipt(dataset_id,receipt_id,receipt_sha256,receipt_body) "
                "SELECT d,r,receipt_sha256,receipt_body||jsonb_build_object('dataset_id',d,'receipt_id',r) "
                "FROM journal.dataset_bootstrap_receipt, gen_random_uuid() d, gen_random_uuid() r",
            "dataset_bootstrap_receipt_singleton")


def case_bootstrap_dataset_refusals(db: Any) -> None:
    # Tables outside the old fixed list are found by the catalog-wide proof.
    for mutation in GLOBAL_SNAPSHOT:
        refused_in_transaction(db, mutation, NOT_EMPTY)
    refused_in_transaction(db, f"INSERT INTO journal.journal_cursor(dataset_id,activation_id,epoch,certificate_kind,timestamp_state) "
                               f"VALUES (gen_random_uuid(),gen_random_uuid(),1,'bootstrap','bottom')", NOT_EMPTY)
    refused_in_transaction(db, "INSERT INTO journal.journal_meta(dataset_id,generation,epoch,activation_id,phase,active_slot,incarnation) "
                               "VALUES (gen_random_uuid(),1,1,gen_random_uuid(),'active','slot_a',gen_random_uuid())", ALREADY)
    refused_in_transaction(db, "CREATE TABLE journal.e2_probe_leaf PARTITION OF journal.dedup_event_key FOR VALUES "
                               "FROM ('2026-01-01') TO ('2026-01-02')", NOT_EMPTY)
    refused_in_transaction(db, "ALTER SEQUENCE journal.event_seq CACHE 5", NOT_EMPTY)
    s.run(db, "SELECT nextval('journal.event_seq')")
    s.fails(db, CALL, NOT_EMPTY)
    s.run(db, "ALTER SEQUENCE journal.event_seq RESTART")
    # session_user path: every journal role with a synthetic LOGIN in this clone
    # only. Without a grant EXECUTE is denied; with a synthetic grant the body
    # itself refuses (42501).
    roles = ", ".join(s.JOURNAL_ROLES)
    s.run(db, f'GRANT CONNECT ON DATABASE "{db.name}" TO {roles}; GRANT USAGE ON SCHEMA journal TO {roles}')
    try:
        for role in s.JOURNAL_ROLES:
            db.cluster.run(f"ALTER ROLE {role} LOGIN")
        for role in s.JOURNAL_ROLES:
            s.fails(db, CALL, "permission denied for function bootstrap_dataset", role)
        s.run(db, f"GRANT EXECUTE ON FUNCTION journal.bootstrap_dataset() TO {roles}")
        for role in s.JOURNAL_ROLES:
            error = s.fails(db, "\\set VERBOSITY verbose\n" + CALL, REFUSED, role)
            assert "42501" in error, (role, error)
        # current_user path: a superuser session that SET ROLE into a journal role.
        s.fails(db, "SET ROLE journal_maint;\n" + CALL, REFUSED)
        assert journal_state(db) == "0/0/0", "every refusal left the dataset untouched"
        ids = s.bootstrap(db)
        assert ids["dataset_id"] != ids["activation_id"] and journal_state(db) == "1/1/1"
        # The receipt table grants nothing to any journal role (synthetic LOGIN).
        receipt_dml = ("SELECT receipt_body FROM journal.dataset_bootstrap_receipt",
                       "UPDATE journal.dataset_bootstrap_receipt SET created_at=now()",
                       "DELETE FROM journal.dataset_bootstrap_receipt",
                       "INSERT INTO journal.dataset_bootstrap_receipt(dataset_id,receipt_id,receipt_sha256,receipt_body) "
                       "VALUES (gen_random_uuid(),gen_random_uuid(),decode(repeat('ab',32),'hex'),'{}')",
                       "TRUNCATE journal.dataset_bootstrap_receipt")
        # journal_owner is the NOLOGIN table owner (accepted owner trust, as for meta/H).
        runtime = [role for role in s.JOURNAL_ROLES if role != "journal_owner"]
        for role in runtime:
            for sql in receipt_dml:
                # read-only default disabled so ACL, not journal_operator's setting, is the reason
                s.fails(db, "SET default_transaction_read_only=off; " + sql, "permission denied", role)
    finally:
        for role in s.JOURNAL_ROLES:
            if role not in s.FUTURE_ROLES:
                # Restore the product login state (S3: ingest_writer is LOGIN).
                db.cluster.run(f"ALTER ROLE {role} {'LOGIN' if role in s.LOGIN_ROLES else 'NOLOGIN'}")
    assert s.value(db, "SELECT count(*) FROM journal.dataset_bootstrap_receipt") == "1"
    print(f"journal-e2-bootstrap: {len(GLOBAL_SNAPSHOT) + 5} not_empty/already_initialized pre-states, "
          f"{2 * len(s.JOURNAL_ROLES) + 1} role refusals (no EXECUTE / 42501), "
          f"{len(runtime) * len(receipt_dml)} receipt-table denials; "
          "recovery refusal: NOT TESTED (no standby in this harness; S8)", flush=True)



def case_bootstrap_requires_read_committed(db: Any) -> None:
    """S2 follow-up: a snapshot older than the ACCESS EXCLUSIVE locks is refused (25000)."""
    for level in ("REPEATABLE READ", "SERIALIZABLE"):
        error = s.fails(db, f"\\set VERBOSITY verbose\nBEGIN ISOLATION LEVEL {level};\n{CALL}\nCOMMIT;", "bootstrap_dataset: requires READ COMMITTED")
        assert "25000" in error, (level, error)
    assert journal_state(db) == "0/0/0", "refusals leave no dataset"
    error = s.fails(db, "\\set VERBOSITY verbose\nSET default_transaction_isolation='repeatable read';\n" + CALL, "requires READ COMMITTED")
    assert "25000" in error, error
    ids = s.bootstrap(db)
    assert journal_state(db) == "1/1/1" and ids["dataset_id"], "READ COMMITTED bootstrap still succeeds"


BACKFILL_SQL = (
    Path(__file__).resolve().parents[2]
    / "migrations/journal/202612080105_journal_ledger_position_backfill.up.sql"
).read_text()


def case_ledger_position_backfill(db: Any) -> None:
    """S4 fix: journals bootstrapped before 202612080103 get a bottom singleton."""
    assert journal_state(db) == "0/0/0"
    assert s.value(db, "SELECT count(*) FROM journal.ledger_position") == "0"
    s.run(db, BACKFILL_SQL)
    assert s.value(db, "SELECT count(*) FROM journal.ledger_position") == "0", "empty journal stays empty"

    ids = s.bootstrap(db)
    assert s.value(db, "SELECT count(*) FROM journal.ledger_position") == "1"
    # Old bootstrap path: meta/cursor/H present, ledger_position missing.
    s.run(db, "DELETE FROM journal.ledger_position")
    assert s.value(db, "SELECT count(*) FROM journal.ledger_position") == "0"
    s.run(db, BACKFILL_SQL)
    position = s.record(db, "ledger_position")
    meta = s.record(db, "journal_meta")
    assert (position["dataset_id"], position["activation_id"], position["epoch"], position["txid"], position["seq"]) == (
        meta["dataset_id"], meta["activation_id"], meta["epoch"], None, None,
    ), (position, meta)
    assert (meta["dataset_id"], meta["activation_id"], meta["epoch"]) == (
        ids["dataset_id"], ids["activation_id"], 1,
    )
    before = s.value(db, "SELECT xmin::text||'/'||at::text FROM journal.ledger_position")
    s.run(db, BACKFILL_SQL)
    after = s.value(db, "SELECT xmin::text||'/'||at::text FROM journal.ledger_position")
    assert before == after and s.value(db, "SELECT count(*) FROM journal.ledger_position") == "1"
    print("journal-e2-bootstrap: ledger_position backfill empty/idempotent/bottom PASS", flush=True)


CASES = [(name.removeprefix("case_"), function) for name, function in list(globals().items()) if name.startswith("case_")]
