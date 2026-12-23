"""Read-only, fail-closed cleanup continuation under the literal object allowlist.

No DROP is issued while intrinsic nonrelation dependencies or setup objects need
additional authorization. The dependency graph is a conservative dry run, never
an assertion that PostgreSQL would accept RESTRICT for every graph edge.
"""
from __future__ import annotations

from collections import Counter
import hashlib
import json
import time
from typing import Any

import c_attempt2_cleanup as historical
from c_freeze_v4 import fixtures
from c_runtime import NamedPg
from runtime import ROOT, digest

GRAPH = """
WITH RECURSIVE edges AS (
 SELECT refclassid AS sc,refobjid AS so,refobjsubid AS ss,
        classid AS tc,objid AS target_obj,objsubid AS ts,deptype::text AS reason
 FROM pg_depend
 UNION
 SELECT classid,objid,objsubid,refclassid,refobjid,refobjsubid,'owner-' || deptype::text
 FROM pg_depend WHERE deptype IN ('i','e')
), affected(classid,objid,objsubid) AS (
 SELECT $1::regclass::oid,$2::oid,0
 UNION
 SELECT e.tc,e.target_obj,e.ts FROM edges e JOIN affected a
 ON (e.sc=a.classid AND e.so=a.objid AND (a.objsubid=0 OR e.ss=a.objsubid))
)
SELECT a.classid::regclass::text,a.objid::text,a.objsubid::text,
 pg_describe_object(a.classid,a.objid,a.objsubid),n.nspname,c.relname,c.relkind::text,
 c.relfilenode::text,c.relowner::regrole::text,c.reltoastrelid::text
FROM affected a LEFT JOIN pg_class c ON a.classid='pg_class'::regclass AND c.oid=a.objid
LEFT JOIN pg_namespace n ON n.oid=c.relnamespace
ORDER BY a.classid::regclass::text,a.objid,a.objsubid
"""


def all_relations(admin: NamedPg) -> list[list[str]]:
    return admin.bound("SELECT n.nspname,c.relname,c.relkind::text,c.oid::text,c.relfilenode::text,c.relowner::regrole::text,c.relacl::text,c.reltoastrelid::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace ORDER BY n.nspname,c.relname", [])


def extended_allowlist(admin: NamedPg, targets: list[list[str]]) -> dict[str, Any]:
    ids = "{" + ",".join(row[3] for row in targets) + "}"
    # Both extension branches start from original identities, never a name pattern.
    toast = admin.bound("SELECT n.nspname,c.relname,c.relkind::text,c.oid::text,c.relfilenode::text,c.relowner::regrole::text,c.relacl::text,c.reltoastrelid::text,p.oid::text FROM pg_class p JOIN pg_class c ON c.oid=p.reltoastrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE p.oid=ANY($1::oid[]) AND c.relkind='t' AND n.nspname='pg_toast' AND c.relowner=p.relowner ORDER BY c.oid", [ids])
    toast_ids = "{" + ",".join(row[3] for row in toast) + "}"
    indexes = admin.bound("SELECT n.nspname,c.relname,c.relkind::text,c.oid::text,c.relfilenode::text,c.relowner::regrole::text,c.relacl::text,c.reltoastrelid::text,t.oid::text,p.oid::text FROM pg_class p JOIN pg_class t ON t.oid=p.reltoastrelid JOIN pg_index i ON i.indrelid=t.oid JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE p.oid=ANY($1::oid[]) AND t.oid=ANY($2::oid[]) AND t.relkind='t' AND c.relkind='i' AND n.nspname='pg_toast' AND t.relowner=p.relowner AND c.relowner=p.relowner ORDER BY c.oid", [ids, toast_ids])
    return {"original": targets, "toast": toast, "toast_indexes": indexes,
            "provenance": {"toast": "original pg_class.reltoastrelid = toast.oid",
                           "toast_index": "pg_index.indrelid = eligible toast.oid"}}


