"""Inventory-only SQL witness and independent native stat/canary observations."""
from __future__ import annotations

from collections import Counter
import json
import re
import subprocess
from typing import Any

from c_runtime import SCHEMA, NamedPg, now
from runtime import command, execute, owned

RUN_ID = "2-10c-stage1"
WITNESS = "journal_c210_witness"
PATH_PATTERN = re.compile(r"base/[0-9]+/[0-9]+(?:_(?:fsm|vm|init))?(?:\.[0-9]+)?\Z")


def install(connection: NamedPg) -> None:
    execute(connection, f"CREATE SCHEMA {WITNESS} AUTHORIZATION journal_owner")
    execute(connection, f"GRANT USAGE ON SCHEMA {WITNESS} TO journal_maint")
    execute(connection, f"CREATE TABLE {WITNESS}.physical_inventory(run_id text,oid oid,tablespace oid,filenode oid,kind text,path text PRIMARY KEY)")
    execute(connection, f"ALTER TABLE {WITNESS}.physical_inventory OWNER TO journal_owner")
    execute(connection, "GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text,boolean) TO journal_owner")
    execute(connection, f"CREATE FUNCTION {WITNESS}.inventory_readback(run_id text) RETURNS jsonb "
            "LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,journal_c210_witness,pg_temp AS $$ "
            "SELECT COALESCE(jsonb_agg(jsonb_build_object('oid',i.oid,'path',i.path,'kind',i.kind,'errno',CASE WHEN s.size IS NULL THEN 'ENOENT' ELSE NULL END,'st_size',s.size,'st_blocks',NULL) ORDER BY i.path),'[]'::jsonb) "
            f"FROM {WITNESS}.physical_inventory i LEFT JOIN LATERAL pg_catalog.pg_stat_file(i.path,true) s ON true WHERE i.run_id=$1 $$")
    execute(connection, f"ALTER FUNCTION {WITNESS}.inventory_readback(text) OWNER TO journal_owner")
    execute(connection, f"REVOKE ALL ON FUNCTION {WITNESS}.inventory_readback(text) FROM PUBLIC")
    execute(connection, f"GRANT EXECUTE ON FUNCTION {WITNESS}.inventory_readback(text) TO journal_maint")


def permissions() -> dict[str, Any]:
    with NamedPg("journal_maint") as maint:
        outcomes = []
        for label, query in (("inventory-DML-denied", f"INSERT INTO {WITNESS}.physical_inventory(run_id,path) VALUES('forbidden','PG_VERSION')"),
                             ("witness-CREATE-denied", f"CREATE TABLE {WITNESS}.forbidden(id int)"),
                             ("direct-stat-denied", "SELECT pg_catalog.pg_stat_file('PG_VERSION',true)")):
            result = maint.query(query)
            assert result["errors"] and result["errors"][0].get("C") == "42501", (label, result)
            outcomes.append({"case": label, "errors": result["errors"]})
        paths = maint.bound(f"SELECT {WITNESS}.inventory_readback($1)::text", ["PG_VERSION"])
        assert paths == [["[]"]]
    with NamedPg() as admin:
        acl = admin.bound("SELECT rolname,rolcanlogin::text,pg_has_role(rolname,'pg_read_server_files','member')::text,has_function_privilege(rolname,$1,'EXECUTE')::text FROM pg_roles WHERE rolname IN ('journal_owner','journal_maint','ingest_writer','worker_reader','unrelated') ORDER BY rolname", [WITNESS + ".inventory_readback(text)"])
        assert all(row[2] == "false" for row in acl)
        assert all(row[3] == ("true" if row[0] in ("journal_owner", "journal_maint") else "false") for row in acl)
        assert next(row[1] for row in acl if row[0] == "journal_owner") == "false"
    return {"negative_controls": outcomes, "arbitrary-path-as-run-id": paths, "role_acl": acl}


