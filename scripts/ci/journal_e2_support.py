"""2-01 S2 E2 support: isolated clones, trusted prerequisites and typed helper calls.

Every case runs in its own clone of the migrated journal database. Rights
the product does not grant yet are synthetic test policy inside that clone
only: since 4-07 S4 failover is a product LOGIN role with its base grants,
and only EXECUTE on reserve_generation stays synthetic until the installer is
closed (K-12). LOGIN is cluster-global; future_logins toggles only roles in
FUTURE_ROLES (none left) and never a product LOGIN role (worker_reader 3-02
S1, ledger_journal 3-03 S1, failover 4-07 S4).
Bootstrap below calls the product routine journal.bootstrap_dataset() as the
trusted migration/init actor; it is not a future CLI.
"""
from __future__ import annotations

import hashlib
import json
import re
import subprocess
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from typing import Any

WIDTH = 1099511627776
MAX_GENERATION = 8388607
LAST_MAX_SEQ = 9223370937343148032
MIN_I64 = -9223372036854775808
MAX_I64 = 9223372036854775807
# 2-31: worker_reader takes key (10601, 1) only through its leader function;
# a superuser session (a foreign caller) still takes it directly.
LEADER_LOCK = "SELECT journal.processing_leader_try();\n"
SUPERUSER_LOCK = "SELECT pg_advisory_lock(10601,1);\n"
FUTURE_ROLES: tuple[str, ...] = ()
JOURNAL_ROLES = ("journal_owner", "journal_maint", "ingest_writer", "worker_reader", "ledger_journal", "budget_sampler",
                 "journal_guard", "monitor", "replicator", "failover", "journal_operator")
# Product LOGIN roles: restored to LOGIN, never to NOLOGIN, after fixtures.
LOGIN_ROLES = (
    "ingest_writer",
    "journal_guard",
    "journal_maint",
    "budget_sampler",
    "worker_reader",
    "ledger_journal",
    "failover",
    "journal_operator",
    # 4-08 R1: the infrastructure logins (replication, exporter) are product LOGIN too.
    "monitor",
    "replicator",
)
WRITER_ROLES = ("ingest_writer", "worker_reader", "ledger_journal", "budget_sampler", "journal_guard", "journal_maint")
ENVIRONMENT = "90000000-0000-4000-8000-000000000001"
# Fresh target volume incarnation supplied by the trusted CLI at register time.
INCARNATION_B = "50000000-0000-4000-8000-00000000000b"
ORG_A = "70000000-0000-4000-8000-00000000000a"
ORG_B = "70000000-0000-4000-8000-00000000000b"
PROJECT = "80000000-0000-4000-8000-000000000001"
COMMIT_PROCESSING = "journal.commit_processing(uuid,uuid,integer,xid8,bigint,xid8,bigint,timestamptz,timestamptz,bigint,xid8,uuid,jsonb)"
ALLOCATOR = ("journal.register_candidate(integer,uuid,uuid,text,uuid,uuid)",
             "journal.reserve_generation(integer,uuid,uuid,uuid,jsonb)", "journal.publish_generation(integer,uuid)")
QUOTA = "journal.quota_usage_hourly(timestamptz,timestamptz,uuid)"
INSTALLER = "journal.install_generation_bounds(integer)"

def literal(value: Any) -> str:
    if value is None:
        return "NULL"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        # Parenthesized: -9223372036854775808::bigint would cast before negation.
        return f"({value})" if value < 0 else str(value)
    return "'" + str(value).replace("'", "''") + "'"


def run(db: Any, sql: str, role: str = "postgres", **variables: str) -> str:
    """psql with -v variables; fixture values are quoted by psql (:'name')."""
    command = db.cluster.command(role, db.name) + [f"--set={key}={value}" for key, value in variables.items()]
    result = subprocess.run(command, input=sql, text=True, capture_output=True, timeout=60)
    assert result.returncode == 0, f"E2 SQL failed for {role}: {result.stderr.strip()}"
    return result.stdout.rstrip("\n")


def fails(db: Any, sql: str, needle: str, role: str = "postgres", **variables: str) -> str:
    command = db.cluster.command(role, db.name) + [f"--set={key}={value}" for key, value in variables.items()]
    result = subprocess.run(command, input=sql, text=True, capture_output=True, timeout=60)
    assert result.returncode != 0, f"E2 negative unexpectedly succeeded for {role}: {sql[:120]} ... {sql[-400:]}"
    assert needle in result.stderr, f"E2 negative failed for another reason (wanted {needle!r}): {result.stderr.strip()}"
    return result.stderr