def dry_run(admin: NamedPg, root: list[str], allowed: dict[str, Any]) -> dict[str, Any]:
    rows = admin.bound(GRAPH, ["pg_class", root[3]])
    allowed_ids = {row[3] for key in ("original", "toast", "toast_indexes") for row in allowed[key]}
    outside = [row for row in rows if row[0] != "pg_class" or row[1] not in allowed_ids or row[2] != "0"]
    cte = GRAPH[:GRAPH.index("\nSELECT a.classid")]
    edge_query = cte + " SELECT DISTINCT d.classid::regclass::text,d.objid::text,d.objsubid::text,d.refclassid::regclass::text,d.refobjid::text,d.refobjsubid::text,d.deptype::text FROM pg_depend d JOIN affected a ON (d.classid=a.classid AND d.objid=a.objid AND (a.objsubid=0 OR d.objsubid=a.objsubid)) OR (d.refclassid=a.classid AND d.refobjid=a.objid AND (a.objsubid=0 OR d.refobjsubid=a.objsubid)) ORDER BY 1,2,3,4,5,6,7"
    edges = admin.bound(edge_query, ["pg_class", root[3]])
    statement = "DROP TABLE " + historical.identifier(root[0]) + "." + historical.identifier(root[1]) + " RESTRICT"
    return {"statement": statement, "root_identity": root, "objects": rows,
            "dependency_edges": edges, "outside_extended_allowlist": outside,
            "status": "BLOCKED" if outside else "PASS",
            "method": "conservative cross-catalog pg_depend closure including internal/extension owner escalation; normal dependencies may make RESTRICT refuse; no SQL DROP or rollback probe"}


def extras(admin: NamedPg, snapshot: dict[str, Any]) -> dict[str, Any]:
    archive = ROOT / "results/2-10c-stage1/physical-attempt2-executed-source.json"
    saved = json.loads(archive.read_text())
    archive_hashes_valid = all(hashlib.sha256(text.encode()).hexdigest() == saved["sha256"].get(name)
                               for name, text in saved["source"].items())
    historical_source = saved["source"]["c_readback.py"]
    old = json.loads((ROOT / "results/2-10c-stage1/attempt2-cleanup.json").read_text())["before"]["preserved"]
    schemas = [row for row in snapshot["schemas"] if row[1] == "journal_c210_witness"]
    functions = [row for row in snapshot["functions"] if row[1:3] == ["journal_c210_witness", "inventory_readback"]]
    contents = admin.bound("SELECT run_id,count(*)::text FROM journal_c210_witness.physical_inventory GROUP BY run_id ORDER BY run_id", []) if schemas else []
    return {"schema": schemas, "function": functions, "inventory_run_ids": contents,
            "count": len(schemas) + len(functions),
            "historical_source": str(archive.relative_to(ROOT)), "historical_source_sha256": digest(archive),
            "attempt2_command": saved["command"], "archive_source_hashes_valid": archive_hashes_valid,
            "schema_and_function_match_historical_snapshot": (schemas == [row for row in old["schemas"] if row[1] == "journal_c210_witness"]
                and functions == [row for row in old["functions"] if row[1:3] == ["journal_c210_witness", "inventory_readback"]]),
            "archived_install_source": historical_source[historical_source.index("def install("):historical_source.index("def permissions(")],
            "fresh_creation_path": "c_lifecycle.run(resume_prepared=False) -> c_readback.install: CREATE SCHEMA journal_c210_witness; CREATE FUNCTION inventory_readback(text)",
            "provenance_status": "REUSED_PREEXISTING_BY_ATTEMPT2; attempt2 command uses resume_prepared=True, not proof of creation by attempt2",
            "deletion_authorized": False}


