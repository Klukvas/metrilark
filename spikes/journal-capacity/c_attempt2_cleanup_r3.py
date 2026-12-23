"""Attempt2 cleanup under the owner's semantic root/dependency authorization.

Only seven named roots may occur in DROP statements. Catalog provenance, not
name patterns, bounds implicit deletions. Every mutation is transactional.
"""
from __future__ import annotations

import ast
from collections import defaultdict, deque
import inspect
import json
import time
from typing import Any
from unittest.mock import patch

import c_attempt2_cleanup as historical
import c_attempt2_cleanup_r2 as previous
import c_lifecycle
import c_readback
from c_freeze_v4 import fixtures
from c_runtime import NamedPg
from runtime import ROOT, digest, execute

TABLES = ("journal_c210.physical_business", "journal_c210.physical_event",
          "journal_c210.retired_rows", "journal_c210.writer_generation",
          "journal_c210_witness.physical_inventory")
FUNCTION = "journal_c210_witness.inventory_readback(text)"
WITNESS = "journal_c210_witness"
SCHEMAS = frozenset({"journal_c210", WITNESS, "pg_toast"})
CATALOG_LOCK = "LOCK TABLE " + ",".join("pg_catalog." + name for name in (
    "pg_class", "pg_attribute", "pg_type", "pg_constraint", "pg_attrdef",
    "pg_trigger", "pg_rewrite", "pg_policy", "pg_depend", "pg_shdepend",
    "pg_inherits", "pg_index", "pg_proc", "pg_namespace", "pg_event_trigger",
    "pg_authid", "pg_auth_members", "pg_default_acl")) + " IN SHARE MODE"
DEPENDENCIES = "SELECT classid::regclass::text,objid::text,objsubid::text,refclassid::regclass::text,refobjid::text,refobjsubid::text,deptype::text FROM pg_depend ORDER BY 1,2,3,4,5,6,7"
Node = tuple[str, str]


def graph(admin: NamedPg) -> tuple[list[list[str]], list[list[str]]]:
    dependencies = admin.bound(DEPENDENCIES, [])
    ownership = admin.bound("SELECT 'pg_class',inhrelid::text,'0','pg_class',inhparent::text,'0','partition' FROM pg_inherits UNION SELECT 'pg_class',indexrelid::text,'0','pg_class',indrelid::text,'0','index' FROM pg_index UNION SELECT 'pg_class',reltoastrelid::text,'0','pg_class',oid::text,'0','toast' FROM pg_class WHERE reltoastrelid<>0 ORDER BY 1,2,3,4,5,6,7", [])
    return dependencies, ownership


def closure(roots: list[dict[str, str]], dependencies: list[list[str]],
            ownership: list[list[str]]) -> dict[str, Any]:
    """Whole-object deletion includes its columns; retain subids on every edge."""
    children: dict[Node, list[list[str]]] = defaultdict(list)
    for edge in dependencies + ownership:
        if edge[6] in {"a", "i", "P", "S", "partition", "index", "toast"}:
            children[(edge[3], edge[4])].append(edge)
    origins: dict[Node, set[str]] = defaultdict(set)
    for root in roots:
        queue = deque([(root["catalog"], root["oid"])])
        while queue:
            node = queue.popleft()
            if root["name"] in origins[node]:
                continue
            origins[node].add(root["name"])
            queue.extend((edge[0], edge[1]) for edge in children[node])
    nodes = set(origins)
    incident = [edge for edge in dependencies + ownership
                if (edge[0], edge[1]) in nodes or (edge[3], edge[4]) in nodes]
    blockers = []
    for edge in incident:
        child, parent = (edge[0], edge[1]), (edge[3], edge[4])
        if parent in nodes and child not in nodes:
            blockers.append({"reason": "external dependent (including normal dependency)", "edge": edge})
        if child in nodes and parent not in nodes and edge[6] in {"i", "e", "P", "S"}:
            blockers.append({"reason": "internal/extension/partition owner outside roots", "edge": edge})
    return {"objects": [{"catalog": cat, "oid": oid, "roots": sorted(origins[(cat, oid)])}
                         for cat, oid in sorted(nodes)],
            "dependency_edges": incident, "blockers": blockers}


def identify(admin: NamedPg, objects: list[dict[str, Any]]) -> list[list[str]]:
    return admin.bound("SELECT o.catalog,o.oid,COALESCE(i.schema,CASE WHEN o.catalog='pg_namespace' THEN n.nspname END),i.type,i.identity,pg_describe_object(o.catalog::regclass,o.oid::oid,0) FROM jsonb_to_recordset($1::jsonb) AS o(catalog text,oid text) CROSS JOIN LATERAL pg_identify_object(o.catalog::regclass,o.oid::oid,0) i LEFT JOIN pg_namespace n ON o.catalog='pg_namespace' AND n.oid=o.oid::oid ORDER BY o.catalog,o.oid", [json.dumps(objects)])


