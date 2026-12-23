"""Bounded attempt2 table cleanup; never expands the historical relation allowlist."""
from __future__ import annotations

import json
import re
import time
from typing import Any

from c_freeze_v4 import fixtures
from c_runtime import NamedPg
from runtime import ROOT, digest, execute

ALLOWLIST = ROOT / "results/2-10c-stage1/freeze-v4-fixtures.json"
SCHEMAS = frozenset({"journal_c210", "journal_c210_witness"})


def identifier(value: str) -> str:
    if not re.fullmatch(r"[a-z_][a-z_0-9]*", value):
        raise ValueError("BLOCKED: invalid identifier")
    return '"' + value + '"'


def load_allowlist() -> tuple[tuple[str, str, str], ...]:
    rows = tuple(tuple(row) for row in json.loads(ALLOWLIST.read_text())["existing_create_targets"])
    if len(rows) != 300 or len(set(rows)) != 300:
        raise ValueError("BLOCKED: historical allowlist must contain exactly 300 unique relations")
    for schema, name, kind in rows:
        if schema not in SCHEMAS or kind not in {"p", "r", "i", "I"}:
            raise ValueError("BLOCKED: relation outside permitted schemas/kinds")
        identifier(name)
    return rows


def preserved(admin: NamedPg) -> dict[str, Any]:
    return {
        "journal": admin.bound("SELECT c.oid::text,c.relname,c.relkind::text,c.relfilenode::text,c.reltuples::text,c.relpages::text,c.relowner::regrole::text,c.relacl::text,pg_get_expr(c.relpartbound,c.oid) FROM pg_class c WHERE c.relnamespace='journal'::regnamespace ORDER BY c.oid", []),
        "row_count_method": "pg_class.reltuples catalog estimates only; no row scan before cleanup",
        "schemas": admin.bound("SELECT oid::text,nspname,nspowner::regrole::text,nspacl::text FROM pg_namespace WHERE nspname IN ('journal','journal_c210','journal_c210_witness') ORDER BY oid", []),
        "roles": admin.bound("SELECT oid::text,rolname,rolsuper::text,rolinherit::text,rolcreaterole::text,rolcreatedb::text,rolcanlogin::text,rolreplication::text,rolbypassrls::text,rolconnlimit::text,rolconfig::text FROM pg_roles ORDER BY oid", []),
        "functions": admin.bound("SELECT p.oid::text,n.nspname,p.proname,p.proowner::regrole::text,p.proacl::text,p.prosecdef::text,pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace WHERE n.nspname IN ('journal','journal_c210','journal_c210_witness') ORDER BY p.oid", []),
    }


def relations(admin: NamedPg) -> list[list[str]]:
    return admin.bound("SELECT n.nspname,c.relname,c.relkind::text,c.oid::text,c.relfilenode::text,c.relowner::regrole::text,c.relacl::text,c.reltoastrelid::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname IN ('journal_c210','journal_c210_witness') ORDER BY n.nspname,c.relname", [])


def outside_relations(admin: NamedPg, rows: list[list[str]]) -> list[list[str]]:
    # A table DROP implicitly removes TOAST/index relations. Even those must be
    # explicit historical allowlist entries: no internal-object exemption.
    ids = "{" + ",".join(row[3] for row in rows) + "}"
    closure = admin.bound("WITH RECURSIVE affected(oid) AS (SELECT unnest($1::oid[]) UNION SELECT d.objid FROM pg_depend d JOIN affected a ON a.oid=d.refobjid WHERE d.classid='pg_class'::regclass AND d.refclassid='pg_class'::regclass) SELECT n.nspname,c.relname,c.relkind::text,c.oid::text,c.relfilenode::text FROM affected a JOIN pg_class c ON c.oid=a.oid JOIN pg_namespace n ON n.oid=c.relnamespace ORDER BY 1,2", [ids])
    allowed = {(row[0], row[1], row[2]) for row in load_allowlist()}
    return [row for row in closure if tuple(row[:3]) not in allowed]


def lock_and_revalidate(admin: NamedPg, targets: list[list[str]],
                        all_rows: list[list[str]], before: dict[str, Any]) -> dict[str, Any]:
    # Recursive table locks also pin partition attachments. All explicit lock
    # names come from the allowlist; a raced off-list descendant is detected
    # under the acquired locks and never dropped.
    tables = [row for row in targets if row[2] in {"p", "r"}]
    names = [identifier(row[0]) + "." + identifier(row[1]) for row in tables]
    if not names or any(row[0] not in SCHEMAS for row in tables):
        raise RuntimeError("BLOCKED: invalid table lock targets")
    execute(admin, "SET LOCAL lock_timeout='2s'")
    execute(admin, "LOCK TABLE " + ",".join(names) + " IN ACCESS EXCLUSIVE MODE")
    current_rows = relations(admin)
    current = preserved(admin)
    if current_rows != all_rows or current != before:
        raise RuntimeError("BLOCKED: identities/schema/schema owners changed during lock acquisition")
    affected = outside_relations(admin, targets)
    if affected:
        raise RuntimeError("BLOCKED: locked dependency closure includes off-allowlist relations: " + json.dumps(affected))
    return {"status": "PASS", "mode": "ACCESS EXCLUSIVE; recursive descendants",
            "explicit_tables": names, "identities_schema_owners_revalidated": True,
            "outside_allowlist_relations_affected": affected}


