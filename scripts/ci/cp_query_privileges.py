#!/usr/bin/env python3
"""Plan every catalog query as its actual LOGIN, without executing product DML."""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import runpy
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TYPES = {
    "Uuid": "uuid", "UuidArray": "uuid[]", "Text": "text", "TextArray": "text[]", "Bytea": "bytea",
    "Timestamptz": "timestamptz", "Int8": "bigint", "Int4": "integer",
    "Int2": "smallint", "Bool": "boolean", "Jsonb": "jsonb", "Date": "date",
    # 4-06 S13: the runner reads registry entries and events by `seq=ANY($1)`.
    "Int8Array": "bigint[]",
    # 3-06: typed CP composite arrays for ingest_outcome_report / sdk_seen_report
    # (no USAGE grant; PREPARE still names the function argument types for the
    # privilege probe).
    "IngestOutcomeHourlyInputArray": "public.ingest_outcome_hourly_input[]",
    "IngestOutcomeLastInputArray": "public.ingest_outcome_last_input[]",
    "SdkSeenInputArray": "public.sdk_seen_input[]",
}


def parameter_types(sql: str) -> list[str] | None:
    digest = hashlib.sha256(sql.encode()).hexdigest()
    path = ROOT / ".sqlx" / f"query-{digest}.json"
    if not path.is_file():
        # PREPARE itself can infer types from the live schema. PostgreSQL must
        # reject ambiguous parameters; never guess a stale descriptor by name.
        return None
    data = json.loads(path.read_text())
    if data["hash"] != digest or data["query"] != sql or data["db_name"] != "PostgreSQL":
        raise ValueError(f"SQLx descriptor identity mismatch: {path.name}")
    parameters = data["describe"]["parameters"]
    if set(parameters) != {"Left"} or not isinstance(parameters["Left"], list):
        raise ValueError(f"SQLx descriptor has no concrete parameter types: {path.name}")
    try:
        types = [TYPES[name] for name in parameters["Left"]]
    except (KeyError, TypeError) as error:
        raise ValueError(f"unreviewed SQLx parameter type: {path.name}") from error
    count = max(map(int, re.findall(r"\$([1-9][0-9]*)", sql)), default=0)
    if count != len(types):
        raise ValueError(f"SQLx parameter count mismatch: {path.name}")
    return types


def plan_sql(sql: str, types: list[str] | None) -> str:
    signature = "(" + ",".join(types) + ")" if types else ""
    count = len(types) if types is not None else max(map(int, re.findall(r"\$([1-9][0-9]*)", sql)), default=0)
    arguments = "(" + ",".join("NULL" for _ in range(count)) + ")" if count else ""
    # Force a generic plan so NULL test values cannot fold predicates away.
    # EXPLAIN without ANALYZE performs ACL checks, never runs the statement.
    return (
        "\\set VERBOSITY verbose\nBEGIN; SET LOCAL plan_cache_mode=force_generic_plan;\n"
        f"PREPARE cp_query_probe{signature} AS {sql};\n"
        f"EXPLAIN EXECUTE cp_query_probe{arguments};\nDEALLOCATE cp_query_probe; ROLLBACK;"
    )


def entries() -> list[dict]:
    return json.loads((ROOT / "scripts/ci/cp_auth_queries.json").read_text())


def run(pg) -> None:
    failures = []
    planned, settings, inferred = 0, 0, 0
    for item in entries():
        try:
            types = parameter_types(item["sql"])
            inferred += types is None
            sql = re.sub(r"^/\*cp:[a-z_]+\*/ ", "", item["sql"])
            if sql == "VACUUM public.visitor_salt":
                pg.run(sql, item["role"])
                settings += 1
                continue
            if sql in {"SET LOCAL lock_timeout = '1s'", "SET LOCAL statement_timeout = '5s'"}:
                # PostgreSQL PREPARE accepts DML, not utility SET statements.
                # Exercise these two exact transaction settings under the owner.
                pg.run("BEGIN; " + sql + "; ROLLBACK;", item["role"])
                settings += 1
            else:
                pg.run(plan_sql(item["sql"], types), item["role"])
                planned += 1
        except (AssertionError, ValueError, OSError) as error:
            failures.append(f"{item['name']} ({item['role']}): {error}")
    denied_role = "cp_query_denied_" + uuid.uuid4().hex[:12]
    pg.run(f"CREATE ROLE {denied_role} LOGIN NOINHERIT; GRANT USAGE ON SCHEMA public TO {denied_role}")
    try:
        error = pg.run(plan_sql("SELECT user_id FROM public.auth_session WHERE id_hash=$1", ["bytea"]), denied_role, fail=True)
        if not re.search(r"\b42501\b", error):
            raise AssertionError(f"query ACL negative control expected SQLSTATE 42501: {error}")
    finally:
        pg.run(f"REVOKE USAGE ON SCHEMA public FROM {denied_role}; DROP ROLE {denied_role}")
    if failures:
        raise AssertionError("catalog query privileges failed:\n" + "\n".join(failures))
    print(f"cp-query-privileges: {planned} PREPARE/generic EXPLAIN + {settings} transaction settings ({inferred} server-inferred parameter signatures); unprivileged LOGIN 42501 PASS")


def self_test() -> None:
    catalog = entries()
    inferred = []
    for item in catalog:
        types = parameter_types(item["sql"])
        if types is None:
            inferred.append(item["name"])
        script = plan_sql(item["sql"], types)
        assert "force_generic_plan" in script and "ANALYZE" not in script
    print(f"cp-query-privileges-self-test: {len(catalog) - len(inferred)} SQLx hash/type descriptors PASS; server inference required: {inferred}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--container")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.container:
        postgres = runpy.run_path(str(Path(__file__).with_name("cp_postgres.py")))["Postgres"]
        with postgres(args.container) as pg:
            run(pg)
    else:
        parser.error("pass --container with an already migrated fixture, or --self-test")
