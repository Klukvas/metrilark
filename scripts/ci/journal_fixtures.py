"""Registered S1 real-session and DDL fixtures; synthetic grants stay in clones."""
from __future__ import annotations

import json
import re
import subprocess
import time
from typing import Any

DATASET = "'10000000-0000-0000-0000-000000000001'::uuid"
ACTIVATION = "'20000000-0000-0000-0000-000000000001'::uuid"
OPERATION = "'30000000-0000-0000-0000-000000000001'::uuid"
OTHER = "'40000000-0000-0000-0000-000000000001'::uuid"
TXID = "'101'::xid8"
CLOSED_H = "'102'::xid8"
HASH = "decode(repeat('ab',32),'hex')"
MIN_I64 = -9223372036854775808
MAX_I64 = 9223372036854775807


READERS = ("budget_sampler", "ingest_writer", "worker_reader", "ledger_journal", "failover")


def settings(pg: Any, policy: dict[str, Any]) -> None:
    values = {
        "ingest_writer": ("0", "8s", "2s", "5s", "on"),
        "worker_reader": ("30s", "60s", "5s", "30s", "local"),
        "journal_maint": ("5s", "5s", "1s", "5s", "local"),
        "ledger_journal": ("5s", "5s", "1s", "5s", "local"),
        "failover": ("5s", "15s", "1s", "5s", "local"),
        "journal_operator": ("60s", "5min", "1s", "30s", "local"),
        # 4-08 R1 (R-15): the exporter login; only statement_timeout moves (10s -> 5s).
        "monitor": ("5s", "30s", "1s", "5s", "local"),
    }
    for role in policy["roles"]:
        expected = dict(zip(("statement_timeout", "transaction_timeout", "lock_timeout", "idle_in_transaction_session_timeout", "synchronous_commit"), values.get(role, ("10s", "30s", "1s", "5s", "local"))))
        expected = {**expected, "search_path": "pg_catalog, journal, pg_temp", "log_parameter_max_length": "0", "log_parameter_max_length_on_error": "0", "log_error_verbosity": "terse", "log_statement": "none", "log_min_duration_statement": "-1"}
        if role == "ingest_writer":
            expected = {**expected, "plan_cache_mode": "force_custom_plan", "TimeZone": "UTC", "jit": "off", "row_security": "off"}
        if role in ("budget_sampler", "worker_reader", "ledger_journal", "failover"):
            expected = {**expected, "row_security": "off"}
        if role in ("journal_operator", "monitor"):
            expected = {**expected, "default_transaction_read_only": "on"}
        actual = json.loads(pg.run(f"SELECT to_json(rolconfig) FROM pg_roles WHERE rolname='{role}'"))
        assert dict(value.split("=", 1) for value in actual) == expected, role
    assert pg.run("SHOW idle_in_transaction_session_timeout") == "10s"
    for setting, expected in {"log_parameter_max_length": "0", "log_parameter_max_length_on_error": "0", "log_error_verbosity": "terse", "log_statement": "none", "log_min_duration_statement": "-1"}.items():
        assert pg.run("SHOW " + setting) == expected, setting
    assert "auto_explain" not in pg.run("SHOW shared_preload_libraries")
    # 2-40 / 3-02 S1 / 3-03 S1 / 4-07 S4: actual sessions of LOGIN readers of journal_maint tables.
    for role in READERS:
        assert pg.run("SHOW row_security", role) == "off", role
    for role in READERS:
        pg.run(f"ALTER ROLE {role} RESET row_security")
        assert pg.run("SHOW row_security", role) == "on", role
        pg.run(f"ALTER ROLE {role} SET row_security = off")
        assert pg.run("SHOW row_security", role) == "off", role
    print("journal-settings: exact role defaults/writer plan/logging/database timeout + row_security sessions PASS", flush=True)


def replication_session(pg: Any, role: str, *, fail: bool = False) -> str:
    """One physical replication connection (walsender) of `role`: IDENTIFY_SYSTEM."""
    result = subprocess.run(pg.cluster.command(role, f"dbname={pg.name} replication=true"), input="IDENTIFY_SYSTEM;\n",
                            text=True, capture_output=True, timeout=35)
    if fail:
        assert result.returncode != 0, (role, result.stdout)
        return result.stderr
    assert result.returncode == 0, (role, result.stderr)
    return result.stdout.rstrip("\n")