def native(node: str, paths: list[str], *, expand: bool = False,
           kinds: dict[str, str] | None = None) -> list[dict[str, Any]]:
    if not paths or any(PATH_PATTERN.fullmatch(path) is None for path in paths):
        raise ValueError("empty or invalid inventory")
    result = []
    # Exact validated prefixes; shell never receives data values/canaries.
    for path in paths:
        pattern = '"$p" "$p".* "$p"_*' if expand else '"$p"'
        script = f'p="$PGDATA/{path}"; for f in {pattern}; do if [ -e "$f" ]; then stat -c "%n|%s|%b|%i" "$f"; fi; done'
        if expand:
            output = command(["docker", "exec", owned(node), "sh", "-c", script])
        else:
            captured = subprocess.run(["docker", "exec", owned(node), "stat", "-c", "%n|%s|%b|%i",
                                       "/var/lib/postgresql/18/docker/" + path],
                                      capture_output=True, text=True, timeout=20)
            if captured.returncode == 0:
                output = captured.stdout
            elif captured.returncode == 1 and "No such file or directory" in captured.stderr:
                output = ""
            else:
                raise RuntimeError(f"native stat failure (not ENOENT): {captured.returncode}: {captured.stderr}")
        rows = []
        for line in output.splitlines():
            full, size, blocks, inode = line.split("|")
            relative = full.split("/18/docker/", 1)[1]
            assert PATH_PATTERN.fullmatch(relative)
            rows.append({"path": relative, "st_size": int(size), "st_blocks": int(blocks), "inode": int(inode)})
        result.append({"path": path, "kind": kinds.get(path) if kinds else None, "node": node,
                       "st_size": rows[0]["st_size"] if len(rows) == 1 else None,
                       "st_blocks": rows[0]["st_blocks"] if len(rows) == 1 else None, "observed_monotonic_us": now(),
                       "method": "independent native stat(1): size, blocks, inode",
                       "errno": "ENOENT" if not rows else None, "files": rows})
    return result


def inventory(connection: NamedPg, leaves: list[str]) -> list[dict[str, Any]]:
    # Identifier list is internal/static; OIDs and paths come only from catalog.
    assert all(re.fullmatch(r"[a-z0-9_]+", leaf) for leaf in leaves)
    ids = ",".join(f"'{SCHEMA}.{leaf}'::regclass" for leaf in leaves)
    rows = connection.bound(
        f"WITH heaps AS (SELECT oid,reltoastrelid FROM pg_class WHERE oid IN ({ids})), "
        "objects AS (SELECT oid FROM heaps UNION SELECT reltoastrelid FROM heaps WHERE reltoastrelid<>0 UNION "
        "SELECT indexrelid FROM pg_index WHERE indrelid IN (SELECT oid FROM heaps UNION SELECT reltoastrelid FROM heaps)) "
        "SELECT c.oid::text,c.reltablespace::text,c.relfilenode::text,c.relkind::text,pg_relation_filepath(c.oid),pg_relation_size(c.oid)::text "
        "FROM objects o JOIN pg_class c ON c.oid=o.oid ORDER BY c.oid", [])
    assert len(rows) == 8, ("both heap/index/TOAST/TOASTindex inventories required", rows)
    main = {node: native(node, [row[4] for row in rows], expand=True,
                                 kinds={row[4]: row[3] for row in rows}) for node in ("primary", "standby")}
    objects = []
    for index, row in enumerate(rows):
        expanded = {node: main[node][index] for node in main}
        oid, tablespace, filenode, kind, path, size = row
        assert int(size) > 0 and all(any(item["path"] == path and item["st_size"] > 0 for item in witness["files"]) for witness in expanded.values()), ("empty main negative control", row)
        # Include all existing forks/segments and explicit missing fork/segment0 controls.
        paths = sorted({item["path"] for witness in expanded.values() for item in witness["files"]} | {path, path + "_fsm", path + "_vm", path + "_init", path + ".1"})
        for saved_path in paths:
            existing = connection.bound(f"SELECT oid::text,tablespace::text,filenode::text,kind FROM {WITNESS}.physical_inventory WHERE run_id=$1 AND path=$2", [RUN_ID, saved_path])
            if existing:
                assert existing == [[oid, tablespace, filenode, kind]], "persisted inventory changed"
            else:
                connection.bound(f"INSERT INTO {WITNESS}.physical_inventory VALUES($1,$2::oid,$3::oid,$4::oid,$5,$6)",
                                 [RUN_ID, oid, tablespace, filenode, kind, saved_path])
            objects.append({"oid": oid, "tablespace": tablespace, "filenode": filenode,
                            "kind": kind, "path": saved_path, "main_path": path,
                            "main_bytes_before": int(size), "both_node_inventory": expanded})
    return objects