def provenance(admin: NamedPg, snapshot: dict[str, Any]) -> dict[str, Any]:
    statements: list[str] = []
    # Capture install's actual DDL without a connection, SQL execution or setup.
    with patch.object(c_readback, "execute", side_effect=lambda _, sql: statements.append(sql)):
        c_readback.install(None)  # type: ignore[arg-type]
    tree = ast.parse(inspect.getsource(c_lifecycle.run))
    guarded = any(isinstance(node, ast.If) and ast.unparse(node.test) == "not resume_prepared"
                  and any(isinstance(call, ast.Call) and ast.unparse(call.func) == "readback.install"
                          for child in node.body for call in ast.walk(child)) for node in ast.walk(tree))
    required = [f"CREATE SCHEMA {WITNESS} AUTHORIZATION journal_owner",
                f"GRANT USAGE ON SCHEMA {WITNESS} TO journal_maint",
                f"ALTER FUNCTION {FUNCTION} OWNER TO journal_owner",
                f"REVOKE ALL ON FUNCTION {FUNCTION} FROM PUBLIC",
                f"GRANT EXECUTE ON FUNCTION {FUNCTION} TO journal_maint"]
    schema = [row for row in snapshot["schemas"] if row[1] == WITNESS]
    function = [row for row in snapshot["functions"] if row[1:3] == [WITNESS, "inventory_readback"]]
    acl = admin.bound("SELECT 'schema',r.rolname,a.privilege_type,a.is_grantable::text FROM pg_namespace n CROSS JOIN LATERAL aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a LEFT JOIN pg_roles r ON r.oid=a.grantee WHERE n.nspname=$1 UNION ALL SELECT 'function',r.rolname,a.privilege_type,a.is_grantable::text FROM pg_proc p CROSS JOIN LATERAL aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a LEFT JOIN pg_roles r ON r.oid=a.grantee WHERE p.oid=to_regprocedure($2) ORDER BY 1,2,3,4", [WITNESS, FUNCTION])
    expected_acl = sorted([["schema", "journal_owner", right, "false"] for right in ("CREATE", "USAGE")]
                          + [["schema", "journal_maint", "USAGE", "false"]]
                          + [["function", role, "EXECUTE", "false"] for role in ("journal_owner", "journal_maint")])
    identity = admin.bound("SELECT pg_get_function_identity_arguments(oid),prorettype::regtype::text FROM pg_proc WHERE oid=to_regprocedure($1)", [FUNCTION])
    defaults = admin.bound("SELECT d.oid::text,d.defaclrole::regrole::text,n.nspname,d.defaclobjtype::text,d.defaclacl::text FROM pg_default_acl d LEFT JOIN pg_namespace n ON n.oid=d.defaclnamespace WHERE d.defaclrole IN (current_user::regrole,'journal_owner'::regrole) AND d.defaclobjtype IN ('f','n') AND (d.defaclnamespace=0 OR n.nspname=$1) ORDER BY d.oid", [WITNESS])
    valid = (guarded and all(sql in statements for sql in required)
             and sum(sql.startswith(f"CREATE FUNCTION {WITNESS}.inventory_readback(run_id text) RETURNS jsonb ") for sql in statements) == 1
             and len(schema) == len(function) == 1
             and schema[0][2] == function[0][3] == "journal_owner"
             and function[0][5] == "true" and acl == expected_acl
             and identity == [["run_id text", "jsonb"]] and not defaults)
    return {"status": "PASS" if valid else "BLOCKED", "fresh_run_guard_verified": guarded,
            "path": "c_lifecycle.run(resume_prepared=False) -> c_readback.install",
            "source_sha256": {name: digest(ROOT / name) for name in ("c_lifecycle.py", "c_readback.py")},
            "install_statements_captured_without_execution": statements,
            "schema": schema, "function": function, "identity": identity,
            "acl": acl, "expected_acl": expected_acl,
            "relevant_default_acl": defaults,
            "default_acl_policy": "fail closed on overrides for installer/owner functions or schemas; empty catalog uses standard defaults followed by captured REVOKE/GRANT",
            "note": "Same identity/owner/ACL; historical function body may differ from current launcher."}