def sessions(pg: Any, policy: dict[str, Any]) -> None:
    """Activated LOGIN roles with CONNECT open an actual session; replicator (LOGIN without
    CONNECT, 4-08 R1) is refused by the database ACL and starts only a walsender; every
    other role is NOLOGIN."""
    walsenders = [role for role in policy["login"] if role not in policy["connect"]]
    assert walsenders == ["replicator"], walsenders
    for role in policy["login"]:
        if role in walsenders:
            continue
        assert pg.run("SELECT session_user,current_user", role) == f"{role}\t{role}", role
        # T18b: synchronous_commit=on only for ingest_writer, from its role setting.
        assert pg.run("SHOW synchronous_commit", role) == ("on" if role == "ingest_writer" else "local"), role
    error = pg.run("SELECT session_user,current_user", "replicator", fail=True)
    assert f'permission denied for database "{pg.name}"' in error and "User does not have CONNECT privilege." in error, error
    system = replication_session(pg, "replicator").split("\t")
    assert len(system) == 4 and system[0].isdigit() and system[1].isdigit() and system[3] == "", system
    # 4-08 R1 (R-15): the exporter login is read-only, 5 s, and sees every session's details.
    assert pg.run("SHOW default_transaction_read_only; SHOW statement_timeout", "monitor") == "on\n5s"
    assert pg.run("SELECT count(*) FROM pg_stat_activity WHERE query='<insufficient privilege>'", "monitor") == "0"
    # pg_read_all_stats plus EXECUTE on pg_ls_waldir() only: no pg_read_all_settings, no other directory reader.
    assert pg.run("SELECT count(*) > 0 FROM pg_ls_waldir()", "monitor") == "t"
    error = pg.run("SHOW primary_conninfo", "monitor", fail=True)
    assert error.strip() == ('ERROR:  permission denied to examine "primary_conninfo"\nDETAIL:  Only roles with privileges '
                             'of the "pg_read_all_settings" role may examine this parameter.'), error
    error = pg.run("SELECT count(*) FROM pg_ls_logdir()", "monitor", fail=True)
    assert error.startswith("ERROR:  permission denied for function pg_ls_logdir"), error
    error = replication_session(pg, "monitor", fail=True)
    assert "permission denied to start WAL sender" in error, error
    nologin = [role for role in policy["roles"] if role not in policy["login"]]
    for role in nologin:
        error = pg.run("SELECT session_user,current_user", role, fail=True)
        assert "not permitted to log in" in error, (role, error)
    print(f"journal-sessions: {len(policy['login']) - 1} actual TCP LOGIN (synchronous_commit on) + replicator walsender only "
          f"+ {len(nologin)} NOLOGIN rejections PASS", flush=True)


# 2-31: every acquisition form of the advisory functions, both overloads.
ACQUISITIONS = tuple(f"pg_{attempt}advisory{scope}_lock{shared}" for attempt in ("", "try_")
                     for scope in ("", "_xact") for shared in ("", "_shared"))
# Class 10601 in both overloads: (10601, 3) and the bigint whose high half is 10601.
ADVISORY_KEYS = ("10601, 3", str((10601 << 32) | 3))
LEADERS = {"lifecycle_leader_try": "journal_maint", "cleanup_leader_try": "journal_maint",
           "cleanup_leader_release": "journal_maint", "sampler_leader_try": "budget_sampler",
           "processing_leader_try": "worker_reader", "processing_leader_try_failover": "failover"}
CLEANUP_KEY = "l.locktype='advisory' AND l.classid=10601 AND l.objid=4 AND l.objsubid=2 AND l.granted"


def script(pg: Any, role: str, sql: str) -> tuple[str, list[str]]:
    """One actual LOGIN session that keeps going after an error: stdout and the error lines in order."""
    result = subprocess.run(pg.cluster.command(role, pg.name), input="\\set ON_ERROR_STOP 0\n\\set VERBOSITY verbose\n" + sql,
                            text=True, capture_output=True, timeout=35)
    assert result.returncode == 0, (role, result.stderr)
    return result.stdout.rstrip("\n"), [line for line in result.stderr.splitlines() if line.startswith("ERROR:")]


