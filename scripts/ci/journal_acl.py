#!/usr/bin/env python3
"""Exact effective journal ACL including the operator readback in 4-08 S16."""
from __future__ import annotations

import importlib.util
import json
import re
import subprocess
from pathlib import Path
from typing import Any


def catalog_module() -> Any:
    spec = importlib.util.spec_from_file_location("journal_catalog_acl", Path(__file__).with_name("journal_catalog_acl.py"))
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


catalog = catalog_module()
POLICY = Path(__file__).with_name("journal_policy.json")
TABLE_RIGHTS = ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER", "MAINTAIN")
COLUMN_RIGHTS = ("SELECT", "INSERT", "UPDATE", "REFERENCES")
CATALOG_PATH = "\\set QUIET on\nSET search_path = pg_catalog;\n"
# The only object classes whose journal_operator ACLs the exact matrices check.
OPERATOR_ACL_CLASSES = "d.classid IN ('pg_class'::regclass,'pg_namespace'::regclass,'pg_database'::regclass)"


def ident(value: str) -> str:
    if not re.fullmatch(r"[a-z_][a-z_0-9]*", value):
        raise ValueError(f"invalid fixed identifier: {value!r}")
    return '"' + value + '"'


def literal(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def load() -> dict[str, Any]:
    policy = json.loads(POLICY.read_text())
    if len(set(policy["roles"])) != len(policy["roles"]):
        raise ValueError("duplicate policy roles")
    for name in [*policy["roles"], *policy["tables"]]:
        ident(name)
    if not set(policy["future_roles"]) <= set(policy["roles"]):
        raise ValueError("unknown future role")
    product_functions(policy)
    function_allowances(policy)
    closed_functions(policy)
    parameter_allowances(policy)
    database_settings(policy)
    runtime_grants(policy)
    infra_logins(policy)
    partition_schema(policy)
    sampler_queries(policy)
    processing_queries(policy)
    purge_queries(policy)
    restore_queries(policy)
    return policy


def partition_schema(policy: dict[str, Any]) -> dict[str, Any]:
    """2-01 S5 leaf schema: owner, exact USAGE/CREATE holders; languages for the owner only."""
    schema = policy["partition_schema"]
    if not (isinstance(schema, dict) and set(schema) == {"name", "owner", "usage", "create"}):
        raise ValueError("invalid partition schema policy")
    ident(schema["name"])
    if schema["owner"] not in policy["roles"] or not set(schema["usage"]) | set(schema["create"]) <= set(policy["login"]):
        raise ValueError("partition schema roles must be activated")
    # Model «Роли journal-pg» (В-3): leaf DDL is journal_maint's alone, even
    # with more LOGIN roles activated (4-07 S4 failover).
    if schema["usage"] != ["journal_maint"] or schema["create"] != ["journal_maint"]:
        raise ValueError("partition schema USAGE/CREATE only for journal_maint")
    languages = policy["language_acl"]
    if not (isinstance(languages, dict) and set(languages) == {"plpgsql", "sql"}
            and all(isinstance(v, str) and re.fullmatch(r"\{[a-z_]+=U/postgres(,[a-z_]+=U/postgres)*\}", v) for v in languages.values())):
        raise ValueError("invalid language ACL policy")
    return schema


# 2-01 S6: the budget_sampler loop (next stage) keeps every SQL literal in
# this module; cp_source_checks.py compares them with "sampler_queries"
# exactly, like "guard_queries". Until the module exists the registry is [].
SAMPLER_MODULE = "crates/ingestion/src/budget_sampler/"
# 3-02 S4: processing cycle library; cp_source_checks compares with
# "processing_queries" exactly.
PROCESSING_MODULE = "crates/processing/src/journal/"
# 4-06 S7: journal_purge deletion step; cp_source_checks compares with
# "purge_queries" exactly.
PURGE_MODULE = "crates/processing/src/deletion/journal/"
# 4-07 S4: restore/promote steps as failover; cp_source_checks compares with
# "restore_queries" exactly (4-07 S12: the restore ledger mirror).
RESTORE_MODULE = "crates/ops/src/restore/journal/"


def sampler_queries(policy: dict[str, Any]) -> list[list[str]]:
    """Shape of the sampler registry: sorted unique [module file, SQL] pairs."""
    entries = policy["sampler_queries"]
    if not (isinstance(entries, list) and all(isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) and v for v in row)
                                              and row[0].startswith(SAMPLER_MODULE) and row[0].endswith(".rs") for row in entries)):
        raise ValueError("sampler_queries rows must be [crates/ingestion/src/budget_sampler/*.rs, SQL]")
    if entries != sorted(entries) or len({tuple(row) for row in entries}) != len(entries):
        raise ValueError("sampler_queries must be sorted and unique")
    return entries


def processing_queries(policy: dict[str, Any]) -> list[list[str]]:
    """Shape of the processing registry: sorted unique [module file, SQL] pairs."""
    entries = policy["processing_queries"]
    if not (isinstance(entries, list) and all(isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) and v for v in row)
                                              and row[0].startswith(PROCESSING_MODULE) and row[0].endswith(".rs") for row in entries)):
        raise ValueError("processing_queries rows must be [crates/processing/src/journal/*.rs, SQL]")
    if entries != sorted(entries) or len({tuple(row) for row in entries}) != len(entries):
        raise ValueError("processing_queries must be sorted and unique")
    return entries


def purge_queries(policy: dict[str, Any]) -> list[list[str]]:
    """Shape of the journal_purge registry: sorted unique [module file, SQL] pairs."""
    entries = policy["purge_queries"]
    if not (isinstance(entries, list) and all(isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) and v for v in row)
                                              and row[0].startswith(PURGE_MODULE) and row[0].endswith(".rs") for row in entries)):
        raise ValueError("purge_queries rows must be [crates/processing/src/deletion/journal/*.rs, SQL]")
    if entries != sorted(entries) or len({tuple(row) for row in entries}) != len(entries):
        raise ValueError("purge_queries must be sorted and unique")
    return entries


def restore_queries(policy: dict[str, Any]) -> list[list[str]]:
    """Shape of the failover restore registry: sorted unique [module file, SQL] pairs."""
    entries = policy["restore_queries"]
    if not (isinstance(entries, list) and all(isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) and v for v in row)
                                              and row[0].startswith(RESTORE_MODULE) and row[0].endswith(".rs") for row in entries)):
        raise ValueError("restore_queries rows must be [crates/ops/src/restore/journal/*.rs, SQL]")
    if entries != sorted(entries) or len({tuple(row) for row in entries}) != len(entries):
        raise ValueError("restore_queries must be sorted and unique")
    return entries


# 4-07 S4 (K-12, owner approval «Yes, new role»): the NOLOGIN owner of the
# installer inherits journal_maint's ownership of journal.event_seq, which
# ALTER SEQUENCE needs; it owns nothing else and journal_maint cannot change it.
INSTALLER = "journal_installer"
INSTALLER_MEMBERSHIP = ["journal_maint", INSTALLER, "postgres", True, False, False]


def effective_roles(policy: dict[str, Any], role: str) -> set[str]:
    """The role and the journal roles whose rights it inherits (policy memberships)."""
    return {role, *(target for target in policy["inherited_roles"].get(role, []) if target in policy["roles"])}


