"""ADR-0006 cityHash64 scrub SQL and a separately gated bounded capability smoke.

The tiny entry point never calls full.run or writes full-profile manifest results.
Its outcome cannot establish the 195m-row mutation window or fallback latency.
"""
from __future__ import annotations

import argparse
import json
import re
import uuid
from pathlib import Path
from typing import Any
from types import SimpleNamespace

from generator import ENVIRONMENT, PROJECT, current_utc_date, identifier, insert_sql
from harness import ROOT, SEED, Client
from vm.control import require_gate

TINY_SETTINGS = {"max_memory_usage":512*1024**2,"max_execution_time":60,"max_threads":1,
                 "async_insert":0,"use_query_cache":0,"do_not_merge_across_partitions_select_final":1,
                 "optimize_move_to_prewhere_if_final":1}
# Raw insert/merge/mutation/replace plus original-copy/merge and scrubbed-copy/merge.
MAX_INPUT_ROWS, ROW_BUDGET, RESERVED_COPIES = 100, 1000, 8
KEY = "campaign_tag"
COLLECTIONS = ("properties","redacted_keys","removed_keys")


def key_filters() -> dict[str,str]:
    return {"properties":"mapFilter((k,v)->cityHash64(k)!={hash:UInt64},properties)",
            "redacted_keys":"mapFilter((k,v)->cityHash64(k)!={hash:UInt64},redacted_keys)",
            "removed_keys":"arrayFilter(k->cityHash64(k)!={hash:UInt64},removed_keys)"}


def mutation_sql(database: str) -> str:
    updates = ",".join(f"{column}={expression}" for column,expression in key_filters().items())
    return f"ALTER TABLE {identifier(database)}.events_raw UPDATE {updates} WHERE project_id={{project:UUID}}"


def fallback_projection(columns: tuple[str,...]) -> str:
    filters = key_filters()
    if not set(COLLECTIONS).issubset(columns):
        raise ValueError("fallback source lacks a required key collection")
    return ",".join(f"if(project_id={{project:UUID}},{filters[column]},{column}) AS {column}"
                    if column in filters else identifier(column) for column in columns)


def control_insert(database: str) -> tuple[str,dict[str,Any]]:
    db = identifier(database)
    sql = (f"INSERT INTO {db}.events_raw SELECT * REPLACE ({{control_project:UUID}} AS project_id,"
        "{control_environment:UUID} AS environment_id,map({key:String},{control_value:String}) AS properties,"
        "map({key:String},{redaction_count:UInt16}) AS redacted_keys,[{key:String}] AS removed_keys) "
        f"FROM {db}.events_raw AS source FINAL WHERE source.project_id={{source_project:UUID}} "
        "AND source.environment_id={source_environment:UUID} AND source.generation=1 "
        "ORDER BY source.accepted_at,source.batch_index,source.event_id LIMIT {control_rows:UInt8}")
    params = {"control_project":"00000000-0000-0000-0000-000000000002",
              "control_environment":"00000000-0000-0000-0000-000000000002",
              "source_project":PROJECT,"source_environment":ENVIRONMENT,"key":KEY,
              "control_value":"control","redaction_count":1,"control_rows":2}
    return sql,params


def prepare_key_hash(client: Client, key: str, settings: dict[str,Any]) -> tuple[int,dict[str,Any]]:
    reply = client.query("SELECT cityHash64({key:String})",params={"key":key},settings=settings,timeout=15)
    if reply.status!=200 or not reply.text.isdigit() or not 0<=int(reply.text)<2**64:
        raise RuntimeError("native cityHash64 setup did not return a UInt64")
    value = int(reply.text)
    return value,{"hash_algorithm":"ClickHouse cityHash64(String)","hash_value":value,
        "bound_parameter":"hash:UInt64","setup_query_id":reply.query_id,"setup_wall_seconds":reply.wall_seconds,
        "parameter_provenance":"native same-endpoint SELECT cityHash64({key:String}); no client hash approximation",
        "scope":"synthetic fixture key only; production privacy is verified separately"}


def require_tiny_gate(path: Path) -> None:
    require_gate(SimpleNamespace(parent_gate=path),"full-scrub-tiny")