def advisory(pg: Any, policy: dict[str, Any]) -> None:
    """Direct advisory functions and the leader functions under the actual LOGIN roles."""
    direct = 0
    for role in session_roles(policy):
        calls = [(name, key) for name in ACQUISITIONS for key in ADVISORY_KEYS]
        allowed = [(name, key) for name, key in calls if role == "ingest_writer" and name == "pg_advisory_xact_lock" and "," not in key]
        # The second column marks a granted call: a void result prints an empty line otherwise.
        output, errors = script(pg, role, "".join(f"SELECT pg_catalog.{name}({key}), 'granted';\n" for name, key in calls))
        expected = [f"ERROR:  42501: permission denied for function {name}" for name, key in calls if (name, key) not in allowed]
        assert errors == expected, (role, errors)
        assert output.splitlines() == ["\tgranted"] * len(allowed), (role, output)
        direct += len(expected)
        # The matrix role x leader function: a foreign role is refused by the ACL.
        own = [name for name, holder in LEADERS.items() if holder == role]
        output, errors = script(pg, role, "".join(f"SELECT journal.{name}();\n" for name in LEADERS))
        # 4-08 R1: monitor has no USAGE on schema journal, so the schema refuses before the routine ACL.
        refusal = ("permission denied for function {name}" if role in policy["schema_usage"]
                   else "permission denied for schema journal")
        assert errors == [f"ERROR:  42501: {refusal.format(name=name)}" for name in LEADERS if name not in own], (role, errors)
        assert output.splitlines() == ["t"] * len(own), (role, output)
    leader_bodies(pg.clone("journal_advisory_bodies"), policy)
    idempotent_release(pg)
    assert pg.run("BEGIN; SELECT journal.lock_keys(ARRAY[1, 2]::bigint[]) IS NOT NULL; ROLLBACK", "ingest_writer").splitlines() == ["BEGIN", "t", "ROLLBACK"]
    print(f"journal-advisory: {direct} direct class 10601 acquisitions denied (42501) to {len(session_roles(policy))} LOGIN roles, "
          "only ingest_writer pg_advisory_xact_lock(bigint); leader functions only for their roles (ACL, then session_user); "
          "try/try/release frees the cleanup key; lock_keys PASS", flush=True)


def session_roles(policy: dict[str, Any]) -> list[str]:
    """LOGIN roles that open an ordinary session: all but replicator (walsender only, 4-08 R1)."""
    roles = [role for role in policy["login"] if role in policy["connect"]]
    assert sorted(set(policy["login"]) - set(roles)) == ["replicator"], roles
    return roles


def leader_bodies(pg: Any, policy: dict[str, Any]) -> None:
    """With a synthetic GRANT to every LOGIN role that may use schema journal the body refuses
    a foreign session_user, not the ACL (monitor and replicator have no schema USAGE)."""
    roles = [role for role in session_roles(policy) if role in policy["schema_usage"]]
    assert sorted(set(session_roles(policy)) - set(roles)) == ["monitor"], roles
    for name in LEADERS:
        pg.run(f"GRANT EXECUTE ON FUNCTION journal.{name}() TO {', '.join(roles)}")
    for role in roles:
        foreign = [name for name, holder in LEADERS.items() if holder != role]
        _, errors = script(pg, role, "".join(f"SELECT journal.{name}();\n" for name in foreign))
        assert errors == [f"ERROR:  42501: {name}: only {LEADERS[name]}" for name in foreign], (role, errors)


def idempotent_release(pg: Any) -> None:
    """try, try, release: one pg_locks row, then the key is free for a second session at once."""
    holder = subprocess.Popen(pg.cluster.command("journal_maint", pg.name), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True)
    assert holder.stdin is not None
    holder.stdin.write(
        "SELECT journal.cleanup_leader_try();\nSELECT journal.cleanup_leader_try();\n"
        f"SELECT count(*) FROM pg_catalog.pg_locks l WHERE {CLEANUP_KEY} AND l.pid = pg_catalog.pg_backend_pid();\n"
        "SELECT pg_catalog.pg_sleep(2.5);\nSELECT journal.cleanup_leader_release();\n"
        f"SELECT count(*) FROM pg_catalog.pg_locks l WHERE {CLEANUP_KEY};\nSELECT pg_catalog.pg_sleep(4);\n")
    holder.stdin.close()
    try:
        # Held twice by the holder: refused; released once: taken by this second session.
        for statement, taken in (("pg_sleep(2.5)", "f"), ("pg_sleep(4)", "t")):
            sleeping(pg, statement)
            assert pg.run("SELECT journal.cleanup_leader_try()", "journal_maint") == taken, statement
        output = holder.stdout.read() if holder.stdout else ""
        errors = holder.stderr.read() if holder.stderr else ""
        assert holder.wait(timeout=30) == 0, errors
    finally:
        if holder.poll() is None:
            holder.kill()
    assert output.splitlines() == ["t", "t", "1", "", "t", "0", ""], output