def complete_inventory(objects: list[dict[str, Any]]) -> bool:
    """Both keytables: heap, index, TOAST, TOAST index and all fork controls."""
    try:
        identities = {row["oid"]: (row["kind"], row["main_path"]) for row in objects}
        kinds = sorted(kind for kind, _ in identities.values())
        if len(identities) != 8 or kinds != ["i"] * 4 + ["r"] * 2 + ["t"] * 2:
            return False
        for oid, (_, main) in identities.items():
            paths = {row["path"] for row in objects if row["oid"] == oid}
            if not {main, main + "_fsm", main + "_vm", main + "_init", main + ".1"} <= paths:
                return False
        return all(PATH_PATTERN.fullmatch(row["path"]) is not None for row in objects)
    except (KeyError, TypeError):
        return False


def same_inventory(draft: list[dict[str, Any]], final: list[dict[str, Any]]) -> bool:
    """Match identities and all forks/segments, excluding observation timestamps."""
    fields = ("oid", "tablespace", "filenode", "kind", "path", "main_path")
    try:
        left = [tuple(row[field] for field in fields) for row in draft]
        right = [tuple(row[field] for field in fields) for row in final]
        return (complete_inventory(draft) and complete_inventory(final) and len(left) == len(set(left))
                and len(right) == len(set(right)) and set(left) == set(right))
    except (KeyError, TypeError):
        return False


def catalog(connection: NamedPg, objects: list[dict[str, Any]]) -> dict[str, Any]:
    ids = sorted({row["oid"] for row in objects})
    result = connection.bound("SELECT (SELECT count(*) FROM pg_class WHERE oid=ANY($1::oid[]))::text,"
                              "(SELECT count(*) FROM pg_inherits WHERE inhrelid=ANY($1::oid[]) OR inhparent=ANY($1::oid[]))::text",
                              ["{" + ",".join(ids) + "}"])
    filenodes = [{"oid": row["oid"], "tablespace": row["tablespace"], "filenode": row["filenode"],
                  "rows": connection.bound("SELECT pg_filenode_relation($1::oid,$2::oid)::text", [row["tablespace"], row["filenode"]])}
                 for row in {item["oid"]: item for item in objects}.values()]
    return {"objects_and_inherits": result, "filenode_relations": filenodes,
            "observed_monotonic_us": now(),
            "gone": result == [["0", "0"]] and all(row["rows"] == [[None]] for row in filenodes)}


def sql_witness(port: int = 27432) -> dict[str, Any]:
    with NamedPg("journal_maint", port=port) as maint:
        rows = maint.bound(f"SELECT {WITNESS}.inventory_readback($1)::text", [RUN_ID])
        return {"actor": "journal_maint", "port": port, "observed_monotonic_us": now(),
                "rows": json.loads(rows[0][0])}