def runtime_grants(policy: dict[str, Any]) -> None:
    """Shape of the activated runtime allowlist; future roles never appear in it."""
    roles = set(policy["roles"])
    activated = set(policy["login"]) | set(policy["connect"]) | set(policy["table_grants"]) | set(policy["column_grants"])
    if not activated <= roles or activated & set(policy["future_roles"]):
        raise ValueError("runtime grant to an unknown or not yet activated role")
    # 4-08 S16: no accidental promotion of the operator to a whole-table
    # reader. The tests pin the six projections independently of the grants.
    operator = "journal_operator"
    if (any(policy[key].count(operator) != 1 for key in ("login", "connect", "schema_usage"))
            or operator in policy["table_grants"] or operator in policy["inherited_roles"]
            or policy["column_grants"].get(operator) != {
                table: {"SELECT": names} for table, names in policy["operator_select"].items()
            }):
        raise ValueError("journal_operator requires only the exact operator column allowlist")
    for role, tables in policy["table_grants"].items():
        for table, rights in tables.items():
            if table not in policy["tables"] or not rights or not set(rights) <= set(TABLE_RIGHTS) or rights != sorted(set(rights)):
                raise ValueError(f"invalid table grant {role}.{table}")
    for role, tables in policy["column_grants"].items():
        for table, rights in tables.items():
            if table not in policy["tables"] or any(right not in COLUMN_RIGHTS or not columns for right, columns in rights.items()):
                raise ValueError(f"invalid column grant {role}.{table}")
            if table == "event" and {"seq", "txid"} & set(rights.get("INSERT", [])):
                raise ValueError("journal.event seq/txid come only from DEFAULT/IDENTITY")
    for row in policy["memberships"]:
        if not (isinstance(row, list) and len(row) == 6 and row[1] in roles and operator not in row[:2]
                and all(isinstance(v, bool) for v in row[3:])):
            raise ValueError("invalid membership row")
    # 4-07 S4 (K-12): the one membership between journal roles. Another one,
    # or this one with SET or ADMIN, widens a role beyond the installer.
    internal = [row for row in policy["memberships"] if row[0] in roles]
    if internal != [INSTALLER_MEMBERSHIP]:
        raise ValueError(f"the only journal membership is {INSTALLER_MEMBERSHIP!r}")
    if not set(policy["inherited_roles"]) <= roles:
        raise ValueError("unknown role with inherited builtin roles")
    inherited = {role: [target for target in targets if target in roles] for role, targets in policy["inherited_roles"].items()}
    if {role: targets for role, targets in inherited.items() if targets} != {INSTALLER: [INSTALLER_MEMBERSHIP[0]]}:
        raise ValueError("only journal_installer inherits a journal role (journal_maint)")


# 4-08 R1 (R-14 W-1, R-15): the infrastructure logins of journal-pg and their
# connection limits; every other role keeps -1. replicator streams WAL and
# holds nothing in the database, not even CONNECT. monitor reads statistics
# through pg_read_all_stats alone (INHERIT, no SET), may run pg_ls_waldir()
# for the WAL size and CONNECTs, nothing more: not pg_monitor, whose
# pg_read_all_settings shows superuser-only settings. The catalog allowances
# below are what that grant set gives on PostgreSQL 18.6 (derived live).
INFRA_LOGINS = {"monitor": 3, "replicator": 2}
MONITOR_MEMBERSHIP = ["pg_read_all_stats", "monitor", "postgres", True, False, False]
MONITOR_INHERITED = ["pg_read_all_stats"]
MONITOR_FUNCTION_ACL = [["pg_ls_waldir()", "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X/postgres}"]]
MONITOR_EXECUTE = ["pg_get_aios()", "pg_get_backend_memory_contexts()", "pg_get_shmem_allocations()",
                   "pg_get_shmem_allocations_numa()", "pg_ls_waldir()"]
MONITOR_SYSTEM_SELECT = ["pg_aios", "pg_backend_memory_contexts", "pg_shmem_allocations", "pg_shmem_allocations_numa"]


def infra_logins(policy: dict[str, Any]) -> dict[str, int]:
    """Exact shape of the two infrastructure logins and of `connection_limits`."""
    limits = policy["connection_limits"]
    if not (isinstance(limits, dict) and all(isinstance(v, int) and not isinstance(v, bool) for v in limits.values())
            and limits == INFRA_LOGINS):
        raise ValueError(f"connection_limits must be exactly {INFRA_LOGINS!r}")
    granted = {role for entry in policy["functions"] for role in acl_grantees(entry)}
    granted |= {row[0] for row in policy["catalog_parameter_privileges"]}
    for role in INFRA_LOGINS:
        if (policy["login"].count(role) != 1 or role in policy["schema_usage"] or role in policy["table_grants"]
                or role in policy["column_grants"] or role in granted or role in policy["future_roles"]):
            raise ValueError(f"{role}: LOGIN without schema, table, column, routine or parameter grants")
    memberships = [row for row in policy["memberships"] if "replicator" in row[:2] or "monitor" in row[:2]]
    if ("replicator" in policy["connect"] or "replicator" in policy["inherited_roles"]
            or policy["connect"].count("monitor") != 1 or memberships != [MONITOR_MEMBERSHIP]
            or policy["inherited_roles"].get("monitor") != MONITOR_INHERITED):
        raise ValueError("replicator holds nothing; monitor holds CONNECT and pg_read_all_stats (INHERIT, no SET) only")
    function_acl = [row for row in policy["catalog_function_acl"]
                    if row[1] is not None and acl_holders(row[1]) & set(INFRA_LOGINS)]
    execute = {role: sorted(signature for holder, signature in policy["catalog_function_execute"] if holder == role)
               for role in INFRA_LOGINS}
    system_select = {role: sorted(row[2] for row in policy["system_select"] if row[0] == role and row[1] == "pg_catalog")
                     for role in INFRA_LOGINS}
    if (function_acl != MONITOR_FUNCTION_ACL or execute != {"monitor": MONITOR_EXECUTE, "replicator": []}
            or system_select != {"monitor": MONITOR_SYSTEM_SELECT, "replicator": []}
            or any(row[0] in INFRA_LOGINS and row[1] != "pg_catalog" for row in policy["system_select"])):
        raise ValueError("monitor reaches exactly pg_read_all_stats' catalog objects plus pg_ls_waldir(); replicator none")
    return limits


# 2-31: a definer routine reads with its owner's rights; with row security off a
# row policy of the table owner fails the query instead of running as that owner.
ROW_SECURITY_OFF = "row_security=off"
FUNCTION_KEYS = ("name", "arguments", "call_arguments", "result", "owner", "security_definer", "volatility",
                 "language", "search_path", "acl", "first_consumer", "extra_config", "body_sha256")
FIXED_SEARCH_PATH = "pg_catalog, journal, pg_temp"
# bootstrap_dataset is SECURITY INVOKER with EXECUTE for nobody (migration identity).
BOOTSTRAP = ("bootstrap_dataset", "pg_catalog, pg_temp", "{}")
# SECURITY INVOKER by design: lock_keys needs no owner rights (pg_advisory_xact_lock);
# the S5 partition helpers run with journal_maint's own rights (leaf DDL in journal_part).
# S7 cleanup runs as journal_maint: DELETE/DROP need the table owner, and the
# structural check is SQL, not a definer reading files.
CLEANUP = ("cleanup_accounted_bytes", "cleanup_ancestry", "cleanup_bound", "cleanup_candidate",
           "cleanup_count", "cleanup_delete", "cleanup_drop_staged", "cleanup_session",
           "cleanup_stage_event", "cleanup_staged_status")
# 4-06 S7: journal_purge is the same shape (cleanup_bound, the cleanup key,
# DELETE with journal_maint's ownership); no table grant and no definer.
PURGE = ("purge_batch", "purge_count")
INVOKER_PATHS = {"bootstrap_dataset": "pg_catalog, pg_temp", "lock_keys": "pg_catalog, pg_temp",
                 "lifecycle_create_leaf": "pg_catalog, pg_temp", "lifecycle_stage_leaf": "pg_catalog, pg_temp",
                 # 2-06: fills window_start on the row the N-1 sampler inserts. No owner rights.
                 "budget_snapshot_legacy_window": "pg_catalog, pg_temp",
                 **{name: "pg_catalog, pg_temp" for name in (*CLEANUP, *PURGE)}}
# Runtime EXECUTE beyond the owner, per routine: (owner, exact extra grantees).
RUNTIME_EXECUTE = {
    "db_size": ("journal_owner", ["budget_sampler"]),
    "install_generation_bounds": (INSTALLER, ["journal_owner"]),
    "key_stats": ("journal_owner", ["budget_sampler"]),
    "lock_keys": ("journal_owner", ["ingest_writer"]),
    # 2-31 leader functions: each key only for its own job role.
    "sampler_leader_try": ("journal_owner", ["budget_sampler"]),
    # 3-02 S1: processing leader and CAS helper for worker_reader.
    "processing_leader_try": ("journal_owner", ["worker_reader"]),
    "commit_processing": ("journal_owner", ["worker_reader"]),
    # 2-06: the trigger fires as budget_sampler; nobody else may execute it.
    "budget_snapshot_legacy_window": ("journal_owner", ["budget_sampler"]),
    # К-2: ingest_writer from 2-01 S3; worker_reader from 3-02 S1.
    "standby_flush_lsn": ("journal_owner", ["ingest_writer", "worker_reader"]),
    # 3-03 S1: hourly verification provider for ledger_journal; 4-07 S4: the
    # restore_gap count of failover.
    "quota_usage_hourly": ("journal_owner", ["ledger_journal", "failover"]),
    # 4-07 S4: allocator helpers that do not run the installer, and the
    # failover function of the processing leader key (D-3).
    "register_candidate": ("journal_owner", ["failover"]),
    # After the installer is closed (journal_installer, K-12).
    "reserve_generation": ("journal_owner", ["failover"]),
    "publish_generation": ("journal_owner", ["failover"]),
    "processing_leader_try_failover": ("journal_owner", ["failover"]),
    # 2-01 S5: runtime EXECUTE only journal_maint (readback_reader_state stays owner-only).
    **{name: ("journal_owner", ["journal_maint"]) for name in (
        "lifecycle_create_leaf", "lifecycle_stage_leaf", "readback_append", "readback_capture",
        "readback_export", "readback_sql_witness", "readback_writer_horizon", "privacy_close",
        "lifecycle_leader_try", "cleanup_leader_try", "cleanup_leader_release", *CLEANUP, *PURGE,
        # 2-33: open rounds after a restart.
        "readback_open_operations")},
}