def plan(admin: NamedPg, snapshot: dict[str, Any], rows: list[list[str]]) -> dict[str, Any]:
    table_rows = [next((row for row in rows if row[0] + "." + row[1] == name), []) for name in TABLES]
    proof = provenance(admin, snapshot)
    blockers: list[Any] = []
    if any(not row for row in table_rows) or proof["status"] != "PASS":
        return {"status": "BLOCKED", "blockers": ["missing root or launcher identity/owner/ACL proof failed"], "provenance": proof, "objects": [], "roots": []}
    roots = [{"catalog": "pg_class", "oid": row[3], "name": name,
              "statement": "DROP TABLE " + ".".join(historical.identifier(part) for part in name.split(".")) + " RESTRICT"}
             for name, row in zip(TABLES, table_rows)]
    roots += [{"catalog": "pg_proc", "oid": proof["function"][0][0], "name": FUNCTION,
               "statement": "DROP FUNCTION journal_c210_witness.inventory_readback(text) RESTRICT"},
              {"catalog": "pg_namespace", "oid": proof["schema"][0][0], "name": WITNESS,
               "statement": "DROP SCHEMA journal_c210_witness RESTRICT"}]
    dependencies, ownership = graph(admin)
    dry = closure(roots, dependencies, ownership)
    identities = identify(admin, dry["objects"])
    blockers += dry["blockers"]
    blockers += [{"reason": "object outside authorized schemas or unknown namespace", "object": row}
                 for row in identities if row[2] not in SCHEMAS]
    nodes = node_set(dry)
    blockers += [{"reason": "unrelated fixture relation", "object": row}
                 for row in rows if ("pg_class", row[3]) in nodes
                 and row[0] == "journal_c210" and (row[1] == "atomic_journal" or row[1].startswith("dedup_"))]
    original = set(historical.load_allowlist())
    old_rows = json.loads((ROOT / "results/2-10c-stage1/attempt2-cleanup.json").read_text())["before"]["relations"]
    if [row for row in rows if tuple(row[:3]) in original] != [row for row in old_rows if tuple(row[:3]) in original]:
        blockers.append("historical fixture identities/filenodes/owners/ACL changed")
    triggers = admin.bound("SELECT oid::text,evtname,evtevent,evtenabled::text FROM pg_event_trigger WHERE evtenabled<>'D' ORDER BY oid", [])
    if triggers:
        blockers.append("enabled event triggers")
    return {**dry, "roots": roots, "object_identities": identities, "provenance": proof,
            "enabled_event_triggers": triggers, "blockers": blockers,
            "status": "BLOCKED" if blockers else "PASS",
            "method": "incoming a/i/P/S pg_depend closure plus pg_inherits/pg_index/reltoastrelid ownership; normal dependents outside closure and owner escalation fail closed; subids retained on edges"}


def preserved(snapshot: dict[str, Any]) -> dict[str, Any]:
    return {**snapshot,
            "schemas": [row for row in snapshot["schemas"] if row[1] != WITNESS],
            "functions": [row for row in snapshot["functions"] if row[1:3] != [WITNESS, "inventory_readback"]]}


def node_set(dry: dict[str, Any]) -> set[Node]:
    return {(row["catalog"], row["oid"]) for row in dry["objects"]}


def unrelated(rows: list[list[str]], nodes: set[Node]) -> list[list[str]]:
    return [row for row in rows if ("pg_class", row[3]) not in nodes]


def remaining_edges(edges: list[list[str]], nodes: set[Node]) -> list[list[str]]:
    return [row for row in edges if (row[0], row[1]) not in nodes and (row[3], row[4]) not in nodes]


def quiescence(admin: NamedPg) -> dict[str, Any]:
    # Catalog relation locks may be released before a writer commits. XID
    # locks survive until transaction end and include other databases; NULL
    # pid also catches prepared owners. No cached statistics are consulted.
    writers = admin.bound("SELECT pid::text,transactionid::text,mode FROM pg_locks WHERE locktype='transactionid' AND mode='ExclusiveLock' AND granted AND pid IS DISTINCT FROM pg_backend_pid() ORDER BY pid,transactionid::text", [])
    prepared = admin.bound("SELECT transaction::text,gid,database,owner FROM pg_prepared_xacts ORDER BY transaction::text", [])
    return {"status": "BLOCKED" if writers or prepared else "PASS",
            "other_write_xid_locks": writers, "prepared_transactions": prepared}


