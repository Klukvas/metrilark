"""Exact auth SQL catalog and finite single-relation access classification.

This is not a general SQL parser: source must equal a reviewed literal entry.
Unknown SQL, identifiers, aliases, relations and constructors fail closed. The
native role suite independently exercises the actual statements and denied reads.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CATALOG = ROOT / "scripts/ci/cp_auth_queries.json"
FUNCTIONS = {
    "now",
    "date_trunc",
    "to_timestamp",
    "least",
    "hashtextextended",
    "pg_advisory_xact_lock",
    "pg_try_advisory_lock",
    "registration_request_expire",
    "pg_is_in_recovery",
    "current_setting",
    # `id=ANY($1)`: one bound uuid[] instead of a statement per row (1-05).
    "any",
}
WORDS = set(
    "timestamptz select from public where and or is not null in for update set delete insert into values returning on conflict do nothing order by asc desc distinct limit interval array case when then else end as server_now acquired no key skip locked".split()
)
FUNCTION_SQL = {
    "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
    "SET LOCAL lock_timeout = '1s'",
    "SET LOCAL statement_timeout = '5s'",
    "SELECT pg_advisory_xact_lock($1,$2)",
    "SELECT pg_advisory_xact_lock(hashtextextended($1,10404))",
    "SELECT pg_try_advisory_lock($1) AS acquired",
    "SELECT public.salt_leader_try() AS acquired",
    "SELECT public.salt_leader_release()",
    "SELECT public.backend_key_touch($1,$2)",
    "SELECT public.ingest_outcome_report($1,$2::public.ingest_outcome_hourly_input[],$3::public.ingest_outcome_last_input[])",
    "SELECT public.sdk_seen_report($1,$2::public.sdk_seen_input[])",
    "SELECT token_id, status FROM public.diagnostic_token_lookup($1,$2,$3,$4)",
    "SELECT public.diagnostic_token_reserve($1,$2,$3,$4,$5)",
    "SELECT public.diagnostic_token_outcome($1,$2,$3)",
    "SELECT certificate_id,certificate_sha256,dataset_id,activation_id,epoch,txid,seq,sealed_until,certificate_txid,certificate_seq,processed_until,ordinary_until,floor_p,continuity_id,snapshot_sha256 FROM public.ledger_recovery_seal()",
    "SELECT public.ledger_record_ordinary_seal($1) AS certificate_id",
    # 3-03 S7: the ten-year horizon is the database's own, as in the body.
    "SELECT public.ledger_expire(now() - interval '10 years')",
    "SELECT now() AS server_now",
    "SELECT now() AS server_now, (now() AT TIME ZONE $1)::date AS local_date, (((now() AT TIME ZONE $1)::date + 1)::timestamp AT TIME ZONE $1) AS next_midnight",
    "SELECT public.registration_request_expire($1)",
    # 4-04 S6: a `resumed` webhook clears the deletion job's flag (ADR-0007 п. 6).
    "SELECT public.lifecycle_subscription_resumed($1,$2)",
    "SELECT public.usage_adjustment_insert($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) AS adjustment_id",
    "SELECT pg_is_in_recovery() AS recovery,current_setting('transaction_read_only') AS read_only",
    # 1-05 transitions and account deletion: only through the ready functions.
    "SELECT deletion_job_id,lifecycle_seq,purge_after FROM public.lifecycle_schedule('organization',$1,$2)",
    "SELECT deletion_job_id,lifecycle_seq,purge_after FROM public.lifecycle_schedule('project',$1,$2)",
    "SELECT deletion_job_id,registry_seq FROM public.property_keys_delete_request($1,$2,$3)",
    "SELECT public.lifecycle_cancel($1,$2) AS lifecycle_seq",
    "SELECT public.lifecycle_cancel_failed($1,$2)",
    "SELECT public.account_delete_request($1)",
    "SELECT public.registry_flag_mail($1, $2)",
    # 4-06 S2: the only read of export.enc_identity (owner approval 2026-12-16).
    "SELECT public.export_open($1,$2) AS identity",
    # 4-06 S3: the runner moves jobs only through these (owner approval 2026-12-16).
    "SELECT public.lifecycle_fence($1) AS registry_seq",
    "SELECT public.lifecycle_advance($1,$2) AS lifecycle_seq",
    "SELECT public.lifecycle_cancel_from_copy($1,$2,$3)",
    # 4-06 S6: the operator CLI cancels and break-glass fences only through these.
    "SELECT public.lifecycle_cancel_operator($1,$2) AS lifecycle_seq",
    "SELECT public.lifecycle_fence_break_glass('project',$1,$2) AS registry_seq",
    "SELECT public.lifecycle_fence_break_glass('organization',$1,$2) AS registry_seq",
    # 4-07 S3: restore, failover and reconcile change state only through these
    # (owner approval 2026-12-16, R-1); cp_failover and cp_restore by path.
    "SELECT public.ledger_set_epoch($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    "SELECT public.deletion_registry_restore($1,$2)",
    "SELECT public.lifecycle_reconcile_apply($1,$2,$3,$4,$5,$6,$7)",
    "SELECT public.salt_restore_check($1)",
    "SELECT public.export_keys_shred($1) AS shredded",
    "SELECT public.backend_key_metadata_cleared($1) AS cleared",
    # R-22 addition 2026-12-20: tokens and letters of a purged organization's invitations.
    "SELECT public.invitation_mail_purge($1) AS removed",
    "SELECT export_id,key_present FROM public.export_keys_left($1,$2)",
    "SELECT public.account_delete_reapply($1)",
    "SELECT public.restore_notify($1)",
    "SELECT public.ledger_restore_gap($1,$2,$3,$4,$5,$6,$7) AS adjustment_id",
    "SELECT inserted, skipped FROM public.ledger_archive_load($1,$2,$3)",
    # 4-07 S11: the orphan rule of registry reconcile (owner approval R-4).
    "SELECT public.registry_orphan_insert($1,$2) AS registry_seq",
    # 4-07 R-16: the registry sequence floor of reconcile (delegated 2026-12-19).
    "SELECT public.deletion_registry_seq_floor($1) AS registry_seq",
}


# The session join in 1-04: a coherent primary session/user/hold snapshot.
# Its exact literal and fixed per-relation accesses are reviewed as one form;
# this does not introduce arbitrary join/alias/subquery grammar.
SESSION_VIEW_SQL = "/*cp:auth_session_view*/ SELECT public.auth_session.public_id,public.auth_session.user_id,public.auth_session.created_at,public.auth_session.idle_expires_at,public.auth_session.absolute_expires_at,public.auth_session.reauth_at,public.user.email,public.user.name,public.user.created_at AS user_created_at,public.user.authz_version,public.user.trial_used_at,public.user.email_change_seq FROM public.auth_session JOIN public.user ON public.user.id=public.auth_session.user_id LEFT JOIN public.registry_hold ON public.registry_hold.user_id=public.user.id AND public.registry_hold.kind='user' AND public.registry_hold.confirmed_at IS NULL AND public.registry_hold.voided_at IS NULL WHERE public.auth_session.id_hash=$1 AND public.auth_session.revoked_at IS NULL AND public.auth_session.idle_expires_at>now() AND public.auth_session.absolute_expires_at>now() AND public.user.state='active' AND public.registry_hold.user_id IS NULL"
SESSION_VIEW_ACCESS = {
    "auth_session": [
        "public_id",
        "user_id",
        "created_at",
        "idle_expires_at",
        "absolute_expires_at",
        "reauth_at",
        "id_hash",
        "revoked_at",
    ],
    "user": ["id", "email", "name", "created_at", "authz_version", "state", "trial_used_at", "email_change_seq"],
    "registry_hold": ["user_id", "kind", "confirmed_at", "voided_at"],
}


# The pending flag reads only the request window (консилиум 1-17Б-2).
EMAIL_CHANGE_PENDING_SQL = "/*cp:auth_email_change_pending*/ SELECT id FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.confirm' AND email_change_seq=$2 AND created_at+interval '1 hour'>now() LIMIT 1"


def assignment_access(assignments: str) -> tuple[set[str], str]:
    # Split only top-level assignments; commas inside calls, arrays and strings
    # belong to RHS expressions. Tuple targets need a separate reviewed grammar.
    masked = re.sub(r"'(?:[^']|'')*'", lambda match: " " * len(match.group()), assignments)
    depth, start = 0, 0
    parts = []
    for index, char in enumerate(masked):
        depth += (char in "([") - (char in ")]")
        if depth < 0:
            raise ValueError("unbalanced auth assignment expression")
        if char == "," and depth == 0:
            parts.append(assignments[start:index])
            start = index + 1
    if depth:
        raise ValueError("unbalanced auth assignment expression")
    parts.append(assignments[start:])
    targets, expressions = set(), []
    for part in parts:
        match = re.fullmatch(r"\s*([a-z_][a-z_0-9]*)\s*=(.+)", part)
        if match is None:
            raise ValueError("auth UPDATE requires simple column assignments")
        targets.add(match[1])
        expressions.append(match[2])
    return targets, ",".join(expressions)


def classify(sql: str, schema: dict) -> dict:
    clean = re.sub(r"^/\*cp:[a-z_]+\*/ ", "", sql)
    if clean == "VACUUM public.visitor_salt":
        return {"table": "visitor_salt", "operation": "VACUUM", "reads": [], "writes": []}
    if clean == "SELECT relpersistence FROM pg_catalog.pg_class WHERE relname=$1 AND relnamespace='public'::regnamespace":
        return {"table": None, "operation": "EXECUTE", "reads": [], "writes": []}
    if sql == SESSION_VIEW_SQL:
        return {
            "table": None,
            "operation": "JOIN_SELECT",
            "reads": [],
            "writes": [],
            "relations": SESSION_VIEW_ACCESS,
        }

    clean = re.sub(r"^/\*cp:[a-z_]+\*/ ", "", sql)
    if clean in FUNCTION_SQL:
        return {"table": None, "operation": "EXECUTE", "reads": [], "writes": []}
    match = re.match(
        r"(SELECT .*? FROM|UPDATE|INSERT INTO|DELETE FROM) public\.([a-z_]+)(.*)\Z",
        clean,
    )
    if match is None or match[2] not in schema:
        raise ValueError("auth SQL outside finite single-relation forms")
    table, tail = match[2], match[3]
    operation = clean.split()[0]
    known = set(schema[table]["columns"])
    # Consume strings and parameters before inspecting all identifier tokens.
    whitespace_form = re.sub(r"'(?:[^']|'')*'", "'literal'", clean)
    if re.search(r"\s{2,}|[\t\r\n\f\v]", whitespace_form):
        raise ValueError("auth SQL requires canonical single-space whitespace")
    masked = re.sub(r"'(?:[^']|'')*'|\$[1-9][0-9]*", " ", clean)
    identifiers = set(re.findall(r"\b[a-z_][a-z_0-9]*\b", masked.lower()))
    structural = WORDS - known - FUNCTIONS - {"public", "interval", "timestamptz", "server_now", "acquired"}
    if any(token.lower() in structural and token != token.upper() for token in re.findall(r"\b[a-zA-Z_][a-zA-Z_0-9]*\b", masked)):
        raise ValueError("auth SQL requires canonical uppercase keywords")
    if identifiers - known - WORDS - FUNCTIONS - {table}:
        raise ValueError("unknown auth SQL identifier/relation/alias")
    if "*" in masked:
        raise ValueError("wildcards are outside explicit column inventory")
    if re.search(r"\b(join|with|union|execute|copy)\b|;|--", masked, re.I):
        raise ValueError("auth SQL contains additional execution form")
    if operation == "SELECT" and not tail.startswith(" WHERE"):
        raise ValueError("relation alias or unbounded auth SELECT")
    if len(re.findall(r"\b" + table + r"\b", re.sub(r"\b" + table + r"\.[a-z_]+", " ", masked.lower()))) != 1:
        raise ValueError("whole-row or repeated relation reference")
    writes: set[str] = set()
    reads = identifiers & known
    access_text = tail
    if operation == "INSERT":
        columns = re.match(r" \(([a-z_0-9,]+)\) VALUES ", tail)
        if columns is None:
            raise ValueError("auth INSERT requires explicit simple columns")
        writes = set(columns[1].split(","))
        access_text = tail[columns.end():]
    if operation == "INSERT" and re.search(r"\b(?:ON|CONFLICT|DO|UPDATE)\b", masked):
        conflict = re.search(
            r" ON CONFLICT \([a-z_0-9,]+\)(?: WHERE .+)? DO (?:NOTHING(?: RETURNING .+)?|UPDATE SET .+)\Z",
            clean,
        )
        if conflict is None:
            raise ValueError("auth upsert requires canonical conflict/assignment form")
    update_writes: set[str] = set()
    if operation == "UPDATE" or " DO UPDATE SET " in clean:
        assignments = (
            clean.split(" SET ", 1)[1].split(" WHERE ", 1)[0].split(" RETURNING ", 1)[0]
        )
        targets, expressions = assignment_access(assignments)
        if operation == "UPDATE":
            writes |= targets
        else:
            update_writes = targets
        access_text = access_text.replace(assignments, expressions, 1)
    if operation in {"INSERT", "UPDATE"}:
        access_masked = re.sub(r"'(?:[^']|'')*'|\$[1-9][0-9]*", " ", access_text)
        reads = set(re.findall(r"\b[a-z_][a-z_0-9]*\b", access_masked.lower())) & known
    if not (writes | update_writes) <= known:
        raise ValueError("unknown auth write column")
    extra = {}
    if update_writes:
        extra["update_writes"] = sorted(update_writes)
    return {
        **extra,
        "table": table,
        "operation": operation,
        "reads": sorted(reads),
        "writes": sorted(writes),
    }


# Owner of a query literal by its source module, first match wins. 4-06 S3
# (D-1): the CP SQL of the deletion runner lives in
# crates/storage/src/deletion_runner/. 4-07 S3 (D-1): the restore roles own
# their two directories of crates/ops/, ahead of the operator CLI's prefix.
PATH_ROLES = (
    (lambda path: path.startswith("crates/ops/src/restore/cp_failover/"), "cp_failover"),
    (lambda path: path.startswith("crates/ops/src/restore/cp_restore/"), "cp_restore"),
    (lambda path: path == "crates/storage/src/janitor.rs", "cp_janitor"),
    (lambda path: path == "crates/storage/src/operator.rs" or path.startswith("crates/ops/"), "cp_operator_cli"),
    (lambda path: path == "crates/ingestion/src/pg_control.rs", "cp_ingest"),
    (lambda path: path == "crates/ingestion/src/salt.rs", "salt_rotator"),
    (lambda path: path.startswith("crates/processing/"), "cp_collector"),
    (lambda path: path.startswith("crates/metering/"), "ledger_writer"),
    (lambda path: path.startswith("crates/storage/src/deletion_runner/"), "cp_deletion_runner"),
)


def path_role(path: str) -> str:
    return next((role for matches, role in PATH_ROLES if matches(path)), "cp_api")


def check(
    queries: list, baseline: list, policy: dict, manifest: dict, grants: set
) -> None:
    entries = json.loads(CATALOG.read_text())
    schema = {name: dict(item) for name, item in manifest["tables"].items()}
    for views in policy.get("view_grants", {}).values():
        for view, columns in views.items():
            schema.setdefault(view, {"columns": {column: "text" for column in columns}})
    manifest = {**manifest, "tables": schema}
    expected = sorted(baseline + [(item["path"], item["sql"]) for item in entries])
    if queries != expected:
        raise ValueError("SQLx literal inventory differs from exact auth catalog")
    for item in entries:
        actual = classify(item["sql"], manifest["tables"])
        if actual != item["access"]:
            raise ValueError(f"{item['name']}: auth access classification differs from inventory: {actual}")
        role = item["role"]
        expected_role = path_role(item["path"])
        name = re.match(r"/\*cp:([a-z_]+)\*/", item["sql"])
        if role != expected_role or name is None or name[1] != item["name"]:
            raise ValueError(
                "auth query role/name differs from source module ownership"
            )
        if role not in policy["login_roles"]:
            raise ValueError("unknown auth query role")
        check_access(actual, role, item["sql"], policy, grants)
    print(
        f"cp-auth-sql: {len(entries)} exact literals / role+operation+column inventory PASS"
    )


def check_access(actual: dict, role: str, sql: str, policy: dict, grants: set) -> None:
    table, operation = actual["table"], actual["operation"]
    if operation == "JOIN_SELECT":
        for relation, columns in actual["relations"].items():
            for column in columns:
                if (role, relation, "SELECT", column) not in grants:
                    raise ValueError("joined auth query has denied SELECT")
        if role != "cp_api":
            raise ValueError("session snapshot requires API identity")
        return
    if operation == "VACUUM":
        if role != "salt_rotator" or table != "visitor_salt":
            raise ValueError("VACUUM is only salt_rotator on visitor_salt")
        return
    if table is None:
        if "registration_request_expire" in sql and role != "cp_janitor":
            raise ValueError("expiry requires dedicated janitor")
        return
    for column in actual["reads"]:
        if (role, table, "SELECT", column) not in grants:
            raise ValueError("auth query has denied SELECT")
    for column in actual["writes"]:
        privilege = "INSERT" if operation == "INSERT" else "UPDATE"
        if (role, table, privilege, column) not in grants:
            raise ValueError("auth query has denied write")
    if operation == "DELETE" and (role, table, "DELETE", "*") not in grants:
        raise ValueError("auth query has denied DELETE")
    for column in {"id_hash", "token_hash"} & set(actual["reads"]):
        if operation not in {"SELECT", "UPDATE"} or " WHERE " not in sql:
            raise ValueError("hash read outside affirmative lookup")
        predicate = (
            sql
            .split(" WHERE ", 1)[1]
            .split(" FOR ", 1)[0]
            .split(" RETURNING ", 1)[0]
        )
        clean = re.sub(r"/\*.*?\*/|'(?:[^']|'')*'", " ", sql)
        if (
            len(re.findall(r"\b" + column + r"\b", clean, re.I)) != 1
            or not re.match(column + r"=\$[1-9][0-9]*(?: AND |$)", predicate, re.I)
            or re.search(r"\b(?:OR|NOT)\b|\bIS\s+FALSE\b", re.sub(r"'(?:[^']|'')*'", " ", predicate), re.I)
        ):
            raise ValueError("hash read outside affirmative conjunction")
    for column in actual.get("update_writes", []):
        if (role, table, "UPDATE", column) not in grants:
            raise ValueError("ON CONFLICT assignment has denied UPDATE")
    if re.search(r" FOR (?:NO KEY )?UPDATE\b", sql, re.I) and not any(
        row[:3] == (role, table, "UPDATE") for row in grants
    ):
        raise ValueError("row lock has denied UPDATE")


def metadata(queries: list[tuple[str, str]]) -> None:
    expected = {
        hashlib.sha256(sql.encode()).hexdigest(): sql
        for _, sql in queries
        if sql != "SELECT 1"
    }
    actual = {
        path.stem.removeprefix("query-"): path
        for path in (ROOT / ".sqlx").glob("query-*.json")
    }
    if set(actual) != set(expected):
        raise ValueError(
            "SQLx metadata inventory differs from live application queries"
        )
    for digest, sql in expected.items():
        item = json.loads(actual[digest].read_text())
        if (
            item["hash"] != digest
            or item["query"] != sql
            or item["db_name"] != "PostgreSQL"
        ):
            raise ValueError("SQLx metadata identity differs from source")
    print(f"cp-auth-sqlx: {len(actual)} live-generated descriptor identities PASS")


def deletion_runner_path_maps_to_role() -> None:
    """4-06 S3 (D-1): the runner module maps to its role; neighbours keep theirs."""
    cases = {
        "crates/storage/src/deletion_runner/mod.rs": "cp_deletion_runner",
        "crates/storage/src/deletion_runner/fence.rs": "cp_deletion_runner",
        "crates/storage/src/deletion_runner.rs": "cp_api",
        "crates/storage/src/projects/deletion.rs": "cp_api",
        "crates/storage/src/janitor.rs": "cp_janitor",
        "crates/storage/src/operator.rs": "cp_operator_cli",
        "crates/ops/src/lib.rs": "cp_operator_cli",
        "crates/ingestion/src/pg_control.rs": "cp_ingest",
        "crates/ingestion/src/salt.rs": "salt_rotator",
        "crates/processing/src/deletion/mod.rs": "cp_collector",
        "crates/metering/src/lib.rs": "ledger_writer",
    }
    wrong = {path: path_role(path) for path, role in cases.items() if path_role(path) != role}
    if wrong:
        raise AssertionError(f"source path role mapping changed: {wrong}")


def cp_failover_path_maps_to_role() -> None:
    """4-07 S3 (D-1): the restore directories map to their roles; the rest of
    crates/ops/, the journal and ClickHouse modules stay with the operator CLI."""
    cases = {
        "crates/ops/src/restore/cp_failover/mod.rs": "cp_failover",
        "crates/ops/src/restore/cp_failover/reconcile.rs": "cp_failover",
        "crates/ops/src/restore/cp_restore/mod.rs": "cp_restore",
        "crates/ops/src/restore/cp_restore/archive.rs": "cp_restore",
        "crates/ops/src/restore/cp_failover.rs": "cp_operator_cli",
        "crates/ops/src/restore/cp_restore_extra/mod.rs": "cp_operator_cli",
        "crates/ops/src/restore/mod.rs": "cp_operator_cli",
        "crates/ops/src/restore/journal/mod.rs": "cp_operator_cli",
        "crates/ops/src/restore/clickhouse/mod.rs": "cp_operator_cli",
        "crates/ops/src/cp_failover/mod.rs": "cp_operator_cli",
        "crates/cli/src/restore/cp_failover/mod.rs": "cp_api",
    }
    wrong = {path: path_role(path) for path, role in cases.items() if path_role(path) != role}
    if wrong:
        raise AssertionError(f"restore path role mapping changed: {wrong}")


def self_test() -> None:
    import runpy

    policy_module = runpy.run_path(str(Path(__file__).with_name("cp_policy.py")))
    policy, manifest = policy_module["load"]()
    grants = policy_module["expand"](policy, manifest)
    negatives = [
        "/*cp:auth_email_change_pending*/ SELECT public.notification_outbox.id FROM public.notification_outbox LEFT JOIN public.one_time_token ON public.one_time_token.outbox_id=public.notification_outbox.id AND public.one_time_token.user_id=$1 AND public.one_time_token.kind='email_change' AND public.one_time_token.email_change_seq=$2 AND public.one_time_token.consumed_at IS NULL AND public.one_time_token.expires_at>now() WHERE public.notification_outbox.user_id=$1 AND public.notification_outbox.kind='email_change.confirm' AND public.notification_outbox.email_change_seq=$2 AND (public.notification_outbox.created_at+interval '1 hour'>now() OR public.one_time_token.id IS NOT NULL) LIMIT 1",
        EMAIL_CHANGE_PENDING_SQL.replace("SELECT id", "SELECT token_hash"),
        "SELECT * FROM public.export WHERE id=$1",
        "UPDATE public.export SET enc_identity=NULL WHERE id=$1 RETURNING *",
        "SELECT row_to_json(export) FROM public.export WHERE id=$1",
        "UPDATE public.export SET enc_identity=NULL WHERE id=$1 RETURNING row_to_json(export)",
        "SELECT enc_identity FROM public.export WHERE id=$1",
        "UPDATE public.export SET enc_identity=enc_identity WHERE id=$1",
        "UPDATE public.export SET enc_identity=NULL WHERE enc_identity IS NOT NULL",
        "UPDATE public.export SET enc_identity=NULL WHERE id=$1 RETURNING enc_identity",
        "SELECT e.id FROM public.export e WHERE id=$1",
        "WITH x AS (SELECT id FROM public.export) SELECT id FROM x",
        "SELECT id FROM public.export WHERE id=$1; SELECT id FROM public.export",
        "SELECT id_hash FROM public.auth_session WHERE id_hash=$1",
        "SELECT public_id FROM public.auth_session WHERE NOT id_hash=$1",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 OR revoked_at IS NULL",
        "SELECT public_id FROM public.auth_session WHERE (id_hash=$1) IS FALSE",
        "SELECT public_id FROM public.auth_session WHERE id_hash=123",
        "SELECT ID_HASH FROM public.auth_session WHERE id_hash=$1",
        "UPDATE public.auth_session SET revoked_at=now() WHERE id_hash=$1 RETURNING ID_HASH",
        "UPDATE public.export SET enc_identity=ENC_IDENTITY WHERE id=$1",
        "UPDATE public.export SET enc_identity=NULL WHERE ENC_IDENTITY IS NOT NULL",
        "UPDATE public.export SET enc_identity=NULL WHERE id=$1 RETURNING ENC_IDENTITY",
        "SELECT EXPORT FROM public.export WHERE id=$1",
        "UPDATE public.export SET state=$1,(error_code,object_key)=($2,$3) WHERE id=$4",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL OR(revoked_at IS NULL)",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND NOT(revoked_at IS NULL)",
        "INSERT INTO public.export (id,state) VALUES ($1,$2) ON CONFLICT(id)DO UPDATE SET state=$2",
        "INSERT INTO public.export (id,state,error_code) VALUES ($1,$2,$3) ON CONFLICT (id) DO UPDATE SET(state,error_code)=($2,$3)",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL\tOR\trevoked_at IS NULL",
        "INSERT INTO public.export (id,state) VALUES ($1,$2) ON CONFLICT (id) DO  UPDATE SET state=$2",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL or revoked_at IS NULL",
        "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND not revoked_at IS NULL",
        "SELECT id FROM public.export WHERE id=$1 ORDER BY enc_identity",
        "SELECT export FROM public.export WHERE id=$1",
        "UPDATE public.export SET enc_identity=NULL WHERE id=$1 RETURNING export",
    ]
    deletion_runner_path_maps_to_role()
    cp_failover_path_maps_to_role()
    for sql in negatives:
        try:
            actual = classify(sql, manifest["tables"])
            check_access(actual, "cp_api", sql, policy, grants)
        except ValueError:
            continue
        raise AssertionError(f"negative auth SQL accepted: {sql}")
    for sql in (
        "UPDATE public.export SET state = $1 WHERE id=$2",
        "INSERT INTO public.export (id,state) VALUES ($1,$2) ON CONFLICT (id) do update set state=$2",
    ):
        try:
            check_access(classify(sql, manifest["tables"]), "cp_readonly", sql, policy, grants)
        except ValueError:
            pass
        else:
            raise AssertionError("noncanonical write without privilege accepted")
    for suffix in (" FOR UPDATE", " FOR NO KEY UPDATE", " FOR  UPDATE", " FOR\tUPDATE"):
        sql = "SELECT id FROM public.export WHERE id=$1" + suffix
        try:
            check_access(classify(sql, manifest["tables"]), "cp_readonly", sql, policy, grants)
        except ValueError:
            pass
        else:
            raise AssertionError("row lock without UPDATE accepted")
    sql = "INSERT INTO public.export (id,state) VALUES ($1,$2) ON CONFLICT (id) DO UPDATE SET state=$2"
    actual = classify(sql, manifest["tables"])
    assert actual["update_writes"] == ["state"] and "id" in actual["reads"]
    for privilege in ("SELECT", "UPDATE"):
        reduced = {row for row in grants if row[:3] != ("cp_api", "export", privilege)}
        try:
            check_access(actual, "cp_api", sql, policy, reduced)
        except ValueError:
            pass
        else:
            raise AssertionError(f"upsert without {privilege} accepted")
    check_access(actual, "cp_api", sql, policy, grants)
    sql = "INSERT INTO public.export (id,state) VALUES ($1,$2) ON CONFLICT (id) DO UPDATE SET state=state"
    assert "state" in classify(sql, manifest["tables"])["reads"]
    sql = "SELECT public_id FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL"
    check_access(classify(sql, manifest["tables"]), "cp_api", sql, policy, grants)
    for role, sql in (
        ("cp_janitor", "UPDATE public.export SET enc_identity=NULL WHERE expires_at<=$1"),
        ("cp_janitor", "UPDATE public.one_time_token SET new_email=NULL,new_email_canonical=NULL WHERE expires_at<=$1"),
        ("cp_api", "SELECT secret FROM public.authenticator WHERE user_id=$1"),
    ):
        check_access(classify(sql, manifest["tables"]), role, sql, policy, grants)
    pending = classify(EMAIL_CHANGE_PENDING_SQL, manifest["tables"])
    check_access(pending, "cp_api", EMAIL_CHANGE_PENDING_SQL, policy, grants)
    for table, column in (("notification_outbox", "created_at"), ("notification_outbox", "email_change_seq")):
        reduced = grants - {("cp_api", table, "SELECT", column)}
        try:
            check_access(pending, "cp_api", EMAIL_CHANGE_PENDING_SQL, policy, reduced)
        except ValueError:
            pass
        else:
            raise AssertionError("pending request lookup without column privilege accepted")
    # The new SQL APIs do not grant ingestion raw quota/billing/ledger reads;
    # the operator's readonly identity must not reveal R6/R7 proof material.
    stage_denials = (
        ("cp_ingest", "SELECT seeded_epoch FROM public.quota_state WHERE organization_id=$1"),
        ("cp_ingest", "SELECT state FROM public.subscription WHERE organization_id=$1"),
        ("cp_readonly", "SELECT input_sha256 FROM public.ledger_restore_gap_operation WHERE operation_id=$1"),
        ("cp_readonly", "SELECT ordinary_certificate_id FROM public.ledger_cursor WHERE epoch=$1"),
        ("cp_readonly", "SELECT ref FROM public.usage_adjustment WHERE id=$1"),
    )
    for role, sql in stage_denials:
        try:
            check_access(classify(sql, manifest["tables"]), role, sql, policy, grants)
        except ValueError:
            continue
        raise AssertionError(f"2-03 stage-sensitive SQL accepted: {role}/{sql}")
    print(f"cp-auth-self-test: {len(negatives) + 10 + len(stage_denials)} negatives / 6 positives PASS")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    else:
        import runpy

        # The same catalog check as the source-checks step: a copy here went
        # stale when SELECT on views (view_grants) became its own grant set.
        source = runpy.run_path(str(Path(__file__).with_name("cp_source_checks.py")))
        policy, manifest = source["policy_module"].load()
        source["auth_catalog"](policy, manifest, source["catalog_grants"](policy, manifest))