def acl_grantees(entry: dict[str, Any]) -> list[str]:
    """Grantees of an exact raw ACL {role=X/owner,...}; grant options/PUBLIC rejected."""
    raw = entry["acl"]
    if raw == "{}":
        return []
    items = raw[1:-1].split(",") if raw.startswith("{") and raw.endswith("}") else []
    grantees = [match.group(1) for item in items if (match := re.fullmatch(r"([a-z_]+)=X/" + re.escape(entry["owner"]), item))]
    if not items or len(grantees) != len(items) or len(set(grantees)) != len(grantees):
        raise ValueError(f"journal routine ACL must be exact role=X/owner items: {entry['name']}")
    return grantees


def product_functions(policy: dict[str, Any]) -> list[dict[str, Any]]:
    """Exact journal routines; runtime EXECUTE stays closed until first consumers."""
    functions = policy["functions"]
    if not isinstance(functions, list):
        raise ValueError("journal function policy must be a list")
    identities = []
    for entry in functions:
        if not isinstance(entry, dict) or tuple(entry) != FUNCTION_KEYS:
            raise ValueError("journal function policy entry has missing/extra/reordered keys")
        ident(entry["name"])
        if entry["owner"] not in ("journal_owner", "journal_maint", INSTALLER) or not re.fullmatch(r"[0-9a-f]{64}", entry["body_sha256"]):
            raise ValueError("journal routine owner/body digest is not fixed")
        if (entry["owner"] == INSTALLER) != (entry["name"] == "install_generation_bounds") or entry["owner"] == "journal_maint":
            raise ValueError("journal_installer owns exactly install_generation_bounds; journal_maint owns no routine")
        if entry["name"] == BOOTSTRAP[0]:
            if (entry["security_definer"], entry["search_path"], entry["acl"], entry["owner"]) != (False, BOOTSTRAP[1], BOOTSTRAP[2], "journal_owner"):
                raise ValueError("bootstrap_dataset must be SECURITY INVOKER with a fixed path and no EXECUTE for anyone")
        elif entry["name"] in INVOKER_PATHS:
            if (entry["security_definer"], entry["search_path"], entry["owner"]) != (False, INVOKER_PATHS[entry["name"]], "journal_owner"):
                raise ValueError("journal invoker routine must keep its fixed path and owner")
        elif entry["security_definer"] is not True or entry["search_path"] != FIXED_SEARCH_PATH:
            raise ValueError("journal routine must be a SECURITY DEFINER with the fixed search_path")
        extra_config = entry["extra_config"]
        if not isinstance(extra_config, list) or any(
            not isinstance(item, str) or not re.fullmatch(r"[A-Za-z0-9_]+=.+", item) for item in extra_config
        ):
            raise ValueError("journal routine extra_config must be a list of name=value settings")
        if (extra_config[-1:] == [ROW_SECURITY_OFF]) is not entry["security_definer"] or extra_config.count(ROW_SECURITY_OFF) > 1:
            raise ValueError("every SECURITY DEFINER journal routine, and no other, ends its settings with row_security=off")
        grantees = acl_grantees(entry)
        if entry["name"] != BOOTSTRAP[0] and grantees[:1] != [entry["owner"]]:
            raise ValueError("journal routine ACL must start with its owner")
        extra = grantees[1:]
        if extra and RUNTIME_EXECUTE.get(entry["name"]) != (entry["owner"], extra):
            raise ValueError("runtime EXECUTE only for an activated first consumer (S3 ingest_writer, S6 budget_sampler, 3-02 worker_reader, 3-03 ledger_journal, 4-07 failover) and the internal installer")
        identities.append((entry["name"], entry["arguments"]))
    if len(set(identities)) != len(identities) or identities != sorted(identities):
        raise ValueError("journal function policy must list unique overloads in catalog order")
    return functions


def function_proconfig(entry: dict[str, Any]) -> str:
    """Exact `proconfig` text: search_path, then the entry's extra settings.

    PostgreSQL `array_to_json` emits compact JSON, so the separators have no space.
    """
    config = ["search_path=" + entry["search_path"], *entry["extra_config"]]
    return json.dumps(config, separators=(",", ":"))


def migration_function_bodies(root: Path | None = None) -> dict[str, str]:
    """Last CREATE [OR REPLACE] FUNCTION body per journal routine in the migrations."""
    directory = (root or Path(__file__).resolve().parents[2]) / "migrations/journal"
    bodies: dict[str, str] = {}
    for path in sorted(directory.glob("*.up.sql")):
        for name, body in re.findall(r"CREATE (?:OR REPLACE )?FUNCTION journal\.(\w+)\(.*?\$function\$(.*?)\$function\$;", path.read_text(), re.S):
            bodies[name] = body
    return bodies


def check_functions(pg: Any, policy: dict[str, Any]) -> None:
    """Owners, SD/invoker, fixed search_path, exact raw ACL, bodies and effective EXECUTE."""
    functions = product_functions(policy)
    actual = rows(pg, "SELECT p.proname,pg_get_function_identity_arguments(p.oid),pg_get_function_arguments(p.oid),pg_get_function_result(p.oid),pg_get_userbyid(p.proowner),p.prosecdef,p.provolatile,l.lanname,p.prokind,COALESCE(array_to_json(p.proconfig)::text,'null'),COALESCE(p.proacl::text,'null'),encode(sha256(convert_to(p.prosrc,'UTF8')),'hex') FROM pg_proc p JOIN pg_language l ON l.oid=p.prolang WHERE p.pronamespace='journal'::regnamespace ORDER BY 1,2")
    expected = [[entry["name"], entry["arguments"], entry["call_arguments"], entry["result"], entry["owner"],
                 "t" if entry["security_definer"] else "f", entry["volatility"], entry["language"], "f",
                 function_proconfig(entry), entry["acl"], entry["body_sha256"]] for entry in functions]
    equal(actual, expected, "journal routine owner/SD/search_path/raw ACL/body")
    names = ",".join(map(literal, policy["roles"]))
    actual = rows(pg, f"SELECT r.rolname,p.proname,pg_get_function_identity_arguments(p.oid),has_function_privilege(r.oid,p.oid,'EXECUTE') FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({names}) AND p.pronamespace='journal'::regnamespace ORDER BY 1,2,3")
    expected = sorted([[role, entry["name"], entry["arguments"], "t" if effective_roles(policy, role) & set(acl_grantees(entry)) else "f"]
                       for role in policy["roles"] for entry in functions])
    equal(actual, expected, "exact effective journal EXECUTE (missing and extra)")


def function_allowances(policy: dict[str, Any]) -> tuple[dict[str, str | None], set[tuple[str, str]]]:
    """Overrides specify a complete raw ACL; EXECUTE allows one role/overload."""
    raw = policy["catalog_function_acl"]
    execute = policy["catalog_function_execute"]
    for entries, kind in ((raw, "ACL"), (execute, "EXECUTE")):
        if not isinstance(entries, list):
            raise ValueError(f"catalog function {kind} policy must be a list")
        for row in entries:
            if not isinstance(row, list) or len(row) != 2 or not isinstance(row[0], str):
                raise ValueError(f"invalid catalog function {kind} policy row")
            if kind == "ACL" and row[1] is not None and not isinstance(row[1], str):
                raise ValueError("raw function ACL must be text or null")
            if kind == "EXECUTE" and (row[0] not in policy["roles"] or not isinstance(row[1], str)):
                raise ValueError("unknown role or invalid signature in function EXECUTE policy")
    # With search_path=pg_catalog, regprocedure omits that visible schema.
    # Normalize only this exact prefix; other schemas/overloads stay distinct.
    normalized_raw = [(signature.removeprefix("pg_catalog."), value) for signature, value in raw]
    normalized_execute = {(role, signature.removeprefix("pg_catalog.")) for role, signature in execute}
    if len(dict(normalized_raw)) != len(raw) or len(normalized_execute) != len(execute):
        raise ValueError("duplicate catalog function allowance")
    return dict(normalized_raw), normalized_execute