def sleeping(pg: Any, statement: str) -> None:
    deadline = time.monotonic() + 10
    while pg.run(f"SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename = 'journal_maint' AND state = 'active' AND query LIKE '%{statement}%'") != "1":
        assert time.monotonic() < deadline, f"journal_maint never reached {statement}"
        time.sleep(0.05)


def denied(pg: Any, sql: str) -> None:
    # A fresh transaction deliberately disables read-only: ACL must be the reason.
    error = pg.run("SET default_transaction_read_only=off; " + sql, "journal_operator", fail=True)
    assert "permission denied" in error and "read-only" not in error, error


def operator(pg: Any, policy: dict[str, Any]) -> None:
    pg.run("CREATE TABLE journal.operator_leaf PARTITION OF journal.event FOR VALUES FROM ('2026-01-01 00:00:00+00'::timestamptz) TO ('2026-01-02 00:00:00+00'::timestamptz); ALTER TABLE journal.operator_leaf OWNER TO journal_maint")
    pg.run("CREATE FUNCTION journal.operator_probe(integer) RETURNS integer LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,journal,pg_temp AS 'SELECT $1'; REVOKE ALL ON FUNCTION journal.operator_probe(integer) FROM PUBLIC; ALTER FUNCTION journal.operator_probe(integer) OWNER TO journal_owner")
    # The clone already has the production LOGIN, CONNECT and column ACLs.
    # A fixture-side grant would hide a missing migration permission.
    successes = negatives = 0
    assert pg.run("SELECT session_user,current_user", "journal_operator") == "journal_operator\tjournal_operator"
    for table, columns in policy["operator_select"].items():
        pg.run("SELECT " + ",".join(columns) + " FROM journal." + table + " LIMIT 0", "journal_operator")
        successes += 1
        actual = pg.run(f"SELECT attname FROM pg_attribute WHERE attrelid='journal.{table}'::regclass AND attnum>0 AND NOT attisdropped ORDER BY attnum").splitlines()
        forbidden = set(actual) - set(columns)
        for column in sorted(forbidden):
            denied(pg, f'SELECT "{column}" FROM journal.{table} LIMIT 0')
            negatives += 1
        if forbidden:
            denied(pg, f"SELECT * FROM journal.{table} LIMIT 0")
            negatives += 1
        else:
            pg.run(f"SELECT * FROM journal.{table} LIMIT 0", "journal_operator")
            successes += 1
    forbidden_tables = set(policy["tables"]) - set(policy["operator_select"])
    for table in sorted(forbidden_tables | {"operator_leaf"}):
        denied(pg, f"SELECT * FROM journal.{table} LIMIT 0")
        negatives += 1
    for table in sorted(policy["tables"]):
        columns = pg.run(f"SELECT attname,attidentity FROM pg_attribute WHERE attrelid='journal.{table}'::regclass AND attnum>0 AND NOT attisdropped ORDER BY attnum").splitlines()
        for entry in columns:
            column, identity = entry.split("\t")
            # A constant needs no SELECT; DEFAULT avoids GENERATED ALWAYS
            # rewrite errors before ACL checks. WHERE false avoids row checks.
            value = "DEFAULT" if identity else "NULL"
            denied(pg, f'UPDATE journal.{table} SET "{column}"={value} WHERE false')
            negatives += 1
        for sql in (f"INSERT INTO journal.{table} DEFAULT VALUES", f"DELETE FROM journal.{table} WHERE false", f"TRUNCATE journal.{table}"):
            denied(pg, sql)
            negatives += 1
    for sql in ("UPDATE journal.journal_meta SET maint_pause_reason='fixture' WHERE false", "SELECT journal.operator_probe(1)", "SELECT nextval('journal.event_seq')", "SELECT setval('journal.event_seq',101)", "CREATE TABLE journal.operator_escape(x integer)", "CREATE TEMP TABLE operator_escape(x integer)"):
        denied(pg, sql)
        negatives += 1
    for role in policy["roles"]:
        if role != "journal_operator":
            denied(pg, "SET ROLE " + role)
            negatives += 1
    for role in ("pg_monitor", "pg_read_all_data", "pg_read_all_stats", "pg_read_server_files", "pg_write_server_files", "pg_execute_server_program"):
        denied(pg, "SET ROLE " + role)
        negatives += 1
    assert successes >= 7 and negatives > 90
    print(f"journal-operator: migrated SELECT {successes} positive/{negatives} denied actual LOGIN; read-only disabled for ACL negatives PASS", flush=True)


def accepted(pg: Any, sql: str) -> None:
    pg.run("BEGIN; " + sql + "; ROLLBACK")