def tiny_key_rewrite(client: Client, database: str, rows: int, gate: Path) -> dict[str,Any]:
    require_tiny_gate(gate)
    if type(rows) is not int or not 12<=rows<=MAX_INPUT_ROWS:
        raise ValueError("tiny scrub input must contain12..100 rows; retained versions and scratch copies share a1000-row budget")
    if not re.fullmatch(r"spike_full_scrub_tiny_[0-9a-f]{32}",database):
        raise ValueError("tiny scrub requires a fresh UUID namespace")
    db = identifier(database)
    if client.scalar("SELECT count() FROM system.databases WHERE name={db:String}",params={"db":db})!="0":
        raise RuntimeError("refusing to modify an existing namespace")
    client.query(f"CREATE DATABASE {db}",settings=TINY_SETTINGS)
    owned_uuid = client.scalar("SELECT toString(uuid) FROM system.databases WHERE name={db:String}",params={"db":db})

    row_observations: list[dict[str,Any]] = []

    def write(sql: str, params: dict[str,Any] | None = None, *, mutation: bool = False) -> Any:
        actual = client.scalar("SELECT toString(uuid) FROM system.databases WHERE name={db:String}",params={"db":db})
        if actual!=owned_uuid:
            raise RuntimeError("tiny database ownership UUID changed")
        reply = client.query(sql,params=params,settings={**TINY_SETTINGS,"mutations_sync":1 if mutation else 0},timeout=75)
        tables = client.rows("SELECT table,active,sum(rows) AS rows FROM system.parts WHERE database={db:String} "
                             "GROUP BY table,active",params={"db":db})
        total = sum(int(table["rows"]) for table in tables)
        row_observations.append({"query_id":reply.query_id,"total_rows":total,"tables":tables})
        if total>ROW_BUDGET:
            raise RuntimeError("tiny fixture exceeded its all-table active+inactive row budget")
        return reply

    schema = "\n".join(line for line in (ROOT/"full_schema.sql").read_text().splitlines()
                       if not line.lstrip().startswith("--")).replace("__DB__",db)
    for statement in schema.split(";"):
        if statement.strip() and not statement.strip().startswith("CREATE DATABASE"):
            write(statement)
    day = current_utc_date(client)
    base = {"day":str(day),"start":0,"seed":SEED,"environment":ENVIRONMENT}
    write(insert_sql(db),{**base,"rows":rows-2,"day_rows":rows-2,"offset":0,"project":PROJECT})
    control_sql,control_params = control_insert(db)
    write(control_sql,control_params)
    for table in ("tiny_original","tiny_scrubbed"):
        write(f"CREATE TABLE {db}.{table} AS {db}.events_raw")
    write(f"INSERT INTO {db}.tiny_original SELECT * FROM {db}.events_raw FINAL")
    columns = tuple(row["name"] for row in client.rows("SELECT name FROM system.columns WHERE database={db:String} "
                    "AND table='events_raw' ORDER BY position",params={"db":db}))
    key_hash,setup = prepare_key_hash(client,KEY,TINY_SETTINGS)
    params = {"hash":key_hash,"project":PROJECT,"day":str(day),"key":KEY}

    def coverage() -> list[int]:
        value = client.scalar(f"SELECT countIf(mapContains(properties,{{key:String}})),"
            "countIf(mapContains(redacted_keys,{key:String})),countIf(has(removed_keys,{key:String})) "
            f"FROM {db}.events_raw FINAL WHERE project_id={{project:UUID}}",params=params)
        return [int(item) for item in value.split("\t")]

    before = coverage()
    if not all(before):
        raise AssertionError("tiny fixture must start with the key in all three collections")
    primary = write(mutation_sql(db),params,mutation=True)
    write(f"INSERT INTO {db}.tiny_scrubbed SELECT {fallback_projection(columns)} FROM {db}.tiny_original FINAL",params)

    def digest(table: str) -> str:
        return client.scalar(f"SELECT count(),sum(cityHash64(toString(tuple(*)))) FROM {db}.{identifier(table)} FINAL")

    expected = digest("tiny_scrubbed")
    if digest("events_raw")!=expected or coverage()!=[0,0,0]:
        raise AssertionError("tiny primary differs from scrubbed original; controls or other fields changed")
    fallback = write(f"ALTER TABLE {db}.events_raw REPLACE PARTITION {{day:Date}} FROM {db}.tiny_scrubbed "
                     "SETTINGS allow_replace_partition_from_empty_source=1",params)
    if digest("events_raw")!=expected or coverage()!=[0,0,0]:
        raise AssertionError("tiny fallback differs from its scrubbed source")
    return {"smoke_status":"VERIFIED","claim_not_validated":True,"full_scale":False,
            "scope":"bounded SQL capability only; no195m-row or performance claim","input_rows":rows,
            "full_profile_status":"NOT_RUN_PARENT_GATE",
            "row_budget":{"limit":ROW_BUDGET,"reserved_rows_including_versions_copies":RESERVED_COPIES*rows,
                          "observed_peak_all_part_rows":max(item["total_rows"] for item in row_observations)},
            "row_observations":row_observations,
            "database":db,"database_uuid":owned_uuid,"server_version":client.scalar("SELECT version()"),
            "settings":TINY_SETTINGS,"seed":SEED,"key_hash_setup":setup,"key_coverage_before":before,
            "key_coverage_after":[0,0,0],"expected_all_tenant_digest":expected,
            "primary_query_id":primary.query_id,"fallback_query_id":fallback.query_id}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parent-gate",type=Path,required=True)
    parser.add_argument("--rows",type=int,default=100)
    parser.add_argument("--port",type=int,default=18300)
    parser.add_argument("--user",default="spike_admin")
    parser.add_argument("--output",type=Path,required=True)
    arguments = parser.parse_args()
    require_tiny_gate(arguments.parent_gate)
    if not 12<=arguments.rows<=MAX_INPUT_ROWS:
        parser.error("rows must stay within12..100; versions and copies share the1000-row limit")
    output = arguments.output.resolve()
    if not output.is_relative_to(ROOT) or output.exists():
        parser.error("output must be a new directory inside this spike")
    client = Client(output/"queries",port=arguments.port,user=arguments.user)
    result = tiny_key_rewrite(client,"spike_full_scrub_tiny_"+uuid.uuid4().hex,arguments.rows,arguments.parent_gate)
    (output/"smoke.json").write_text(json.dumps(result,indent=2)+"\n")
    print(json.dumps(result,indent=2),flush=True)


if __name__=="__main__":
    main()