# 2-31: the only direct EXECUTE on an advisory function of pg_catalog. Every
# other advisory function, including one a future PostgreSQL adds, is closed
# to PUBLIC and to every policy role: a leader key of class 10601 is taken only
# through the journal.*_leader_try functions (journal_owner) and lock_keys
# (ingest_writer, SECURITY INVOKER).
ADVISORY_EXECUTE = frozenset({
    ("journal_owner", "pg_try_advisory_lock(integer,integer)"),
    ("journal_owner", "pg_advisory_unlock(integer,integer)"),
    ("ingest_writer", "pg_advisory_xact_lock(bigint)"),
})


def acl_holders(raw: str) -> set[str]:
    """Grantees of a raw ACL text; PUBLIC is the empty name."""
    return {item.split("=", 1)[0] for item in raw.strip("{}").split(",") if item}


def closed_functions(policy: dict[str, Any]) -> dict[str, str]:
    """pg_catalog functions whose raw ACL and effective EXECUTE the policy fixes
    exactly (template1 keeps PUBLIC EXECUTE on them, the journal database not)."""
    rows = policy["catalog_function_closed"]
    if not (isinstance(rows, list) and all(isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) for v in row)
                                           and re.fullmatch(r"[a-z_0-9]+\([a-z_0-9,]*\)", row[0])
                                           and re.fullmatch(r"\{postgres=X/postgres(,[a-z_]+=X/postgres)*\}", row[1]) for row in rows)):
        raise ValueError("catalog_function_closed rows must be [signature, {postgres=X/postgres[,role=X/postgres...]}]")
    if rows != sorted(rows) or len({row[0] for row in rows}) != len(rows):
        raise ValueError("catalog_function_closed must be sorted and unique")
    closed = dict((signature, raw) for signature, raw in rows)
    granted = {(role, signature) for signature, raw in closed.items() for role in acl_holders(raw) - {"postgres"}}
    if any(role not in policy["roles"] for role, _ in granted):
        raise ValueError("closed catalog function granted to an unknown role")
    advisory = {(role, signature) for role, signature in granted if "advisory" in signature}
    if advisory != ADVISORY_EXECUTE:
        raise ValueError(f"advisory EXECUTE must be exactly {sorted(ADVISORY_EXECUTE)!r}")
    return closed


def check_advisory_functions(pg: Any, policy: dict[str, Any]) -> None:
    """Every advisory function of pg_catalog: listed as closed, no PUBLIC
    EXECUTE, and effective EXECUTE of the policy roles exactly ADVISORY_EXECUTE."""
    closed = closed_functions(policy)
    names = ",".join(map(literal, policy["roles"]))
    found = rows(pg, CATALOG_PATH + "SELECT p.oid::regprocedure::text,EXISTS (SELECT 1 FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a WHERE a.grantee=0 AND a.privilege_type='EXECUTE') FROM pg_proc p WHERE p.pronamespace='pg_catalog'::regnamespace AND p.proname ~ 'advisory' ORDER BY 1")
    actual = rows(pg, CATALOG_PATH + f"SELECT r.rolname,p.oid::regprocedure::text FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({names}) AND p.pronamespace='pg_catalog'::regnamespace AND p.proname ~ 'advisory' AND has_function_privilege(r.oid,p.oid,'EXECUTE') ORDER BY 1,2")
    public = [signature for signature, executable in found if executable == "t"]
    unlisted = [signature for signature, _ in found if signature not in closed]
    expected = sorted([list(pair) for pair in ADVISORY_EXECUTE])
    extra = [row for row in actual if row not in expected]
    missing = [row for row in expected if row not in actual]
    if public or unlisted or extra or missing:
        raise AssertionError(f"pg_catalog advisory functions: public={public[:4]!r} unlisted={unlisted[:4]!r} extra={extra[:4]!r} missing={missing[:4]!r}")


PARAMETER_PRIVILEGES = ("SET", "ALTER SYSTEM")


def parameter_allowances(policy: dict[str, Any]) -> tuple[dict[str, str], set[tuple[str, str, str]]]:
    """Exact pg_parameter_acl rows (complete raw ACL) and their effective privileges.

    Every effective allowance needs its exact raw row and every raw row names at
    least one allowance: a parameter ACL is never widened implicitly.
    """
    raw, privileges = policy["catalog_parameter_acl"], policy["catalog_parameter_privileges"]
    if not isinstance(raw, list) or not isinstance(privileges, list):
        raise ValueError("parameter ACL policy must be lists")
    for row in raw:
        if not (isinstance(row, list) and len(row) == 2 and all(isinstance(v, str) for v in row)
                and re.fullmatch(r"[a-z_][a-z_0-9.]*", row[0]) and re.fullmatch(r"\{[^{}]+\}", row[1])):
            raise ValueError("invalid parameter ACL policy row")
    overrides = dict((name, acl) for name, acl in raw)
    allowances = set()
    for row in privileges:
        if not (isinstance(row, list) and len(row) == 3 and row[0] in policy["roles"]
                and row[0] not in policy["future_roles"] and row[1] in overrides and row[2] in PARAMETER_PRIVILEGES):
            raise ValueError("invalid parameter privilege policy row")
        if f"{row[0]}={'A' if row[2] == 'ALTER SYSTEM' else 's'}" not in overrides[row[1]]:
            raise ValueError("parameter privilege without its raw ACL item")
        allowances.add(tuple(row))
    if len(overrides) != len(raw) or len(allowances) != len(privileges):
        raise ValueError("duplicate parameter ACL allowance")
    if {name for _, name, _ in allowances} != set(overrides):
        raise ValueError("raw parameter ACL row without an effective allowance")
    return overrides, allowances


def database_settings(policy: dict[str, Any]) -> dict[str, str]:
    """Exact database-level settings (pg_db_role_setting, role 0) of the journal database."""
    settings = policy["database_settings"]
    if not (isinstance(settings, dict) and all(isinstance(k, str) and isinstance(v, str) for k, v in settings.items())
            and all(re.fullmatch(r"[a-z_][a-z_0-9.]*", k) for k in settings)):
        raise ValueError("invalid database settings policy")
    return settings


def check_database_settings(pg: Any, policy: dict[str, Any]) -> None:
    actual = json.loads(pg.run("SELECT COALESCE(json_agg(v ORDER BY v),'[]'::json) FROM pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) v WHERE s.setdatabase=(SELECT oid FROM pg_database WHERE datname=current_database()) AND s.setrole=0"))
    expected = sorted(f"{name}={value}" for name, value in database_settings(policy).items())
    equal(actual, expected, "exact database settings")
    equal(pg.run("SELECT count(*) FROM pg_db_role_setting WHERE setrole<>0 AND setdatabase=(SELECT oid FROM pg_database WHERE datname=current_database())"), "0", "no per-role database settings")


def catalog_functions(pg: Any, *, baseline: bool = False) -> dict[str, dict[str, Any]]:
    # QUIET suppresses SET's command tag in the psql transport. Both databases
    # render regprocedure under the same path; OIDs are local to each database.
    sql = CATALOG_PATH + """
SELECT COALESCE(json_agg(t ORDER BY t.signature),'[]'::json) FROM (
 SELECT p.oid::text AS oid,p.oid::regprocedure::text AS signature,
        p.proacl::text AS acl,
        EXISTS (SELECT 1 FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a
                WHERE a.grantee=0 AND a.privilege_type='EXECUTE') AS public_execute
 FROM pg_proc p WHERE p.pronamespace='pg_catalog'::regnamespace
) t"""
    if baseline:
        result = subprocess.run(pg.cluster.command("postgres", "template1"), input=sql, text=True, capture_output=True, timeout=35)
        assert result.returncode == 0, f"template1 function baseline failed: {result.stderr.strip()}"
        output = result.stdout
    else:
        output = pg.run(sql)
    inventory = json.loads(output)
    signatures = [row["signature"] for row in inventory]
    assert len(set(signatures)) == len(signatures), "duplicate pg_catalog function signature"
    assert all(re.fullmatch(r"[0-9]+", row["oid"]) for row in inventory), "invalid function OID"
    return {row["signature"]: row for row in inventory}