def rejected(pg: Any, sql: str, constraint: str, *, sqlstate: str = "23514") -> None:
    # psql verbosity is session-local; server logging defaults stay unchanged.
    error = pg.run("\\set VERBOSITY verbose\nBEGIN; " + sql + "; ROLLBACK", fail=True)
    assert re.search(rf"^ERROR:\s+{re.escape(sqlstate)}:", error, re.MULTILINE), error
    kind = {"23514": "check", "23505": "unique"}[sqlstate]
    assert f'{kind} constraint "{constraint}"' in error, error
    # This helper is used only in the disposable DDL clone. Removing exactly the
    # intended constraint must make the same SQL succeed, proving that types,
    # NOT NULL, uniqueness and every other CHECK remain valid. Both DDL and DML
    # roll back; the original constraint is present for the next fixture.
    tables = {table for table in re.findall(r"INSERT INTO journal\.(\w+)[ (]", sql)
              if re.fullmatch(re.escape(table) + r"_[a-z0-9_]+", constraint)}
    assert len(tables) == 1, f"constraint must name exactly one inserted journal table: {constraint}"
    table = next(iter(tables))
    accepted(pg, f'ALTER TABLE journal."{table}" DROP CONSTRAINT "{constraint}"; ' + sql)


def ddl(pg: Any) -> None:
    origin = f"{DATASET},{ACTIVATION},1"
    # No invented bootstrap data in the migration itself.
    assert pg.run("SELECT (SELECT count(*) FROM journal.journal_meta)+(SELECT count(*) FROM journal.journal_cursor)+(SELECT count(*) FROM journal.budget_snapshot)") == "0"
    paired = {
        "worker_restart": ("dataset_id,activation_id,epoch,txid,seq,restarts,updated_at", lambda t, s: f"{origin},{t},{s},0,now()"),
        "ledger_position": ("dataset_id,activation_id,epoch,txid,seq,at", lambda t, s: f"{origin},{t},{s},now()"),
        "ledger_position_history": ("dataset_id,activation_id,epoch,txid,seq,at", lambda t, s: f"{origin},{t},{s},now()"),
        "sampler_cursor": ("dataset_id,activation_id,epoch,txid,seq", lambda t, s: f"{origin},{t},{s}"),
    }
    for table, (columns, values) in paired.items():
        for txid, seq in (("NULL", "NULL"), (TXID, "101"), (TXID, str(MIN_I64)), (TXID, str(MAX_I64))):
            accepted(pg, f"INSERT INTO journal.{table} ({columns}) VALUES ({values(txid, seq)})")
        for txid, seq in (("NULL", "101"), (TXID, "NULL")):
            rejected(pg, f"INSERT INTO journal.{table} ({columns}) VALUES ({values(txid, seq)})", f"{table}_position_pair_check")
    cursor = f"INSERT INTO journal.journal_cursor(dataset_id,activation_id,epoch,txid,seq,certificate_kind,timestamp_state,accepted_at,closed_h) VALUES ({origin},{{txid}},{{seq}},{{kind}},{{state}},{{at}},{{h}})"
    accepted(pg, cursor.format(txid="NULL", seq="NULL", kind="'bootstrap'", state="'bottom'", at="NULL", h="NULL"))
    accepted(pg, cursor.format(txid=TXID, seq="101", kind="'processed'", state="'known'", at="now()", h=CLOSED_H))
    accepted(pg, cursor.format(txid=TXID, seq="101", kind="'processed'", state="'restored_missing'", at="NULL", h=CLOSED_H))
    for txid, seq in (("NULL", "101"), (TXID, "NULL")):
        # Keep timestamp provenance valid so only the tuple-pair CHECK fails.
        state, at = ("'bottom'", "NULL") if txid == "NULL" else ("'known'", "now()")
        rejected(pg, cursor.format(txid=txid, seq=seq, kind="'processed'", state=state, at=at, h=CLOSED_H), "journal_cursor_position_pair_check")
    highwater = f"INSERT INTO journal.processing_highwater(dataset_id,origin_activation_id,epoch,txid,seq,closed_h,cycle_id,exposure_state) VALUES ({origin},{{txid}},{{seq}},{{h}},{OPERATION},'known_clear')"
    accepted(pg, highwater.format(txid="NULL", seq="NULL", h="NULL"))
    accepted(pg, highwater.format(txid=TXID, seq="101", h=CLOSED_H))
    for txid, seq in (("NULL", "101"), (TXID, "NULL")):
        rejected(pg, highwater.format(txid=txid, seq=seq, h=CLOSED_H), "processing_highwater_position_pair_check")
    tuple_pairs(pg)
    first_event(pg)
    seed(pg)
    signed(pg)
    readback_phases(pg)
    print("journal-ddl: known-origin worker/ledger/sampler/H bottom+first101, partial NULL rejects, seed provenance, signed INT64 PASS", flush=True)