def cleanup(quiet: Any) -> dict[str, Any]:
    quiet.wait()
    result: dict[str, Any] = {"started_utc_ns": time.time_ns(), "drop_statements": [],
        "outside_measured_windows": True, "forced_checkpoint": False, "physical_attempt3_executed": False}
    with NamedPg(application="c210-attempt2-cleanup-r3") as admin:
        before = historical.preserved(admin)
        rows = previous.all_relations(admin)
        dry = plan(admin, before, rows)
        nodes = node_set(dry)
        original_graph = graph(admin)
        result = {**result, "before": {"preserved": before, "relations": rows},
                  "dry_run": dry, "roots": dry["roots"], "status": dry["status"],
                  "blockers": dry["blockers"], "fresh_setup_before": fixtures(),
                  "unrelated_relations_before": unrelated(rows, nodes)}
        if not dry["blockers"]:
            quiet.wait()
            execute(admin, "BEGIN ISOLATION LEVEL READ COMMITTED")
            try:
                execute(admin, "SET LOCAL lock_timeout='2s'")
                execute(admin, "LOCK TABLE " + ",".join(TABLES) + " IN ACCESS EXCLUSIVE MODE")
                # Block non-table DDL, ownership/ACL changes and event-trigger
                # changes too. Locks are held until commit; own DDL may upgrade.
                execute(admin, CATALOG_LOCK)
                result["locked_quiescence"] = quiescence(admin)
                if result["locked_quiescence"]["status"] != "PASS":
                    raise RuntimeError("BLOCKED: outstanding write XID/prepared transaction after catalog locks")
                locked = plan(admin, historical.preserved(admin), previous.all_relations(admin))
                if locked != dry or historical.preserved(admin) != before or previous.all_relations(admin) != rows or graph(admin) != original_graph:
                    raise RuntimeError("BLOCKED: catalog/ownership/dependency changed under locks")
                result["locked_revalidation"] = {"status": "PASS", "mode": "ACCESS EXCLUSIVE on five roots and recursive partitions; SHARE on DDL/owner/ACL catalogs; exact plan revalidated", "catalog_lock": CATALOG_LOCK}
                for root in dry["roots"]:
                    if root["catalog"] == "pg_namespace":
                        contents = admin.bound("SELECT classid::regclass::text,objid::text FROM pg_depend WHERE refclassid='pg_namespace'::regclass AND refobjid=$1::oid", [root["oid"]])
                        if contents:
                            raise RuntimeError("BLOCKED: witness schema not empty")
                    execute(admin, root["statement"])
                    result["drop_statements"] = [*result["drop_statements"], root["statement"]]
                after = historical.preserved(admin)
                after_rows = previous.all_relations(admin)
                after_graph = graph(admin)
                if (preserved(before) != after or unrelated(rows, nodes) != after_rows
                        or tuple(remaining_edges(edges, nodes) for edges in original_graph) != after_graph):
                    raise RuntimeError("BLOCKED: before/after preserved or unrelated catalog mismatch")
                if admin.bound("SELECT to_regnamespace($1)::text,to_regprocedure($2)::text", [WITNESS, FUNCTION]) != [[None, None]]:
                    raise RuntimeError("BLOCKED: witness CREATE targets remain")
                execute(admin, "COMMIT")
                result["status"] = "PASS"
            except Exception as error:
                execute(admin, "ROLLBACK")
                result = {**result, "status": "BLOCKED", "blockers": [str(error)],
                          "rolled_back_statements": result["drop_statements"],
                          "drop_statements": [], "transaction_rolled_back": True}
        after = historical.preserved(admin)
        after_rows = previous.all_relations(admin)
        result = {**result, "after": {"preserved": after, "relations": after_rows},
                  "preserved_equal": preserved(before) == after if result["status"] == "PASS" else before == after,
                  "preserved_comparison": "journal, journal_c210 schema, roles and all functions except authorized witness root; witness removal separately verified",
                  "unrelated_relations_after": unrelated(after_rows, nodes),
                  "unrelated_relations_equal": unrelated(rows, nodes) == unrelated(after_rows, nodes)}
        if not result["preserved_equal"] or not result["unrelated_relations_equal"]:
            result = {**result, "status": "BLOCKED", "blockers": [*result["blockers"], "final preservation mismatch"]}
    fresh = fixtures()
    result = {**result, "fresh_setup": fresh,
              "fresh_setup_conflict_count": len(fresh["existing_create_targets"]) + sum(row[0] == WITNESS for row in fresh["schemas"]),
              "finished_utc_ns": time.time_ns()}
    if result["status"] == "PASS" and (fresh["status"] != "PASS" or result["fresh_setup_conflict_count"]):
        result = {**result, "status": "BLOCKED", "blockers": ["fresh setup conflicts remain"]}
    return result