def value(db: Any, sql: str, role: str = "postgres") -> str:
    return run(db, sql, role).splitlines()[-1]


def record(db: Any, table: str) -> dict[str, Any]:
    output = run(db, f"SELECT row_to_json(t) FROM journal.{table} t")
    return json.loads(output) if output else {}


BOOTSTRAP = "SELECT row_to_json(b) FROM journal.bootstrap_dataset() b"


def bootstrap(db: Any) -> dict[str, Any]:
    """Product bootstrap under the migration identity; identifiers are read back, never chosen."""
    ids = json.loads(run(db, BOOTSTRAP))
    db.e1 = ids
    return ids


def dataset(db: Any) -> str:
    return db.e1["dataset_id"]


def activation(db: Any) -> str:
    return db.e1["activation_id"]


def incarnation(db: Any) -> str:
    return db.e1["incarnation"]


def leaf(db: Any, name: str, start: str, end: str) -> None:
    """Trusted partition fixture owned by the actual journal owner journal_maint."""
    run(db, f"CREATE TABLE journal.{name} PARTITION OF journal.event FOR VALUES FROM ('{start}') TO ('{end}');"
            f"ALTER TABLE journal.{name} OWNER TO journal_maint;"
            f"ALTER TABLE journal.{name} ALTER COLUMN payload SET STATISTICS 0;"
            f"ALTER TABLE journal.{name} ALTER COLUMN event_id SET STATISTICS 0")


def insert_event(db: Any, accepted_at: str, label: str) -> tuple[str, int]:
    """Trusted committed event; txid/seq come from the column DEFAULT/IDENTITY."""
    event_id = ("e2-" + label).ljust(16, "0")[:64]
    output = run(db, "INSERT INTO journal.event(accepted_at,organization_id,project_id,environment_id,env_kind,"
                     "source_class,bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,"
                     "cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload) "
                     f"VALUES ({literal(accepted_at)},'{ORG_A}','{PROJECT}','{ENVIRONMENT}',1,1,1,{literal(event_id)},1,"
                     f"({literal(accepted_at)}::timestamptz AT TIME ZONE 'UTC')::date,1,1,1,1,0,122,false,false,false,"
                     "decode('7b7d','hex')) RETURNING txid,seq")
    txid, seq = output.splitlines()[0].split("\t")
    return txid, int(seq)


def horizon(db: Any) -> str:
    return value(db, "SELECT pg_snapshot_xmin(pg_current_snapshot())")


@dataclass(frozen=True)
class Cycle:
    """One commit_processing call; positions are (txid text, seq) or None for bottom."""
    expected: tuple[str, int] | None
    next: tuple[str, int] | None
    next_at: str | None
    until: str | None
    registry: int
    closed_h: str
    cycle: str
    exposure: dict[str, Any] | None
    dataset: str
    activation: str
    epoch: int = 1

    def call(self) -> str:
        return "journal.commit_processing(" + ",".join(self.arguments()) + ")"

    def arguments(self) -> list[str]:
        expected = self.expected or (None, None)
        nxt = self.next or (None, None)
        return [f"{literal(self.dataset)}::uuid", f"{literal(self.activation)}::uuid", str(self.epoch),
                f"{literal(expected[0])}::xid8", f"{literal(expected[1])}::bigint",
                f"{literal(nxt[0])}::xid8", f"{literal(nxt[1])}::bigint",
                f"{literal(self.next_at)}::timestamptz", f"{literal(self.until)}::timestamptz",
                f"{self.registry}::bigint", f"{literal(self.closed_h)}::xid8", f"{literal(self.cycle)}::uuid",
                f"{literal(None if self.exposure is None else json.dumps(self.exposure))}::jsonb"]


def exposure(mode: str, *, cut: tuple[str, int] | None, to: tuple[str, int] | None, rows: int = 0,
             min_at: str | None = None, observed_h: str, floor: str | None = None, cycle: str,
             reason: str | None = None, dataset: str, activation: str, epoch: int = 1) -> dict[str, Any]:
    return {"version": 1, "mode": mode, "source_dataset_id": dataset, "source_activation_id": activation,
            "source_epoch": epoch, "from_txid": cut[0] if cut else None, "from_seq": cut[1] if cut else None,
            "to_txid": to[0] if to else None, "to_seq": to[1] if to else None, "row_count": rows,
            "min_accepted_at": min_at, "observed_h": observed_h, "previous_floor_p": floor,
            "cycle_id": cycle, "reason": reason}