def tuple_pairs(pg: Any) -> None:
    lineage_columns = "dataset_id,parent_activation_id,child_activation_id,assignment_id,operation_id,parent_generation,child_generation,system_identifier,parent_timeline,child_timeline,fork_lsn,surviving_bottom,surviving_txid,surviving_seq,receipt_id,coverage_id,coverage_bytes,coverage_rows,receipt_sha256,coverage_sha256,target_slot,target_incarnation,coverage_kind,certificate_kind,closed_h"
    lineage = f"INSERT INTO journal.generation_lineage({lineage_columns}) VALUES ({DATASET},{ACTIVATION},{OTHER},{OPERATION},{OPERATION},1,2,1,1,2,'0/1',{{bottom}},{{txid}},{{seq}},{OTHER},{OTHER},0,0,{HASH},{HASH},'slot_b',{OTHER},'monotone_highwater_suffix',{{certificate}},{{closed_h}})"
    accepted(pg, lineage.format(bottom="true", txid="NULL", seq="NULL", certificate="'bootstrap'", closed_h="NULL"))
    accepted(pg, lineage.format(bottom="false", txid=TXID, seq="101", certificate="'monotone_processed'", closed_h=CLOSED_H))
    for txid, seq in ((TXID, "NULL"), ("NULL", "101")):
        # Match the bottom flag to txid to isolate the tuple-pair CHECK.
        bottom = "true" if txid == "NULL" else "false"
        rejected(pg, lineage.format(bottom=bottom, txid=txid, seq=seq, certificate="'monotone_processed'", closed_h=CLOSED_H), "generation_lineage_surviving_pair_check")
    exposure = f"INSERT INTO journal.processing_highwater(dataset_id,origin_activation_id,epoch,cycle_id,exposure_state,exposure_dataset_id,exposure_activation_id,exposure_epoch,exposure_txid,exposure_seq) VALUES ({DATASET},{ACTIVATION},1,{OPERATION},'known_clear',{DATASET},{ACTIVATION},1,{{txid}},{{seq}})"
    for txid, seq in (("NULL", "NULL"), (TXID, "101")):
        accepted(pg, exposure.format(txid=txid, seq=seq))
    for txid, seq in ((TXID, "NULL"), ("NULL", "101")):
        rejected(pg, exposure.format(txid=txid, seq=seq), "processing_highwater_exposure_pair_check")
    cursor = f"INSERT INTO journal.journal_cursor(dataset_id,activation_id,epoch,certificate_kind,timestamp_state,last_cycle_id,input_sha256) VALUES ({DATASET},{ACTIVATION},1,'bootstrap','bottom',{{cycle}},{{hash}})"
    accepted(pg, cursor.format(cycle=OPERATION, hash=HASH))
    rejected(pg, cursor.format(cycle="NULL", hash=HASH), "journal_cursor_cycle_input_pair_check")
    rejected(pg, cursor.format(cycle=OPERATION, hash="NULL"), "journal_cursor_cycle_input_pair_check")
    continuity = f"INSERT INTO journal.processing_highwater(dataset_id,origin_activation_id,epoch,cycle_id,exposure_state,exposure_continuity_id,exposure_continuity_sha256) VALUES ({DATASET},{ACTIVATION},1,{OPERATION},'known_clear',{{cycle}},{{hash}})"
    accepted(pg, continuity.format(cycle=OPERATION, hash=HASH))
    rejected(pg, continuity.format(cycle="NULL", hash=HASH), "processing_highwater_continuity_pair_check")
    rejected(pg, continuity.format(cycle=OPERATION, hash="NULL"), "processing_highwater_continuity_pair_check")