def check_catalog_functions(pg: Any, policy: dict[str, Any]) -> None:
    current = catalog_functions(pg)
    baseline = catalog_functions(pg, baseline=True)
    overrides, allowances = function_allowances(policy)
    # Closed functions are inventoried by check_advisory_functions; only their
    # exact raw ACL replaces the template1 one here.
    overrides_all = {**overrides, **closed_functions(policy)}
    unknown = (set(overrides) | {signature for _, signature in allowances}) - set(baseline)
    if unknown:
        raise ValueError(f"unknown exact catalog function signature: {sorted(unknown)!r}")
    protected = {signature for signature, row in baseline.items() if not row["public_execute"]}
    if any(signature not in protected for _, signature in allowances):
        raise ValueError("function EXECUTE allowance must name a template1 PUBLIC-protected function")
    differences = [signature for signature in sorted(set(current) | set(baseline))
                   if signature not in current or signature not in baseline
                   or current[signature]["acl"] != overrides_all.get(signature, baseline[signature]["acl"])]
    # Do not short-circuit on raw drift: a direct grant must also demonstrate
    # effective EXECUTE failure in the registered negative control.
    oids = ",".join(current[signature]["oid"] for signature in sorted(protected & set(current)))
    names = ",".join(map(literal, policy["roles"]))
    actual = rows(pg, CATALOG_PATH + f"SELECT r.rolname,p.oid::regprocedure::text,has_function_privilege(r.oid,p.oid,'EXECUTE') FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({names}) AND p.oid IN ({oids or 'NULL'}) ORDER BY 1,2")
    expected = sorted([[role, signature, "t" if (role, signature) in allowances else "f"]
                       for role in policy["roles"] for signature in protected & set(current)])
    failures = ([f"pg_catalog function ACL differs from template1: {differences[:4]!r}"] if differences else [])
    if actual != expected:
        unexpected = [row for row in actual if row not in expected]
        missing = [row for row in expected if row not in actual]
        failures += [f"effective EXECUTE on template1 PUBLIC-protected functions: extra={unexpected[:4]!r} missing={missing[:4]!r}"]
    assert not failures, "; ".join(failures)


def catalog_relations(pg: Any, *, baseline: bool = False, shared_only: bool = False) -> dict[str, dict[tuple[str, ...], dict[str, Any]]]:
    """Read every raw system ACL; use stable names across database-local OIDs."""
    sql = CATALOG_PATH + """
WITH relations AS (
 SELECT n.nspname AS schema,c.relname AS relation,c.oid::text AS oid,
        c.relisshared AS shared,c.relacl::text AS acl,
        EXISTS (SELECT 1 FROM aclexplode(COALESCE(c.relacl,acldefault(
          CASE WHEN c.relkind='S' THEN 's'::"char" ELSE 'r'::"char" END,c.relowner))) x
          WHERE x.grantee=0 AND x.privilege_type='SELECT') AS public_select
 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
 WHERE n.nspname IN ('pg_catalog','information_schema')
), columns AS (
 SELECT r.schema,r.relation,r.oid,r.shared,a.attname AS column,
        a.attnum::text AS attnum,a.attacl::text AS acl,
        (r.public_select OR EXISTS (SELECT 1 FROM aclexplode(a.attacl) x
          WHERE x.grantee=0 AND x.privilege_type='SELECT')) AS public_select
 FROM relations r JOIN pg_attribute a ON a.attrelid=r.oid::oid
 WHERE a.attnum<>0 AND NOT a.attisdropped
)
SELECT json_build_object(
 'relations',(SELECT COALESCE(json_agg(r ORDER BY r.schema,r.relation),'[]'::json) FROM relations r),
 'columns',(SELECT COALESCE(json_agg(a ORDER BY a.schema,a.relation,a.column),'[]'::json) FROM columns a))"""
    if baseline:
        result = subprocess.run(pg.cluster.command("postgres", "template1"), input=sql, text=True, capture_output=True, timeout=35)
        assert result.returncode == 0, f"template1 system ACL baseline failed: {result.stderr.strip()}"
        output = result.stdout
    else:
        output = pg.run(sql)
    inventory = json.loads(output)
    result = {}
    for kind, keys in (("relations", ("schema", "relation")), ("columns", ("schema", "relation", "column"))):
        entries = inventory[kind]
        assert entries, f"empty system {kind} ACL inventory"
        assert all(re.fullmatch(r"[0-9]+", row["oid"]) and isinstance(row["shared"], bool)
                   and isinstance(row["public_select"], bool)
                   and (row["acl"] is None or isinstance(row["acl"], str)) for row in entries), f"invalid system {kind} ACL inventory"
        if kind == "columns":
            assert all(re.fullmatch(r"-?[1-9][0-9]*", row["attnum"]) for row in entries), "invalid system column number"
        names = [tuple(row[key] for key in keys) for row in entries]
        assert len(set(names)) == len(names), f"duplicate system {kind} ACL identity"
        result[kind] = {key: row for key, row in zip(names, entries) if not shared_only or row["shared"]}
        assert result[kind], f"empty shared system {kind} ACL inventory"
    return result


def check_system_relations(pg: Any, policy: dict[str, Any], shared_baseline: dict | None) -> None:
    assert shared_baseline and all(shared_baseline.get(kind) for kind in ("relations", "columns")), "missing trusted pre-migration shared system ACL baseline"
    current = catalog_relations(pg)
    template = catalog_relations(pg, baseline=True)
    names = ",".join(map(literal, policy["roles"]))
    failures = []
    for kind, label in (("relations", "relation"), ("columns", "column")):
        assert all(row["shared"] for row in shared_baseline[kind].values()), "invalid shared system ACL baseline"
        baseline = {**{key: row for key, row in template[kind].items() if not row["shared"]}, **shared_baseline[kind]}
        differences = [key for key in sorted(set(current[kind]) | set(baseline))
                       if key not in current[kind] or key not in baseline
                       or current[kind][key]["acl"] != baseline[key]["acl"]
                       or current[kind][key]["shared"] != baseline[key]["shared"]]
        if differences:
            failures.append(f"system {label} ACL differs from template1: {differences[:4]!r}")
        protected = {key for key, row in baseline.items() if not row["public_select"]} & set(current[kind])
        if kind == "relations":
            targets = ",".join(current[kind][key]["oid"] for key in sorted(protected))
            sql = f"SELECT r.rolname,n.nspname,c.relname,has_table_privilege(r.oid,c.oid,'SELECT') FROM pg_roles r CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE r.rolname IN ({names}) AND c.oid IN ({targets or 'NULL'}) ORDER BY 1,2,3"
        else:
            targets = ",".join(f"({current[kind][key]['oid']},{current[kind][key]['attnum']})" for key in sorted(protected))
            sql = f"SELECT r.rolname,n.nspname,c.relname,a.attname,has_column_privilege(r.oid,c.oid,a.attnum,'SELECT') FROM pg_roles r CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace JOIN pg_attribute a ON a.attrelid=c.oid WHERE r.rolname IN ({names}) AND (c.oid,a.attnum) IN ({targets or '(NULL,NULL)'}) ORDER BY 1,2,3,4"
        actual = rows(pg, CATALOG_PATH + sql)
        # Builtin-role grants inherited through the policy memberships (pg_monitor).
        allowed = {tuple(row) for row in policy["system_select"]}
        expected = sorted([[role, *key, "t" if (role, *key[:2]) in allowed else "f"] for role in policy["roles"] for key in protected])
        if actual != expected:
            actual_set, expected_set = {tuple(row) for row in actual}, {tuple(row) for row in expected}
            extra = sorted(actual_set - expected_set)
            missing = sorted(expected_set - actual_set)
            failures.append(f"effective SELECT on baseline PUBLIC-protected system {kind}: extra={extra[:4]!r} missing={missing[:4]!r}")
    assert not failures, "; ".join(failures)


def rows(pg: Any, sql: str) -> list[list[str]]:
    output = pg.run(sql)
    return [line.split("\t") for line in output.splitlines()] if output else []


def equal(actual: Any, expected: Any, label: str) -> None:
    if actual != expected:
        if isinstance(actual, list) and isinstance(expected, list):
            missing = [row for row in expected if row not in actual]
            extra = [row for row in actual if row not in expected]
            raise AssertionError(f"{label}: missing={missing[:4]!r} extra={extra[:4]!r}")
        raise AssertionError(f"{label}: actual={actual!r} expected={expected!r}")


def check_role_row_security(pg: Any) -> None:
    """2-40 / 3-02 S1 / 3-03 S1 / 4-07 S4: LOGIN readers of journal_maint tables keep role row_security=off."""
    for role in ("budget_sampler", "ingest_writer", "worker_reader", "ledger_journal", "failover"):
        config = pg.run(
            f"SELECT COALESCE(array_to_string(rolconfig, ','), '') FROM pg_roles WHERE rolname={literal(role)}"
        )
        if "row_security=off" not in config.split(","):
            raise AssertionError(f"role row_security=off: missing for {role} actual={config!r}")