# Outer worker statements (3-02 producer shape), written only after a true result.
ACCOUNTING = ("UPDATE journal.org_processed_bytes SET bytes=bytes+122 WHERE organization_id='" + ORG_A + "' AND lane=1;\n"
              "UPDATE journal.worker_restart SET restarts=0, updated_at=now() WHERE epoch=1;\n")


def commit(db: Any, cycle: Cycle, *, lock: bool = True, after: str = ACCOUNTING, role: str = "worker_reader",
           fail_after: str = "", session: str = "") -> bool:
    """One outer worker transaction: leader lock, helper, counters only on true."""
    sql = (session + (LEADER_LOCK if lock else "") + "BEGIN;\nSELECT " + cycle.call() + " AS helper_ok \\gset\n"
           "\\echo result=:helper_ok\n\\if :helper_ok\n" + after + "\\endif\n" + fail_after + "COMMIT;\n")
    output = run(db, sql, role)
    results = re.findall(r"^result=(t|f)$", output, re.MULTILINE)
    assert len(results) == 1, output
    return results[0] == "t"


def commit_fails(db: Any, cycle: Cycle, needle: str, *, lock: bool = True, role: str = "worker_reader") -> None:
    leader = (LEADER_LOCK if role == "worker_reader" else SUPERUSER_LOCK) if lock else ""
    fails(db, leader + "BEGIN;\nSELECT " + cycle.call() + ";\nCOMMIT;\n", needle, role)




def evidence(db: Any, *, operation: str, receipt: str, coverage: str, **overrides: Any) -> dict[str, Any]:
    """Closed evidence v1 bound to the current meta/H by a trusted CLI fixture."""
    meta, high = record(db, "journal_meta"), record(db, "processing_highwater")
    fork_lsn = value(db, "SELECT '0/3000060'::pg_lsn::text")
    body = {"version": 1, "dataset_id": meta["dataset_id"], "parent_activation_id": meta["activation_id"],
            "assignment_id": meta["assignment_id"], "operation_id": operation, "target_slot": meta["designated_target"],
            "target_incarnation": meta["target_incarnation"], "receipt_id": receipt, "receipt_sha256": "cd" * 32,
            "system_identifier": "7300000000000000001", "parent_timeline": meta["generation"],
            "child_timeline": meta["generation"] + 1, "fork_lsn": fork_lsn,
            "surviving_bottom": high["txid"] is None, "surviving_txid": None if high["txid"] is None else str(high["txid"]),
            "surviving_seq": high["seq"], "coverage_id": coverage, "coverage_sha256": "ef" * 32,
            "coverage_kind": "monotone_highwater_suffix", "closed_h": None if high["closed_h"] is None else str(high["closed_h"]),
            "certificate_kind": "bootstrap" if high["closed_h"] is None else "monotone_processed",
            "coverage_bytes": 0, "coverage_rows": 0}
    return {**body, **overrides}


def register_sql(*, epoch: int, activation: str, expected: str | None, slot: str, incarnation: str, assignment: str) -> str:
    return f"SELECT journal.register_candidate({epoch},{literal(activation)}::uuid,{literal(expected)}::uuid,{literal(slot)},{literal(incarnation)}::uuid,{literal(assignment)}::uuid)"


def reserve_sql(epoch: int, activation: str, assignment: str, operation: str, body: dict[str, Any]) -> str:
    return (f"SELECT journal.reserve_generation({epoch},{literal(activation)}::uuid,{literal(assignment)}::uuid,"
            f"{literal(operation)}::uuid,{literal(json.dumps(body))}::jsonb)")


def publish_sql(epoch: int, operation: str) -> str:
    return f"SELECT journal.publish_generation({epoch},{literal(operation)}::uuid)"


def sequence(db: Any) -> dict[str, Any]:
    return json.loads(run(db, "SELECT row_to_json(t) FROM (SELECT seqmin::text,seqmax::text,seqstart::text,seqincrement,"
                              "seqcache,seqcycle,xmin::text AS row_xmin FROM pg_sequence "
                              "WHERE seqrelid='journal.event_seq'::regclass) t"))


def bounds(generation: int) -> tuple[int, int]:
    """Checked wide R(e) arithmetic (Python ints are arbitrary precision)."""
    assert 1 <= generation <= MAX_GENERATION, generation
    low, high = (generation - 1) * WIDTH + 1, generation * WIDTH
    assert high <= MAX_I64
    return low, high