def first_event(pg: Any) -> None:
    # Identity allocation may have gaps before the first committed event.
    # No 0/100 sentinel or assumed first seq=1 may block the proven bottom.
    pg.run("CREATE TABLE journal.first_event_leaf PARTITION OF journal.event FOR VALUES FROM ('2026-01-01 00:00:00+00'::timestamptz) TO ('2026-01-02 00:00:00+00'::timestamptz)")
    pg.run("ALTER TABLE journal.first_event_leaf ALTER COLUMN payload SET STATISTICS 0; ALTER TABLE journal.first_event_leaf ALTER COLUMN event_id SET STATISTICS 0")
    assert pg.run("SELECT last_value,is_called FROM journal.event_seq") == "1\tf"
    allocated = pg.run("SELECT nextval('journal.event_seq') FROM generate_series(1,100)")
    assert allocated.splitlines() == [str(value) for value in range(1, 101)], allocated
    origin = f"{DATASET},{ACTIVATION},1"
    pg.run(f"BEGIN; INSERT INTO journal.journal_cursor(dataset_id,activation_id,epoch,certificate_kind,timestamp_state) VALUES ({origin},'bootstrap','bottom'); INSERT INTO journal.ledger_position(dataset_id,activation_id,epoch,at) VALUES ({origin},now()); INSERT INTO journal.sampler_cursor(dataset_id,activation_id,epoch) VALUES ({origin}); COMMIT")
    seq = pg.run(f"INSERT INTO journal.event(accepted_at,organization_id,project_id,environment_id,env_kind,source_class,bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload) VALUES ('2026-01-01 00:00Z',{DATASET},{OTHER},{ACTIVATION},1,1,1,'fixture-event-101',1,'2026-01-01',1,1,1,1,0,122,false,false,false,decode('7b7d','hex')) RETURNING seq,payload_format")
    assert seq.splitlines()[0] == "101\t1", seq
    pg.run("BEGIN; UPDATE journal.journal_cursor SET txid=e.txid,seq=e.seq,certificate_kind='processed',timestamp_state='known',accepted_at=e.accepted_at,closed_h=pg_snapshot_xmax(pg_current_snapshot()) FROM journal.event e; UPDATE journal.ledger_position SET txid=e.txid,seq=e.seq FROM journal.event e; UPDATE journal.sampler_cursor SET txid=e.txid,seq=e.seq FROM journal.event e; COMMIT")
    assert pg.run("SELECT j.seq,l.seq,s.seq FROM journal.journal_cursor j CROSS JOIN journal.ledger_position l CROSS JOIN journal.sampler_cursor s") == "101\t101\t101"
    # Later independent DDL checks still start without persisted fixture rows.
    pg.run("TRUNCATE journal.journal_cursor,journal.ledger_position,journal.sampler_cursor")


def seed(pg: Any) -> None:
    base = "scope,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,written_at"
    values = "'global',0,0,0,0,0,0,0,'synchronous',0,0,now()"
    accepted(pg, f"INSERT INTO journal.budget_snapshot({base}) VALUES ({values})")
    # 2-38: the window belongs to a quota row and to no other scope.
    rejected(pg, f"INSERT INTO journal.budget_snapshot({base},window_start) VALUES ({values},'2026-11-01 00:00Z')",
             "budget_snapshot_window_start_scope_check")
    fields = "seed_op_id,seed_phase,seed_target_dataset_id,seed_target_activation_id,seed_target_epoch,seed_old_source_sha256,seed_input_sha256,seed_cut_dataset_id,seed_cut_activation_id,seed_cut_epoch,seed_cut_txid,seed_cut_seq,ledger_final_receipt_id,seeded_epoch"

    def insert(phase: str, txid: str, seq: str, epoch: str = "2") -> str:
        body = f"{OPERATION},'{phase}',{DATASET},{OTHER},2,{HASH},{HASH},{DATASET},{ACTIVATION},1,{txid},{seq},{OTHER},{epoch}"
        return f"INSERT INTO journal.budget_snapshot({base},{fields}) VALUES ({values},{body})"

    # A verified bottom is a seed with complete proof, even with no organizations.
    accepted(pg, insert("verified", "NULL", "NULL"))
    accepted(pg, insert("verified", TXID, "101"))
    # DDL preserves well-shaped stale cuts; producer/restore validates semantics.
    accepted(pg, insert("final_staged", TXID, "101", "1"))
    accepted(pg, insert("final_staged", "NULL", "NULL", "1"))
    held = f"{OPERATION},'held_old_source',{DATASET},{OTHER},2,{HASH},NULL,NULL,NULL,NULL,NULL,NULL,NULL,1"
    accepted(pg, f"INSERT INTO journal.budget_snapshot({base},{fields}) VALUES ({values},{held})")
    for txid, seq in ((TXID, "NULL"), ("NULL", "101")):
        rejected(pg, insert("verified", txid, seq), "budget_snapshot_seed_cut_pair_check")
    for column in ("seed_op_id", "seed_input_sha256", "seed_cut_dataset_id", "seed_cut_activation_id", "seed_cut_epoch", "ledger_final_receipt_id"):
        rejected(pg, insert("verified", "NULL", "NULL") + f"; UPDATE journal.budget_snapshot SET {column}=NULL", "budget_snapshot_seed_state_check")
    rejected(pg, insert("verified", "NULL", "NULL", "1"), "budget_snapshot_seed_state_check")
    accepted(pg, f"INSERT INTO journal.budget_snapshot({base},seeded_epoch) VALUES ({values},1)")