def classify(objects: list[dict[str, Any]], observations: list[dict[str, Any]],
             sql: dict[str, Any], catalog_gone: bool, *, standby: bool) -> dict[str, Any]:
    """Every inventory path needs exactly one explicit observation per witness.

    SQL pg_stat_file reports size with NULL blocks; native stat supplies blocks.
    A primary main segment-0 tombstone requires both sizes zero and native blocks
    zero. Witnesses must agree on absence/size; confirmed ENOENT needs no stat data.
    """
    failures, incomplete = [], []
    if not objects:
        return {"status": "FAIL", "reasons": ["empty inventory"], "incomplete": []}
    if not catalog_gone:
        failures.append("catalog objects remain")
    try:
        inventory = {row["path"]: row for row in objects}
        expected = Counter(row["path"] for row in objects)
        if any(count != 1 for count in expected.values()):
            incomplete.append("duplicate inventory paths")
        confirmed: dict[str, dict[str, tuple[str | None, int | None]]] = {"native": {}, "SQL": {}}
        for label, rows in (("native", observations), ("SQL", sql["rows"])):
            if not isinstance(rows, list):
                incomplete.append(label + ": missing observations")
                continue
            actual = []
            for row in rows:
                try:
                    if not isinstance(row, dict) or not {"path", "kind", "errno", "st_size", "st_blocks"} <= row.keys():
                        raise ValueError("missing observation fields")
                    allowed_fields = ({"path", "kind", "errno", "st_size", "st_blocks", "files", "node",
                                       "observed_monotonic_us", "method"} if label == "native" else
                                      {"path", "kind", "errno", "st_size", "st_blocks", "oid"})
                    if row.keys() - allowed_fields:
                        raise ValueError("unknown observation fields")
                    path = row["path"]
                    if not isinstance(path, str) or path not in inventory:
                        raise ValueError("unknown path")
                    actual.append(path)
                    if row["kind"] != inventory[path]["kind"]:
                        raise ValueError("wrong relation kind")
                    error, size, blocks = row["errno"], row["st_size"], row["st_blocks"]
                    if error not in (None, "ENOENT"):
                        raise ValueError("unconfirmed absence/stat error: " + str(error))
                    if label == "native":
                        files = row["files"]
                        if not isinstance(files, list):
                            raise ValueError("missing native files")
                        if error == "ENOENT":
                            if files:
                                raise ValueError("ENOENT with native files")
                        elif (len(files) != 1 or files[0]["path"] != path
                              or files[0]["st_size"] != size or files[0]["st_blocks"] != blocks
                              or type(files[0]["st_size"]) is not int
                              or type(files[0]["st_blocks"]) is not int):
                            raise ValueError("native file identity/stat mismatch")
                    if error == "ENOENT":
                        if size is not None or blocks is not None:
                            raise ValueError("ENOENT with stat data")
                        confirmed[label][path] = (error, size)
                        continue
                    allowed = (not standby and path == inventory[path]["main_path"]
                               and re.fullmatch(r"base/[0-9]+/[0-9]+", path) is not None)
                    if type(size) is int and size >= 0 and (size > 0 or not allowed):
                        failures.append(label + " retained bytes/path: " + path)
                    elif label == "native" and type(blocks) is int and blocks > 0:
                        failures.append(label + " retained blocks: " + path)
                    if type(size) is not int or size < 0:
                        raise ValueError("missing/invalid stat size")
                    if label == "native":
                        if type(blocks) is not int or blocks < 0:
                            raise ValueError("missing/invalid native stat blocks")
                    elif blocks is not None:
                        raise ValueError("SQL stat blocks must be null (pg_stat_file)")
                    confirmed[label][path] = (error, size)
                except (KeyError, TypeError, ValueError, IndexError) as error:
                    incomplete.append(label + ": invalid raw observation: " + str(error))
            # Counts preserve multiplicity: duplicate paths cannot hide omissions.
            if Counter(actual) != expected:
                incomplete.append(label + ": incomplete/duplicate path coverage")
        for path in confirmed["native"].keys() & confirmed["SQL"].keys():
            if confirmed["native"][path] != confirmed["SQL"][path]:
                incomplete.append("SQL/native disagree on absence/size: " + path)
    except (KeyError, TypeError, ValueError):
        incomplete.append("missing/invalid inventory or witnesses")
    return {"status": "FAIL" if failures else "INCOMPLETE" if incomplete else "PASS",
            "reasons": failures, "incomplete": incomplete}


def canary(node: str, values: list[bytes]) -> dict[str, Any]:
    """Stream all regular PGDATA files to fixed-string binary search inside owned node."""
    results = []
    for value in values:
        # grep byte-safe fixed-string binary mode; canaries are random printable ASCII.
        text = value.decode("ascii")
        if not re.fullmatch(r"C210_[a-f0-9]+", text):
            raise ValueError("invalid canary")
        for wal in (False, True):
            grep = "sh -c 'needle=$1; shift; grep -a -l -F -- \"$needle\" \"$@\"; code=$?; if [ \"$code\" -gt 1 ]; then exit \"$code\"; fi' scan \"$1\" {} +"
            script = ('find "$PGDATA/pg_wal" -type f -exec ' + grep if wal else
                      'find "$PGDATA" -path "$PGDATA/pg_wal" -prune -o -type f -exec ' + grep)
            # grep exit1 is an ordinary no-match; find propagates invocation success.
            output = command(["docker", "exec", owned(node), "sh", "-c", script, "canary", text], timeout=120)
            results.append({"canary": text, "wal": wal, "paths": output.splitlines(),
                            "observed_monotonic_us": now()})
    return {"node": node, "observed_monotonic_us": now(), "results": results,
            "scope": "allocated regular PGDATA files; excludes pg_wal in data scan; WAL reported separately; no secure wipe claim"}