def check_roles(pg: Any, policy: dict[str, Any]) -> None:
    names = ",".join(map(literal, policy["roles"]))
    actual = rows(pg, "SELECT rolname,rolcanlogin,rolsuper,rolcreatedb,rolcreaterole,rolinherit,rolreplication,rolbypassrls FROM pg_roles WHERE rolname !~ '^pg_' AND rolname <> 'postgres' ORDER BY rolname")
    expected = sorted([[name, "t" if name in policy["login"] else "f", "f", "f", "f", "f", "t" if name == "replicator" else "f", "f"] for name in policy["roles"]])
    equal(actual, expected, "roles/login/attributes")
    limits = infra_logins(policy)
    actual = rows(pg, f"SELECT rolname,rolconnlimit FROM pg_roles WHERE rolname IN ({names}) ORDER BY rolname")
    equal(actual, sorted([[name, str(limits.get(name, -1))] for name in policy["roles"]]), "role connection limits")
    check_role_row_security(pg)
    actual = rows(pg, f"SELECT pg_get_userbyid(roleid),pg_get_userbyid(member),pg_get_userbyid(grantor),inherit_option,set_option,admin_option FROM pg_auth_members WHERE roleid IN (SELECT oid FROM pg_roles WHERE rolname IN ({names})) OR member IN (SELECT oid FROM pg_roles WHERE rolname IN ({names})) ORDER BY 1,2,3")
    flag = {True: "t", False: "f"}
    expected = sorted([[role, member, grantor, flag[inherit], flag[set_option], flag[admin]] for role, member, grantor, inherit, set_option, admin in policy["memberships"]])
    equal(actual, expected, "memberships including incoming SET ROLE")
    actual = rows(pg, f"SELECT r.rolname,target.rolname,pg_has_role(r.oid,target.oid,'USAGE'),pg_has_role(r.oid,target.oid,'SET') FROM pg_roles r CROSS JOIN pg_roles target WHERE r.rolname IN ({names}) AND r.oid<>target.oid AND (pg_has_role(r.oid,target.oid,'USAGE') OR pg_has_role(r.oid,target.oid,'SET')) ORDER BY 1,2")
    expected = sorted([[role, target, "t", "f"] for role, targets in policy["inherited_roles"].items() for target in targets])
    equal(actual, expected, "transitive inherit/SET ROLE including builtins")
    # pg_shdepend is cluster-wide; local fixture grants in other clones are
    # irrelevant, while shared dependencies (dbid=0) remain security-sensitive.
    restricted = ",".join(map(literal, [*policy["future_roles"], "journal_operator"]))
    dependencies = f"FROM pg_shdepend d JOIN pg_roles r ON r.oid=d.refobjid WHERE d.refclassid='pg_authid'::regclass AND d.dbid IN (0,(SELECT oid FROM pg_database WHERE datname=current_database())) AND r.rolname IN ({restricted})"
    equal(pg.run(f"SELECT count(*) {dependencies} AND d.deptype='o'"), "0", "operator/future role ownership")
    # The operator's ordinary ACLs are checked in the exact capabilities,
    # grant and catalog matrices, which cover only relations, schemas and the
    # database. Still forbid initial ACLs, RLS policies and any other ACL.
    equal(pg.run(f"SELECT count(*) {dependencies} AND d.deptype IN ('a','i','r') "
                 f"AND NOT (d.deptype='a' AND r.rolname='journal_operator' AND {OPERATOR_ACL_CLASSES})"),
          "0", "operator/future role ACL/initial ACL/policy dependencies")


def check_objects(pg: Any, policy: dict[str, Any]) -> list[list[str]]:
    equal(pg.run("SELECT pg_get_userbyid(nspowner) FROM pg_namespace WHERE nspname='journal'"), policy["schema_owner"], "schema ownership")
    equal(pg.run("SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname=current_database()"), "postgres", "fixture database ownership")
    equal(pg.run("SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace AND relkind IN ('r','p','v','m','f','S') AND relname<>'_sqlx_migrations'"), "0", "no unexpected public relations")
    actual = rows(pg, "SELECT c.relname,c.relkind,c.relpersistence,pg_get_userbyid(c.relowner) FROM pg_class c WHERE c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p','v','m','f','S') ORDER BY c.relname")
    expected = [[name, kind, "p", owner] for name, (kind, owner) in policy["tables"].items()]
    expected += [["event_seq", "S", "p", "journal_maint"], ["privacy_incident_incident_seq_seq", "S", "p", "journal_owner"]]
    equal(actual, sorted(expected), "exact LOGGED relation inventory/owners")
    manifest = json.loads((Path(__file__).resolve().parents[2] / "migrations/journal/schema_manifest.json").read_text())
    equal(set(manifest["tables"]), set(policy["tables"]), "policy/manifest table inventory")
    columns = rows(pg, "SELECT c.relname,a.attname,format_type(a.atttypid,a.atttypmod) FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid WHERE c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped ORDER BY 1,2")
    equal(columns, sorted([[table, column, spec["type"]] for table, entry in manifest["tables"].items() for column, spec in entry["columns"].items()]), "all SQL column mappings")
    equal(rows(pg, "SELECT p.proname,pg_get_function_identity_arguments(p.oid) FROM pg_proc p WHERE p.pronamespace IN ('journal'::regnamespace,'public'::regnamespace) ORDER BY 1,2"), [[entry["name"], entry["arguments"]] for entry in policy["functions"]], "routine inventory including all overloads")
    equal(pg.run("SELECT count(*) FROM pg_statistic_ext WHERE stxnamespace='journal'::regnamespace"), "0", "no extended statistics")
    equal(pg.run("SELECT count(*) FROM pg_statistic s JOIN pg_class c ON c.oid=s.starelid JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=s.staattnum WHERE c.relnamespace='journal'::regnamespace AND (a.atttypid IN ('text'::regtype,'bytea'::regtype,'jsonb'::regtype) OR a.atttypid IN (SELECT oid FROM pg_type WHERE typcategory='A'))"), "0", "no preexisting sensitive statistics")
    # S1 has no expression allowlist: even integer/array results can reveal
    # sensitive inputs. A zero target does not prove old statistics are gone.
    equal(pg.run("SELECT count(*) FROM pg_statistic s JOIN pg_index i ON i.indexrelid=s.starelid JOIN pg_class c ON c.oid=i.indexrelid WHERE c.relnamespace='journal'::regnamespace AND i.indexprs IS NOT NULL AND s.staattnum>0 AND s.staattnum<=i.indnkeyatts AND i.indkey[s.staattnum-1]=0"), "0", "no preexisting expression-index statistics")
    equal(pg.run("SELECT count(*) FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid WHERE c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped AND (a.atttypid IN ('text'::regtype,'bytea'::regtype,'jsonb'::regtype) OR a.atttypid IN (SELECT oid FROM pg_type WHERE typcategory='A')) AND a.attstattarget IS DISTINCT FROM 0"), "0", "sensitive parent/leaf statistics targets")
    equal(pg.run("SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_attribute a ON a.attrelid=c.oid WHERE c.relnamespace='journal'::regnamespace AND i.indexprs IS NOT NULL AND a.attnum>0 AND a.attnum<=i.indnkeyatts AND i.indkey[a.attnum-1]=0 AND a.attstattarget IS DISTINCT FROM 0"), "0", "sensitive expression-index statistics targets")
    equal(pg.run("SELECT count(*) FROM pg_inherits WHERE inhparent IN ('journal.event'::regclass,'journal.dedup_event_key'::regclass,'journal.dedup_business_key'::regclass)"), "0", "no initial leaves/default partition")
    equal(pg.run("SELECT seqtypid='bigint'::regtype AND seqstart=1 AND seqmin=1 AND seqmax=1099511627776 AND seqincrement=1 AND seqcache=1 AND NOT seqcycle FROM pg_sequence WHERE seqrelid=pg_get_serial_sequence('journal.event','seq')::regclass"), "t", "identity R1/cache/no-cycle")
    equal(pg.run("SELECT attidentity FROM pg_attribute WHERE attrelid='journal.event'::regclass AND attname='seq'"), "a", "GENERATED ALWAYS identity")
    return actual