def cleanup(quiet: Any) -> dict[str, Any]:
    started = time.time_ns()
    allowed = load_allowlist()
    result: dict[str, Any] = {"allowlist": str(ALLOWLIST.relative_to(ROOT)),
                              "allowlist_sha256": digest(ALLOWLIST), "allowlist_count": len(allowed),
                              "started_utc_ns": started, "drop_statements": [],
                              "outside_measured_windows": True, "forced_checkpoint": False,
                              "physical_attempt3_executed": False}
    quiet.wait()
    with NamedPg(application="c210-attempt2-cleanup") as admin:
        before = preserved(admin)
        rows = relations(admin)
        result["before"] = {"preserved": before, "relations": rows}
        allowed_names = {(row[0], row[1]) for row in allowed}
        targets = [row for row in rows if (row[0], row[1]) in allowed_names]
        unrelated = [row for row in rows if (row[0], row[1]) not in allowed_names]
        existing = {(row[0], row[1], row[2]) for row in targets}
        fresh_before = fixtures()
        result["fresh_setup_before"] = fresh_before
        result["unrelated_relations_before"] = unrelated
        result["planned_drop_statements"] = [
            "DROP TABLE " + identifier(row[0]) + "." + identifier(row[1]) + " RESTRICT"
            for row in targets if row[2] == "p" or row[1] in
            {"retired_rows", "writer_generation", "physical_inventory"}]
        affected_outside = outside_relations(admin, targets)
        result["outside_allowlist_relations_affected"] = affected_outside
        blockers = (["existing CREATE targets differ from exact historical allowlist"]
                    if existing != set(allowed) or
                    {tuple(row) for row in fresh_before["existing_create_targets"]} != set(allowed) else [])
        if affected_outside:
            blockers.append("DROP would remove relations outside exact 300-object allowlist; no DROP authorized")
        result["status"] = "BLOCKED" if blockers else "PENDING"
        result["blockers"] = blockers
        if not blockers:
            quiet.wait()
            execute(admin, "BEGIN")
            try:
                result["locked_revalidation"] = lock_and_revalidate(admin, targets, rows, before)
                # Parent DROP also removes attached partitions and their indexes.
                roots = [row for row in targets if row[2] == "p" or row[1] in
                         {"retired_rows", "writer_generation", "physical_inventory"}]
                for schema, name, _, oid, _, owner, *_ in roots:
                    current = admin.bound("SELECT n.nspname,c.relname,c.oid::text,c.relowner::regrole::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE c.oid=$1::oid", [oid])
                    if schema not in SCHEMAS or current != [[schema, name, oid, owner]]:
                        raise RuntimeError("BLOCKED: pre-DROP identity/schema mismatch")
                    schema_owner = admin.bound("SELECT nspowner::regrole::text FROM pg_namespace WHERE nspname=$1", [schema])
                    expected_owner = [row[2] for row in before["schemas"] if row[1] == schema]
                    if len(expected_owner) != 1 or schema_owner != [[expected_owner[0]]]:
                        raise RuntimeError("BLOCKED: schema owner unavailable or changed")
                    execute(admin, "SET LOCAL ROLE " + identifier(schema_owner[0][0]))
                    statement = "DROP TABLE " + identifier(schema) + "." + identifier(name) + " RESTRICT"
                    execute(admin, statement)
                    result["drop_statements"] = [*result["drop_statements"], statement]
                    execute(admin, "RESET ROLE")
                if preserved(admin) != before or relations(admin) != unrelated:
                    raise RuntimeError("BLOCKED: preserved snapshot changed or relations remain")
                execute(admin, "COMMIT")
                result["status"] = "PASS"
            except Exception as error:
                execute(admin, "ROLLBACK")
                result["status"] = "BLOCKED"
                result["blockers"] = [str(error)]
                result["transaction_rolled_back"] = True
        after = preserved(admin)
        after_rows = relations(admin)
        result["after"] = {"preserved": after, "relations": after_rows}
        result["unrelated_relations_after"] = [row for row in after_rows
            if (row[0], row[1]) not in allowed_names]
        result["unrelated_relations_equal"] = result["unrelated_relations_before"] == result["unrelated_relations_after"]
        result["preserved_equal"] = before == after
        if not result["preserved_equal"]:
            result["status"] = "BLOCKED"
            result["blockers"] = [*result["blockers"], "journal/schema/roles/functions before-after mismatch"]
    result["fresh_setup"] = fixtures()
    result["fresh_setup_conflict_count"] = len(result["fresh_setup"]["existing_create_targets"]) + sum(
        row[0] == "journal_c210_witness" for row in result["fresh_setup"]["schemas"]) + sum(
        row[1:3] == ["journal_c210_witness", "inventory_readback"] for row in before.get("functions", []))
    result["finished_utc_ns"] = time.time_ns()
    return result