def signed(pg: Any) -> None:
    assert pg.run(f"SELECT '{MIN_I64}'::bigint,'{MAX_I64}'::bigint") == f"{MIN_I64}\t{MAX_I64}"
    # Explicit SQL mappings are independent of the migration's manifest generator.
    expected = {"event": ["seq", "generation"], "worker_restart": ["seq"], "journal_cursor": ["seq", "registry_seq"], "processing_highwater": ["seq", "exposure_seq"], "ledger_position": ["seq"], "ledger_position_history": ["seq"], "sampler_cursor": ["seq"], "budget_snapshot": ["seed_cut_seq", "window_count"], "quota_usage": ["count"], "org_processed_bytes": ["bytes"], "org_accepted_bytes": ["bytes"], "key_usage": ["keys"], "guard_disk": ["free_bytes"]}
    mappings = pg.run("SELECT c.relname,a.attname FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid WHERE c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped AND a.atttypid='bigint'::regtype ORDER BY 1,2").splitlines()
    actual = {tuple(row.split("\t")) for row in mappings}
    required = {(table, column) for table, columns in expected.items() for column in columns}
    assert required <= actual, required - actual
    # Populate typed composite records to test every BIGINT SQL mapping without
    # conflating signed representation with nonnegative per-column domains.
    expressions = [f"SELECT '{table}.{column}',(jsonb_populate_record(NULL::journal.{table},jsonb_build_object('{column}','{MIN_I64}'))).{column},(jsonb_populate_record(NULL::journal.{table},jsonb_build_object('{column}','{MAX_I64}'))).{column}" for table, column in sorted(actual)]
    roundtrips = pg.run(" UNION ALL ".join(expressions)).splitlines()
    assert len(roundtrips) == len(actual) and all(row.endswith(f"\t{MIN_I64}\t{MAX_I64}") for row in roundtrips), roundtrips
    quota = f"INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ({DATASET},{OTHER},1,1,1,'2026-01-01 00:00Z',{{count}})"
    accepted(pg, quota.format(count=MAX_I64))
    rejected(pg, quota.format(count=-1), "quota_usage_count_check")
    accepted(pg, f"INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count,seeded) VALUES ({DATASET},{OTHER},1,1,1,'2026-01-01 00:00Z',{MIN_I64},true)")
    # Signed quota adjustments survive the SQL mapping while hourly source stays >=0.
    grid = (f"INSERT INTO journal.budget_snapshot(scope,organization_id,env_kind,source_class,bill_class,window_count,{{columns}}unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,written_at) VALUES ('quota',{DATASET},1,1,1,{MIN_I64},{{values}}0,0,0,0,0,0,0,'synchronous',0,0,now())")
    accepted(pg, grid.format(columns="window_start,", values="'2026-11-01 00:00Z',"))
    rejected(pg, grid.format(columns="", values=""), "budget_snapshot_window_start_scope_check")


def readback_phases(pg: Any) -> None:
    # Shape-only DDL evidence: real capture/inventory/readback is owned by S5.
    manifest = f"INSERT INTO journal.readback_manifest VALUES ({OPERATION},{DATASET},{ACTIVATION},1,2,1,{HASH},now(),now(),now())"
    columns = "record_id,operation_id,manifest_sha256,phase,node_slot,node_incarnation,result,at"
    pending = f"INSERT INTO journal.readback_phase({columns}) VALUES ({OPERATION},{OPERATION},{HASH},'primary_readback','slot_a',{ACTIVATION},'unknown',now())"
    passed = f"INSERT INTO journal.readback_phase({columns}) VALUES ({OTHER},{OPERATION},{HASH},'primary_readback','slot_a',{ACTIVATION},'pass',now())"
    accepted(pg, manifest + ";" + pending + ";" + passed)
    rejected(pg, manifest + ";" + pending + ";" + pending, "readback_phase_pkey", sqlstate="23505")
    print("journal-readback-ddl: append observations for same operation/phase/node; duplicate record_id denied PASS", flush=True)