def cleanup(quiet: Any) -> dict[str, Any]:
    quiet.wait()
    original = historical.load_allowlist()
    result: dict[str, Any] = {"started_utc_ns": time.time_ns(), "drop_statements": [],
        "allowlist": str(historical.ALLOWLIST.relative_to(ROOT)),
        "allowlist_sha256": digest(historical.ALLOWLIST), "allowlist_count": len(original),
        "outside_measured_windows": True, "forced_checkpoint": False,
        "physical_attempt3_executed": False, "mode": "read-only authorization preflight"}
    with NamedPg(application="c210-attempt2-cleanup-r2") as admin:
        before = historical.preserved(admin)
        rows = all_relations(admin)
        targets = [row for row in rows if tuple(row[:3]) in set(original)]
        allowed = extended_allowlist(admin, targets)
        roots = [row for row in targets if row[2] == "p" or row[1] in {"retired_rows", "writer_generation", "physical_inventory"}]
        dry_runs = [dry_run(admin, root, allowed) for root in roots]
        extra = extras(admin, before)
        triggers = admin.bound("SELECT oid::text,evtname,evtevent,evtenabled::text,evtfoid::regprocedure::text FROM pg_event_trigger WHERE evtenabled<>'D' ORDER BY oid", [])
        fresh = fixtures()
        historical_rows = json.loads((ROOT / "results/2-10c-stage1/attempt2-cleanup.json").read_text())["before"]["relations"]
        expected_targets = [row for row in historical_rows if tuple(row[:3]) in set(original)]
        identities_equal = targets == expected_targets
        extra_dry_runs = [{"class": catalog, "oid": oid, "objects": admin.bound(GRAPH, [catalog, oid])}
                          for catalog, values in (("pg_namespace", extra["schema"]), ("pg_proc", extra["function"]))
                          for oid in [row[0] for row in values]]
        outside_relations = [row for run in dry_runs for row in run["outside_extended_allowlist"]
                             if row[0] == "pg_class" and row[2] == "0"]
        blockers = []
        if outside_relations:
            blockers.append("non-TOAST relations outside authorized union: " + json.dumps(outside_relations))
        if not identities_equal:
            blockers.append("original identities/owners/ACL/filenodes differ from historical snapshot")
        if {tuple(row[:3]) for row in targets} != set(original):
            blockers.append("historical 300 identities absent or changed")
        if any(row["outside_extended_allowlist"] for row in dry_runs):
            blockers.append("full dependency dry runs contain objects outside original relations plus eligible TOAST; no DROP authorized")
        if not extra.get("archive_source_hashes_valid") or not extra.get("schema_and_function_match_historical_snapshot"):
            blockers.append("schema/function historical identity or archived source hash proof mismatch")
        if extra["count"]:
            blockers.append("schema/function extras require separate ownership and dependency authorization review; preserved without DROP")
        if triggers:
            blockers.append("enabled event triggers make DROP side effects unbounded")
        after = historical.preserved(admin)
        after_rows = all_relations(admin)
        target_ids = {row[3] for key in ("original", "toast", "toast_indexes") for row in allowed[key]}
        unrelated = [row for row in rows if row[3] not in target_ids]
        unrelated_after = [row for row in after_rows if row[3] not in target_ids]
        if before != after or unrelated != unrelated_after or rows != after_rows:
            blockers.append("before/after catalog preservation mismatch")
        # This revision intentionally cannot mutate: the current authorization
        # does not cover unavoidable row types/constraints or the two extras.
        if not blockers:
            blockers.append("read-only preflight only; deletion requires reviewed exact dry-run plan")
        result = {**result, "status": "BLOCKED", "blockers": blockers,
            "before": {"preserved": before, "relations": rows},
            "after": {"preserved": after, "relations": after_rows},
            "extended_allowlist": allowed, "original_historical_identities_equal": identities_equal,
            "dry_runs": dry_runs, "extra_dependency_dry_runs": extra_dry_runs, "enabled_event_triggers": triggers,
            "fresh_setup_before": fresh, "fresh_setup_extras": extra,
            "fresh_setup_conflict_explanation": {"historical_relations": len(fresh["existing_create_targets"]), "nonrelation_extras": extra["count"]},
            "preserved_equal": before == after, "unrelated_relations_before": unrelated,
            "unrelated_relations_after": unrelated_after, "unrelated_relations_equal": unrelated == unrelated_after,
            "outside_object_catalog_counts": dict(Counter(row[0] for run in dry_runs for row in run["outside_extended_allowlist"]))}
    result["fresh_setup"] = fixtures()
    result["fresh_setup_conflict_count"] = len(result["fresh_setup"]["existing_create_targets"]) + extra["count"]
    result["finished_utc_ns"] = time.time_ns()
    return result