def check_partition_schema(pg: Any, policy: dict[str, Any]) -> None:
    """S5 (council В-3): the leaf schema's owner and exact raw ACL; one named
    BEFORE ROW trigger that calls `budget_snapshot_legacy_window` for the N-1
    sampler, and no other user trigger, rule, policy or RLS on the journal
    tables; nothing in the leaf schema of a fresh migration; no routine of
    journal_maint beyond its fixed installer."""
    leaves = policy["partition_schema"]
    holders = sorted(set(leaves["usage"]) | set(leaves["create"]))
    raw = "{" + ",".join([f"{leaves['owner']}=UC/{leaves['owner']}"] + [
        f"{role}={'U' if role in leaves['usage'] else ''}{'C' if role in leaves['create'] else ''}/{leaves['owner']}" for role in holders]) + "}"
    equal(rows(pg, f"SELECT pg_get_userbyid(n.nspowner),COALESCE(n.nspacl::text,'null') FROM pg_namespace n WHERE n.nspname={literal(leaves['name'])}"),
          [[leaves["owner"], raw]], "raw partition schema ACL")
    schema = literal(policy["partition_schema"]["name"])
    tables = "c.relnamespace IN ('journal'::regnamespace," + schema + "::regnamespace) AND c.relkind IN ('r','p')"
    # 2-06: the only user trigger. It stamps window_start for the N-1 sampler.
    # tgtype 23 is BEFORE (2) + INSERT (4) + UPDATE (16) + FOR EACH ROW (1).
    # A same-named trigger that calls another function, or fires on another
    # event, misses this predicate and fails both checks below.
    legacy = ("t.tgname = 'budget_snapshot_legacy_window' AND c.relname = 'budget_snapshot' "
              "AND c.relnamespace = 'journal'::regnamespace AND NOT t.tgisinternal "
              "AND t.tgfoid = 'journal.budget_snapshot_legacy_window()'::regprocedure "
              "AND t.tgtype = 23 AND t.tgenabled = 'O' AND t.tgqual IS NULL")
    equal(pg.run(f"SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid WHERE {legacy}"),
          "1", "legacy quota window trigger")
    found = pg.run(f"""SELECT (SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid WHERE {tables} AND NOT t.tgisinternal AND NOT ({legacy}))
      + (SELECT count(*) FROM pg_rewrite r JOIN pg_class c ON c.oid=r.ev_class WHERE {tables})
      + (SELECT count(*) FROM pg_policy p JOIN pg_class c ON c.oid=p.polrelid WHERE {tables})
      + (SELECT count(*) FROM pg_class c WHERE {tables} AND (c.relrowsecurity OR c.relforcerowsecurity))""")
    equal(found, "0", "no triggers, rules, policies or RLS on journal tables")
    equal(pg.run(f"SELECT (SELECT count(*) FROM pg_class WHERE relnamespace={schema}::regnamespace) + (SELECT count(*) FROM pg_proc WHERE pronamespace={schema}::regnamespace) + (SELECT count(*) FROM pg_type WHERE typnamespace={schema}::regnamespace)"),
          "0", "empty leaf schema after migration")
    equal(pg.run("SELECT count(*) FROM pg_proc WHERE proowner='journal_maint'::regrole AND proname<>'install_generation_bounds'"), "0", "no journal_maint routines")


def check_owner_no_maint_dml(pg: Any) -> None:
    """2-40 council: journal_owner holds no DML on journal_maint-owned tables."""
    found = rows(
        pg,
        "SELECT c.relname,p FROM pg_class c CROSS JOIN unnest(ARRAY['INSERT','UPDATE','DELETE','TRUNCATE']) p "
        "WHERE c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p','v','m','f') "
        "AND pg_get_userbyid(c.relowner)='journal_maint' AND has_table_privilege('journal_owner',c.oid,p) ORDER BY 1,2",
    )
    equal(found, [], "journal_owner DML on journal_maint objects")


def check_capabilities(pg: Any, policy: dict[str, Any], relations: list[list[str]]) -> None:
    names = ",".join(map(literal, policy["roles"]))
    actual = rows(pg, f"SELECT rolname,p,has_database_privilege(rolname,current_database(),p) FROM pg_roles CROSS JOIN unnest(ARRAY['CONNECT','CREATE','TEMP']) p WHERE rolname IN ({names}) ORDER BY 1,2")
    # Effective rights include those inherited from journal roles (journal_installer, 4-07 S4).
    eff = {role: effective_roles(policy, role) for role in policy["roles"]}
    expected = sorted([[role, p, "t" if p == "CONNECT" and eff[role] & set(policy["connect"]) else "f"] for role in policy["roles"] for p in ("CONNECT", "CREATE", "TEMP")])
    equal(actual, expected, "exact database capabilities")
    actual = rows(pg, f"SELECT rolname,nspname,has_schema_privilege(rolname,n.oid,'USAGE'),has_schema_privilege(rolname,n.oid,'CREATE') FROM pg_roles CROSS JOIN pg_namespace n WHERE rolname IN ({names}) AND nspname !~ '^pg_' AND nspname<>'information_schema' ORDER BY 1,2")
    expected = sorted([[role, schema, "t" if schema == "journal" and eff[role] & set(policy["schema_usage"]) else "f", "t" if schema == "journal" and policy["schema_owner"] in eff[role] else "f"] for role in policy["roles"] for schema in ("journal", "public")])
    leaves = policy["partition_schema"]
    expected = sorted(expected + [[role, leaves["name"], "t" if eff[role] & set(leaves["usage"]) or leaves["owner"] in eff[role] else "f",
                                   "t" if eff[role] & set(leaves["create"]) or leaves["owner"] in eff[role] else "f"] for role in policy["roles"]])
    equal(actual, expected, "exact schema capabilities")
    # Explicit before the full matrix: council 2-40 (b) — red when journal_owner gets DML on maint tables.
    check_owner_no_maint_dml(pg)
    actual = rows(pg, f"SELECT rolname,relname,p,has_table_privilege(rolname,c.oid,p) FROM pg_roles CROSS JOIN pg_class c CROSS JOIN unnest(ARRAY[{','.join(map(literal, TABLE_RIGHTS))}]) p WHERE rolname IN ({names}) AND c.relnamespace='journal'::regnamespace AND c.relkind<>'S' AND c.relkind IN ('r','p','v','m','f') ORDER BY 1,2,3")
    expected = sorted([[role, name, p, "t" if table_allowed(policy, role, name, p, owner) else "f"] for role in policy["roles"] for name, kind, _, owner in relations if kind != "S" for p in TABLE_RIGHTS])
    equal(actual, expected, "exact effective table ACL (missing and extra)")
    actual = rows(pg, f"SELECT rolname,c.relname,a.attname,p,has_column_privilege(rolname,c.oid,a.attnum,p) FROM pg_roles CROSS JOIN pg_class c JOIN pg_attribute a ON a.attrelid=c.oid CROSS JOIN unnest(ARRAY[{','.join(map(literal, COLUMN_RIGHTS))}]) p WHERE rolname IN ({names}) AND c.relnamespace='journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped ORDER BY 1,2,3,4")
    owners = {name: owner for name, kind, _, owner in relations if kind != "S"}
    expected = [[role, name, column, p, "t" if table_allowed(policy, role, name, p, owners[name]) or any(
        column in policy["column_grants"].get(holder, {}).get(name, {}).get(p, []) for holder in eff[role]) else "f"] for role, name, column, p, _ in actual]
    equal(actual, expected, "exact effective column ACL including secrets")
    actual = rows(pg, f"SELECT rolname,relname,p,has_sequence_privilege(rolname,c.oid,p) FROM pg_roles CROSS JOIN pg_class c CROSS JOIN unnest(ARRAY['SELECT','UPDATE','USAGE']) p WHERE rolname IN ({names}) AND c.relnamespace='journal'::regnamespace AND c.relkind='S' ORDER BY 1,2,3")
    expected = sorted([[role, name, p, "t" if owner in eff[role] else "f"] for role in policy["roles"] for name, kind, _, owner in relations if kind == "S" for p in ("SELECT", "UPDATE", "USAGE")])
    equal(actual, expected, "exact effective sequence ACL")
    equal(pg.run(f"SELECT count(*) FROM pg_roles r CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE r.rolname IN ({names}) AND n.nspname !~ '^pg_' AND n.nspname NOT IN ('journal','information_schema') AND c.relkind IN ('r','p','v','m','f') AND has_table_privilege(r.oid,c.oid,'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN')"), "0", "no runtime access to migration metadata/other schemas")


def table_allowed(policy: dict[str, Any], role: str, table: str, right: str, owner: str) -> bool:
    return any(holder == owner or (holder == "journal_maint" and table in policy["maint_select"] and right == "SELECT")
               or right in policy["table_grants"].get(holder, {}).get(table, []) for holder in effective_roles(policy, role))