def promote(db: Any, *, label: str, slot: str, incarnation: str) -> tuple[int, str, str]:
    """register -> reserve -> publish with trusted external prerequisites; returns (epoch, activation, operation)."""
    meta = record(db, "journal_meta")
    assignment = uuid_for("a", label)
    operation = uuid_for("b", label)
    run(db, register_sql(epoch=meta["generation"], activation=meta["activation_id"], expected=None, slot=slot,
                         incarnation=incarnation, assignment=assignment), "failover")
    body = evidence(db, operation=operation, receipt=uuid_for("c", label), coverage=uuid_for("d", label))
    epoch = int(value(db, reserve_sql(meta["generation"], meta["activation_id"], assignment, operation, body), "failover"))
    run(db, publish_sql(epoch, operation), "failover")
    child = record(db, "journal_meta")
    assert (child["generation"], child["phase"], child["operation_id"]) == (epoch, "active", operation), child
    return epoch, child["activation_id"], operation


def normalize_cursor(db: Any, *, receipt: str) -> None:
    """4-07 failover restore step 7 (future column grant): only named restore fields."""
    meta = record(db, "journal_meta")
    run(db, f"UPDATE journal.journal_cursor SET dataset_id='{meta['dataset_id']}',activation_id='{meta['activation_id']}',"
            f"epoch={meta['generation']},certificate_kind='restore_floor',prefix_receipt_id='{receipt}'", "failover")


def uuid_for(kind: str, label: str) -> str:
    """Deterministic distinct UUID per (kind, label) fixture value."""
    digest = hashlib.sha256(f"{kind}:{label}".encode()).hexdigest()
    return f"{digest[:8]}-{digest[8:12]}-4{digest[13:16]}-8{digest[17:20]}-{digest[20:32]}"


def grant_future(db: Any) -> None:
    """Clone-only failover grants the E2 cases need (never a product grant).

    The failover base allowlist is product state from migrate since 4-07 S4,
    so these repeat it except EXECUTE on reserve_generation, which the
    product keeps closed until the installer is closed (K-12).
    """
    run(db, f"""GRANT CONNECT ON DATABASE "{db.name}" TO failover;
GRANT USAGE ON SCHEMA journal TO failover;
GRANT EXECUTE ON FUNCTION {QUOTA} TO failover;
GRANT SELECT ON journal.journal_meta, journal.generation_lineage, journal.processing_highwater, journal.journal_cursor TO failover;
GRANT UPDATE (maint_paused_at, maint_pause_reason) ON journal.journal_meta TO failover;
GRANT UPDATE (dataset_id, activation_id, epoch, txid, seq, accepted_at, processed_until, registry_seq, certificate_kind,
  prefix_receipt_id, timestamp_state) ON journal.journal_cursor TO failover;
GRANT SELECT (txid, seq, accepted_at) ON journal.event TO failover;
GRANT EXECUTE ON FUNCTION {', '.join(ALLOCATOR)} TO failover;""")


@contextmanager
def future_logins(pg: Any) -> Iterator[None]:
    """LOGIN is cluster-global: enable only while E2 runs, then prove NOLOGIN.

    Must not touch product LOGIN roles (worker_reader, ledger_journal, …).
    """
    roles = ", ".join(FUTURE_ROLES)
    if not FUTURE_ROLES:
        yield
        return
    try:
        for role in FUTURE_ROLES:
            pg.run(f"ALTER ROLE {role} LOGIN")
        yield
    finally:
        for role in FUTURE_ROLES:
            pg.run(f"ALTER ROLE {role} NOLOGIN")
        names = ",".join(literal(role) for role in FUTURE_ROLES)
        assert pg.run(f"SELECT count(*) FROM pg_roles WHERE rolname IN ({names}) AND rolcanlogin") == "0", roles


def run_cases(pg: Any, cases: list[tuple[str, Callable[[Any], None]]]) -> int:
    names = [name for name, _ in cases]
    assert len(set(names)) == len(names) and all(re.fullmatch(r"[a-z0-9_]{3,40}", name) for name in names), names
    with future_logins(pg):
        for name, case in cases:
            db = pg.clone("journal_e2_" + name)
            try:
                grant_future(db)
                case(db)
            finally:
                pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
                pg.harness_databases.discard(db.name)
            print(f"journal-e2-{name}: PASS", flush=True)
    return len(cases)