def grant_rows(policy: dict[str, Any]) -> tuple[list[list[str]], list[list[str]]]:
    """Expected non-owner relation and column ACL items (grant option never)."""
    relations = [[table, "journal_maint", "SELECT", "f"] for table in policy["maint_select"]]
    relations += [[table, role, right, "f"] for role, tables in policy["table_grants"].items() for table, rights in tables.items() for right in rights]
    columns = [[table, column, role, right, "f"] for role, tables in policy["column_grants"].items()
               for table, rights in tables.items() for right, names in rights.items() for column in names]
    return sorted(relations), sorted(columns)


def check_defaults(pg: Any, policy: dict[str, Any]) -> None:
    equal(pg.run("SELECT count(*) FROM pg_namespace n CROSS JOIN LATERAL aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE n.nspname IN ('journal','public') AND a.grantee=0"), "0", "PUBLIC schema")
    equal(pg.run("SELECT count(*) FROM pg_database d CROSS JOIN LATERAL aclexplode(COALESCE(d.datacl,acldefault('d',d.datdba))) a WHERE d.datname=current_database() AND a.grantee=0"), "0", "PUBLIC database")
    equal(pg.run("SELECT count(*) FROM pg_class c CROSS JOIN LATERAL aclexplode(COALESCE(c.relacl,acldefault(CASE WHEN c.relkind='S' THEN 's'::\"char\" ELSE 'r'::\"char\" END,c.relowner))) a WHERE c.relnamespace='journal'::regnamespace AND a.grantee=0"), "0", "PUBLIC relation")
    equal(pg.run("SELECT count(*) FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid CROSS JOIN LATERAL aclexplode(a.attacl) x WHERE c.relnamespace='journal'::regnamespace AND x.grantee=0"), "0", "PUBLIC columns")
    relations, columns = grant_rows(policy)
    equal(rows(pg, "SELECT c.relname,pg_get_userbyid(a.grantee),a.privilege_type,a.is_grantable FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a WHERE c.relnamespace='journal'::regnamespace AND (a.is_grantable OR a.grantee<>c.relowner) ORDER BY 1,2,3"), relations, "raw relation ACL outsiders/grant options")
    equal(rows(pg, "SELECT c.relname,a.attname,pg_get_userbyid(x.grantee),x.privilege_type,x.is_grantable FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid CROSS JOIN LATERAL aclexplode(a.attacl) x WHERE c.relnamespace='journal'::regnamespace ORDER BY 1,2,3,4"), columns, "no hidden column ACL/grant options")
    usage = sorted([[role, "USAGE", "f"] for role in policy["schema_usage"] if role != policy["schema_owner"]])
    equal(rows(pg, "SELECT pg_get_userbyid(a.grantee),a.privilege_type,a.is_grantable FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a WHERE n.nspname='journal' AND (a.is_grantable OR a.grantee<>n.nspowner) ORDER BY 1,2"), usage, "raw schema ACL")
    equal(pg.run("SELECT count(*) FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a WHERE n.nspname='public' AND a.grantee<>n.nspowner"), "0", "raw public schema ACL outsiders")
    connect = sorted([[role, "CONNECT", "f"] for role in policy["connect"]])
    equal(rows(pg, "SELECT pg_get_userbyid(a.grantee),a.privilege_type,a.is_grantable FROM pg_database d CROSS JOIN LATERAL aclexplode(d.datacl) a WHERE d.datname=current_database() AND a.grantee<>d.datdba ORDER BY 1,2"), connect, "raw database ACL outsiders")
    # Compare the entire catalog, not only exploded entries: an unexpected
    # empty ACL, another creator/schema/type (including large objects), or a
    # missing row must fail. NULL and '{}' never mean hard-wired defaults here.
    actual = rows(pg, "SELECT pg_get_userbyid(defaclrole),defaclnamespace,defaclobjtype FROM pg_default_acl ORDER BY 1,2,3")
    equal(actual, sorted(policy["default_acl"]), "exact default ACL rows missing/extra")
    actual = rows(pg, "SELECT pg_get_userbyid(d.defaclrole),d.defaclnamespace,d.defaclobjtype,pg_get_userbyid(a.grantor),CASE WHEN a.grantee=0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee) END,a.privilege_type,a.is_grantable FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a ORDER BY 1,2,3,4,5,6,7")
    equal(actual, sorted(policy["default_acl_grants"]), "exact default ACL grants missing/extra")


def check_seed_domain(pg: Any) -> None:
    """Seeded signed rows coexist with the raw sampler's nonnegative domain."""
    equal(pg.run("SELECT a.attnotnull,pg_get_expr(d.adbin,d.adrelid) FROM pg_attribute a JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum WHERE a.attrelid='journal.quota_usage'::regclass AND a.attname='seeded' AND NOT a.attisdropped"), "t\tfalse", "quota seeded NOT NULL default false")
    equal(pg.run("SELECT convalidated,regexp_replace(pg_get_expr(conbin,conrelid),'[[:space:]()]','','g') FROM pg_constraint WHERE conrelid='journal.quota_usage'::regclass AND conname='quota_usage_count_check' AND contype='c'"), "t\tcount>=0ORseeded", "quota raw/seeded count domain")


COUNTED_CHECKS = {
    "epoch": "counted_epoch>=1ANDcounted_epoch<=8388607",
    "scope": "scope='global'::textORcounted_epochISNULLANDcounted_txidISNULL",
    "origin": "counted_epochISNOTNULLORcounted_txidISNULL",
}


def check_counted_domain(pg: Any) -> None:
    """Exact validated cut invariants; nullable columns have no guessed default."""
    for name, expression in COUNTED_CHECKS.items():
        equal(pg.run("SELECT convalidated,regexp_replace(pg_get_expr(conbin,conrelid),'[[:space:]()]','','g') FROM pg_constraint "
                     f"WHERE conrelid='journal.budget_snapshot'::regclass AND conname='budget_snapshot_counted_{name}_check' AND contype='c'"),
              "t\t" + expression, f"counted {name} domain")
    equal(pg.run("SELECT count(*) FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum "
                 "WHERE a.attrelid='journal.budget_snapshot'::regclass AND a.attname IN ('counted_epoch','counted_txid') "
                 "AND NOT a.attisdropped AND NOT a.attnotnull AND d.oid IS NULL"), "2", "counted nullable no-default columns")


# 2-38: a quota row carries the window its count was summed over, and only a
# quota row carries one. Admission reads the pair, so a weakened constraint
# would let a count of another window meet the current window's limits.
WINDOW_CHECK = "scope='quota'::text=window_startISNOTNULL"


def check_window_domain(pg: Any) -> None:
    """Exact validated window invariant; the column has no guessed default."""
    equal(pg.run("SELECT convalidated,regexp_replace(pg_get_expr(conbin,conrelid),'[[:space:]()]','','g') FROM pg_constraint "
                 "WHERE conrelid='journal.budget_snapshot'::regclass AND conname='budget_snapshot_window_start_scope_check' AND contype='c'"),
          "t\t" + WINDOW_CHECK, "quota window domain")
    equal(pg.run("SELECT count(*) FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum "
                 "WHERE a.attrelid='journal.budget_snapshot'::regclass AND a.attname='window_start' "
                 "AND NOT a.attisdropped AND NOT a.attnotnull AND d.oid IS NULL"), "1", "window nullable no-default column")


def check(pg: Any, policy: dict[str, Any] | None = None) -> None:
    policy = policy or load()
    check_roles(pg, policy)
    relations = check_objects(pg, policy)
    check_capabilities(pg, policy, relations)
    check_functions(pg, policy)
    check_advisory_functions(pg, policy)
    check_catalog_functions(pg, policy)
    check_system_relations(pg, policy, getattr(pg, "shared_system_acl", None))
    check_defaults(pg, policy)
    check_seed_domain(pg)
    check_counted_domain(pg)
    check_window_domain(pg)
    check_partition_schema(pg, policy)
    check_database_settings(pg, policy)
    catalog.check(pg, policy, function_policy=function_allowances(policy), parameter_policy=parameter_allowances(policy))
    print(f"journal-acl: {policy['version']} exact ACL (S3 ingest_writer + S4 journal_guard + S5 journal_maint + S6 budget_sampler + 3-02 worker_reader + 3-03 ledger_journal + 4-07 failover + 4-08 journal_operator allowlists, other runtime roles closed) + {len(policy['functions'])} routines PASS", flush=True)
