"""Full-scale SQL prototype, gated by run.py; never run implicitly at import.

A small smoke checks SQL only. It cannot satisfy full-scale requirements. The
profile deliberately records REFUTED for measured assumption failures and ERROR
for missing evidence, empty reports, sample failures or invalid distributions.
"""
from __future__ import annotations

import json
import math
import threading
import time
import uuid
from collections.abc import Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, replace
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from generator import (
    ENVIRONMENT, FULL_ROWS, MONTH_ROWS, ORGANIZATION, PROJECT, Day,
    choose_builder_day, current_utc_date, distribution, funnel_cases, identifier, insert_sql,
    parts_accepted, reference_funnel, shift_month, validate_seeded_reports,
    measurement_verdict, merge_query_logs, performance_verdict, server_seconds,
)
from harness import ROOT, SEED, Client, Manifest, TransportError
from vm.control import require_gate
from full_scrub import fallback_projection, mutation_sql, prepare_key_hash

GIB = 1024**3
TARGET_RESOURCE: ContextVar[Path | None] = ContextVar("full_target_resource",default=None)
FINAL = {"do_not_merge_across_partitions_select_final": 1,
         "optimize_move_to_prewhere_if_final": 1, "use_query_cache": 0}
BUILD = {**FINAL, "max_memory_usage": 8 * GIB, "max_threads": 2,
         "max_execution_time": 3600, "async_insert": 0,
         "max_partitions_per_insert_block": 1000, "join_use_nulls": 1}
REPORT = {**FINAL, "max_memory_usage": GIB, "max_rows_to_read": 30_000_000,
          "max_execution_time": 10, "max_threads": 2, "join_use_nulls": 1}
DERIVED = ("visits", "agg_day", "agg_15m", "agg_dim_daily", "diag_daily")
FULL_IDS = ("full-distribution", "storage-baseline", "query-performance",
            "builder-all-projects", "mutation-full", "fallback-full", "parts-retention-peak")


@dataclass(frozen=True)
class Profile:
    database: str
    today: date
    monthly_rows: int = MONTH_ROWS
    warmups: int = 5
    samples: int = 100
    part_cycles: int = 300
    resource_path: Path | None = None
    database_uuid: str | None = None

    def __post_init__(self) -> None:
        identifier(self.database)
        identifier(self.database+"_history")
        if not self.database.startswith("spike_full"):
            raise ValueError("full profile only owns spike_full* experiment namespaces")
        if self.monthly_rows<1 or self.samples<1 or self.warmups<0 or self.part_cycles<1:
            raise ValueError("positive rows/samples/cycles and nonnegative warmups required")

    @property
    def days(self) -> tuple[Day, ...]:
        return distribution(self.today, self.monthly_rows)

    @property
    def full_scale(self) -> bool:
        return self.monthly_rows == MONTH_ROWS and self.samples >= 100 and self.warmups >= 5


def templates(database: str) -> dict[str, str]:
    database = identifier(database)
    chunks = (ROOT / "full_queries.sql").read_text().split("-- query: ")[1:]
    queries = {chunk.splitlines()[0].strip(): "\n".join(chunk.splitlines()[1:]).strip()
               .replace("__DB__", database) for chunk in chunks}
    return {name:sql.replace("__ORDERED_TODAY__",queries["ordered"].replace("{day:Date}","{today:Date}"))
            for name,sql in queries.items()}


@contextmanager
def heartbeat(phase: str, client: Client | None = None) -> Iterator[None]:
    stop = threading.Event()
    resource, errors = TARGET_RESOURCE.get(), []

    def update() -> None:
        while not stop.wait(30):
            print(f"WIP | role=developer | phase={phase} | action=waiting for owned ClickHouse query",flush=True)
            if resource is not None and client is not None:
                try:
                    verify_target(client,resource)
                except Exception as error:
                    errors.append(str(error))
                    stop.set()

    worker = threading.Thread(target=update,daemon=True)
    worker.start()
    try:
        yield
        if errors:
            raise RuntimeError("target provenance changed during stage:"+errors[0])
    finally:
        stop.set()
        worker.join(timeout=25)


def execute(client: Client, sql: str, params: dict[str, Any] | None = None) -> Any:
    resource = TARGET_RESOURCE.get()
    if resource is not None:
        verify_target(client,resource)
    with heartbeat("sql",client):
        reply = client.query(sql,params=params,settings=BUILD,timeout=3660)
    if resource is not None:
        verify_target(client,resource)
    return reply


def create_schema(client: Client, database: str) -> str:
    database = identifier(database)
    exists = client.scalar("SELECT count() FROM system.databases WHERE name={db:String}",params={"db":database})
    if exists!="0":
        raise RuntimeError("refusing any write to pre-existing namespace; choose a fresh experiment database")
    source = (ROOT/"full_schema.sql").read_text().replace("__DB__",database)
    source = "\n".join(line for line in source.splitlines() if not line.lstrip().startswith("--"))
    for statement in source.split(";"):
        if statement.strip():
            execute(client,statement)
    return client.scalar("SELECT toString(uuid) FROM system.databases WHERE name={db:String}",params={"db":database})


def assert_owned(client: Client, profile: Profile) -> None:
    if not profile.database_uuid:
        raise RuntimeError("database has not been claimed by fresh creation in this run")
    for attempt in range(3):
        try:
            actual = client.scalar("SELECT toString(uuid) FROM system.databases WHERE name={db:String}",
                                   params={"db":profile.database})
            break
        except TransportError as error:
            if attempt==2 or error.evidence_write_error is not None:
                raise
    if actual!=profile.database_uuid:
        raise RuntimeError("owned experiment database UUID changed; refusing mutation")
    if profile.resource_path is not None:
        verify_target(client,profile.resource_path)


def generate_day(client: Client, profile: Profile, day: Day,
                 project: str = PROJECT, environment: str = ENVIRONMENT,
                 table: str = "events_raw", start: int = 0, count: int | None = None) -> None:
    assert_owned(client,profile)
    execute(client, insert_sql(profile.database, table=table),
            {"rows": day.rows if count is None else count,"day_rows":day.rows,"start":start,
             "offset": day.offset, "day": str(day.value),
             "seed": SEED, "project": project, "environment": environment})


def verify_target(client: Client, resource_path: Path) -> dict[str,Any]:
    path = Path(resource_path).resolve()
    if not path.is_relative_to(ROOT) or not path.is_file():
        raise ValueError("resource evidence must exist inside this spike")
    resources = json.loads(path.read_text())
    required = {"target_kind","status","full_port","http_port","user","run_id","boot_id", "server_uuid",
                "server_version","refreshed_at","memory_bytes","cpu_count","data_disk_free_bytes","cgroup_memory_max",
                "configured_memory_bytes","configured_cpu_count","configured_disk_virtual_bytes","disk_virtual_bytes"}
    if not required.issubset(resources):
        raise RuntimeError(f"incomplete target provenance:{sorted(required-set(resources))}")
    refreshed = datetime.fromisoformat(str(resources["refreshed_at"]).replace("Z","+00:00"))
    if refreshed.tzinfo is None:
        raise RuntimeError("resource refresh timestamp must include UTC offset")
    age = (datetime.now(timezone.utc)-refreshed).total_seconds()
    if not 0<=age<=90 or not 0<=time.time()-path.stat().st_mtime<=90:
        raise RuntimeError("target resource evidence is stale or future-dated")
    if resources["target_kind"]!="qemu-hvf" or resources["status"]!="SERVING":
        raise RuntimeError("full target is not an owned serving VM")
    if int(resources["full_port"])!=client.port or int(resources["http_port"])!=client.port or resources["user"]!=client.user:
        raise RuntimeError("resource endpoint/user does not match actual Client")
    if (resources["user"]!="default" or int(resources["configured_memory_bytes"])!=16*GIB
            or int(resources["configured_cpu_count"])!=4 or int(resources["cpu_count"])!=4
            or int(resources["configured_disk_virtual_bytes"])!=128*GIB or int(resources["disk_virtual_bytes"])!=128*GIB
            or not 15*GIB<=int(resources["memory_bytes"])<=16*GIB):
        raise RuntimeError("full requires approved16GiB/4vCPU/128GiB VM/default user; reduced envelope is blocked")
    identity = client.rows("SELECT run_id,boot_id FROM spike_vm_identity.binding",timeout=10)
    if identity!=[{"run_id":resources["run_id"],"boot_id":resources["boot_id"]}] or not all(
            isinstance(resources[key],str) and resources[key] for key in ("run_id","boot_id","server_uuid")):
        raise RuntimeError("same-endpoint run/boot identity does not match provenance")
    server = client.rows("SELECT toString(serverUUID()) AS server_uuid,version() AS server_version",timeout=10)
    if server!=[{"server_uuid":resources["server_uuid"],"server_version":resources["server_version"]}]:
        raise RuntimeError("same-endpoint server identity/version mismatch")
    if int(resources["cgroup_memory_max"])!=12*GIB or int(resources["memory_bytes"])<12*GIB:
        raise RuntimeError("actual guest/cgroup resources do not satisfy12GiB budget")
    return resources


def probe_query_log(client: Client) -> dict[str,Any]:
    reply = client.query("SELECT number FROM numbers(1) FORMAT JSONEachRow",timeout=15,
        settings={**REPORT,"log_queries":1,"log_queries_probability":1,"log_queries_min_query_duration_ms":0})
    if json.loads(reply.text)!={"number":0}:
        raise RuntimeError("query-log probe returned unexpected data")
    client.query("SYSTEM FLUSH LOGS",timeout=15)
    rows = client.rows("SELECT query_id,query_duration_ms,read_rows,read_bytes,memory_usage,exception_code "
        "FROM system.query_log WHERE query_id={id:String} AND type='QueryFinish'",
        params={"id":reply.query_id},timeout=15)
    if (len(rows)!=1 or rows[0]["query_id"]!=reply.query_id or int(rows[0]["exception_code"])!=0
            or int(rows[0]["query_duration_ms"])<0 or int(rows[0]["read_rows"])<1
            or int(rows[0]["read_bytes"])<8 or int(rows[0]["memory_usage"])<=0):
        raise RuntimeError("exact probe query ID lacks required trustworthy query-log metrics")
    return {"metrics":rows[0],"scope":"isolated synthetic full-measurement logging; production privacy is a separate experiment"}


def preflight(client: Client, manifest: Manifest, profile: Profile,
              resource_path: Path | None = None) -> dict[str, Any]:
    if resource_path is None:
        raise RuntimeError("full requires strict serving-target resource provenance JSON")
    resources = verify_target(client,resource_path)
    copied_evidence = []
    configured,configured_evidence = None,None
    for index,reference in enumerate(resources.get("evidence",[])):
        source = (ROOT/reference).resolve()
        if not source.is_relative_to(ROOT) or not source.is_file():
            raise ValueError("resource evidence missing or outside spike")
        destination = manifest.directory/f"target-resource-{index}{source.suffix}"
        destination.write_bytes(source.read_bytes())
        copied_evidence.append(str(destination.relative_to(ROOT)))
        if source.name=="bootstrap.json":
            bootstrap = json.loads(source.read_text())
            if configured is not None or bootstrap.get("run_id")!=resources["run_id"]:
                raise RuntimeError("configured harness budget must have one matching-run bootstrap")
            mib = bootstrap["resources"]["clickhouse_memory_mib"]
            if type(mib) is not int:
                raise RuntimeError("configured harness memory must be an integer MiB value")
            configured = mib*1024**2
            configured_evidence = str(destination.relative_to(ROOT))
    settings = {row["name"]:row["value"] for row in client.rows("SELECT name,value FROM system.server_settings WHERE name IN "
                "('max_server_memory_usage','max_server_memory_usage_to_ram_ratio')")}
    server,ratio = int(settings["max_server_memory_usage"]),settings["max_server_memory_usage_to_ram_ratio"]
    if ((configured,int(resources["cgroup_memory_max"]),int(resources["clickhouse_hard_budget_bytes"]),ratio,server)
            !=(12*GIB,12*GIB,12*GIB,"0.9",(12*GIB*9)//10) or int(resources["data_disk_free_bytes"])<50*GIB):
        raise RuntimeError("requires exact configured12GiB/cgroup12GiB/ratio0.9/effective11596411699 and>=50GiB free")
    if not str(resources["server_version"]).startswith("26.8."):
        raise RuntimeError("ClickHouse LTS26.8 required")
    logging = probe_query_log(client)
    observed = {**resources,"evidence":copied_evidence,"server_memory_budget":server,"query_log_probe":logging,
                "configured_harness_server_budget":configured,"service_memory_ceiling":12*GIB,
                "max_server_memory_usage_to_ram_ratio":ratio,"memory_budget_provenance":{"bootstrap":configured_evidence,
                "source_binding":"vm/guest.py substitutes bootstrap clickhouse_memory_mib into vm/setup.sh global/cgroup budgets"},
                "full_scale":profile.full_scale,"monthly_rows":profile.monthly_rows,
                "warmups":profile.warmups,"samples":profile.samples,
                "cold_cache":"NOT_RUN; no host cache purge; isolated VM cold series remains separate",
                "prototype":"SQL only; no product API or HTTP422 implementation"}
    manifest.metadata["full_target"] = observed
    manifest.save()
    return observed


def footprint(client: Client, database: str, resource_path: Path | None = None) -> dict[str, Any]:
    target = verify_target(client,resource_path) if resource_path is not None else None
    return {"target_resources":target,"parts": client.rows(
        "SELECT database,table,active,count() AS parts,sum(rows) AS rows,"
        "sum(bytes_on_disk) AS bytes_on_disk,sum(data_compressed_bytes) AS compressed_columns,"
        "sum(data_uncompressed_bytes) AS uncompressed_columns,"
        "sum(bytes_on_disk)-sum(data_compressed_bytes) AS index_metadata_and_other "
        "FROM system.parts GROUP BY database,table,active ORDER BY database,table,active"),
        "merges": client.rows("SELECT database,table,elapsed,progress,num_parts,total_size_bytes_compressed,"
                              "memory_usage FROM system.merges"),
        "metrics": client.rows("SELECT metric,value FROM system.metrics WHERE metric IN "
                               "('MemoryTracking','BackgroundMergesAndMutationsPoolTask','Query')"),
        "disk": client.rows("SELECT name,path,free_space,total_space FROM system.disks"),
        "database": database, "at": time.time()}


def distribution_check(client: Client, profile: Profile) -> dict[str, Any]:
    db = identifier(profile.database)
    rows: list[dict[str,Any]] = []
    for day in profile.days:
        if not day.rows:
            continue
        rows.extend(client.rows(f"SELECT analytic_date,count() AS rows,"
                       "uniqExact(tuple(environment_id,source_class,event_id,accepted_at)) AS identities,"
                       "uniqExact(path) AS paths,uniqExact(visitor_id) AS visitors,"
                       "countIf(visitor_id IS NULL) AS null_visitors,countIf(length(properties)>0) AS properties,"
                       "countIf(length(redacted_keys)>0) AS redacted,countIf(length(removed_keys)>0) AS removed,"
                       "min(accepted_at) AS first,max(accepted_at) AS last,"
                       "min(length(event_id)) AS min_id_bytes,max(length(event_id)) AS max_id_bytes "
                       f"FROM {db}.events_raw FINAL WHERE project_id={{project:UUID}} AND analytic_date={{day:Date}} "
                       "GROUP BY analytic_date ORDER BY analytic_date",
                       params={"project":PROJECT,"day":str(day.value)}, settings=BUILD, timeout=3660))
    expected = {str(day.value): day.rows for day in profile.days if day.rows}
    actual = {row["analytic_date"]: int(row["rows"]) for row in rows}
    if actual != expected or sum(actual.values()) != 13 * profile.monthly_rows:
        raise AssertionError(f"calendar shape mismatch: expected {expected}, got {actual}")
    for row in rows:
        count = int(row["rows"])
        if int(row["identities"]) != count or int(row["min_id_bytes"]) != 64 or int(row["max_id_bytes"]) != 64:
            raise AssertionError(f"identity or event ID entropy shape invalid: {row}")
        if int(row["paths"]) < min(count, 60_000):
            raise AssertionError(f"path anchors missing: {row}")
        if count >= 1000 and not (0 < int(row["null_visitors"]) < count and
                                  0 < int(row["properties"]) < count and
                                  int(row["redacted"]) > 0 and int(row["removed"]) > 0):
            raise AssertionError(f"population/map coverage absent: {row}")
        if not str(row["first"]).startswith(row["analytic_date"]) or not str(row["last"]).startswith(row["analytic_date"]):
            raise AssertionError("event timestamp outside its analytic day")
    coverage = client.rows("SELECT name,type FROM system.columns WHERE database={db:String} "
                           "AND table='events_raw' ORDER BY position", params={"db": db})
    return {"verdict": "PASS" if profile.monthly_rows == MONTH_ROWS else "REFUTED",
            "logical_identities": sum(int(row["identities"]) for row in rows),
            "calendar_days": rows, "column_coverage": coverage,
            "distribution": "5 events/visitor group; daily seeded hash pseudonyms; 8% server,3% no-visitor browser,1% bots; "
                            "60k anchored paths/day then 85% top100 skew; 70% properties; 10% redacted-key maps;4% removed-key arrays"}


def build_day(client: Client, profile: Profile, day: date) -> dict[str, Any]:
    assert_owned(client,profile)
    db, queries = identifier(profile.database), templates(profile.database)
    params = {"day": str(day)}
    started = time.monotonic()
    # Stage a whole partition and replace agg_day last. No partial visible sums.
    scratch = ("build_events", "build_dimension_values", *("build_"+table for table in DERIVED))
    for name in scratch:
        execute(client, f"DROP TABLE IF EXISTS {db}.{name} SYNC")
    for table in DERIVED:
        execute(client, f"CREATE TABLE {db}.build_{table} AS {db}.{table}")
    execute(client, f"ALTER TABLE {db}.agg_day REPLACE PARTITION {{day:Date}} "
            f"FROM {db}.build_agg_day SETTINGS allow_replace_partition_from_empty_source=1", params)
    execute(client, f"CREATE TABLE {db}.build_events ENGINE=MergeTree "
            "ORDER BY (project_id,environment_id,ifNull(visitor_id,0),accepted_at,batch_index,event_id) AS "
            + queries["ordered"], params)
    execute(client, f"INSERT INTO {db}.build_visits " + queries["visits"], params)
    execute(client, f"CREATE TABLE {db}.build_dimension_values ENGINE=MergeTree "
            "ORDER BY (project_id,environment_id,dimension,value) AS "
            + queries["dimension_values"].replace(f"{db}.visits", f"{db}.build_visits"), params)
    for table in ("agg_dim_daily", "agg_15m", "diag_daily", "agg_day"):
        execute(client, f"INSERT INTO {db}.build_{table} "
                + queries[table].replace(f"{db}.visits", f"{db}.build_visits"), params)
    for table in ("agg_dim_daily", "agg_15m", "visits", "diag_daily", "agg_day"):
        execute(client, f"ALTER TABLE {db}.{table} REPLACE PARTITION {{day:Date}} "
                f"FROM {db}.build_{table} SETTINGS allow_replace_partition_from_empty_source=1", params)
    counts = client.rows("SELECT table,sum(rows) AS rows FROM system.parts WHERE database={db:String} "
                         "AND active GROUP BY table", params={"db": db})
    for name in scratch:
        execute(client, f"DROP TABLE {db}.{name} SYNC")
    return {"day": str(day), "seconds": time.monotonic()-started, "physical_counts": counts}


def storage_baseline(client: Client, profile: Profile) -> dict[str, Any]:
    db = identifier(profile.database)
    # Accepted timestamp is inside each analytic day, so identity sets are
    # disjoint across days. Sum exact per-day cardinalities with bounded RAM.
    daily = [int(client.scalar(f"SELECT uniqExact(tuple(environment_id,source_class,event_id,accepted_at)) "
                                f"FROM {db}.events_raw FINAL WHERE project_id={{project:UUID}} "
                                "AND analytic_date={day:Date}",
                                params={"project":PROJECT,"day":str(day.value)},settings=BUILD,timeout=3660))
             for day in profile.days if day.rows]
    logical = sum(daily)
    if logical != FULL_ROWS:
        raise AssertionError(f"baseline requires {FULL_ROWS} distinct identities, observed {logical}")
    before = footprint(client,db,profile.resource_path)
    own = [row for row in before["parts"] if row["database"] == db and row["active"]]
    raw = sum(int(row["bytes_on_disk"]) for row in own if row["table"] == "events_raw")
    derived = sum(int(row["bytes_on_disk"]) for row in own if row["table"] in DERIVED)
    if not raw or not derived or any(not any(row["table"] == name for row in own) for name in DERIVED):
        raise AssertionError("baseline missing raw or one of all five derived tables")
    ratios = {"raw_bytes_per_identity": raw/logical, "derived_bytes_per_identity": derived/logical}
    return {"verdict": "PASS" if ratios["raw_bytes_per_identity"] <= 60 and
            ratios["derived_bytes_per_identity"] <= 20 else "REFUTED", **ratios,
            "denominator": logical, "raw_bytes_on_disk": raw, "derived_bytes_on_disk": derived,
            "accounting": "all active bytes_on_disk incl indexes+metadata, all five derived tables, same 13-month horizon; "
                          "today intentionally unbuilt. Historical topology, scratch, inactive, shadow excluded and separately shown",
            "footprint": before}


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        raise ValueError("cannot compute percentile without samples")
    return sorted(values)[max(0, math.ceil(len(values)*fraction)-1)]


def choose_raw_start(days: tuple[Day, ...], budget: int = 20_000_000) -> date:
    total = 0
    selected: list[date] = []
    for day in reversed(days):
        if total + day.rows > budget:
            break
        total += day.rows
        selected.append(day.value)
    if not selected:
        raise ValueError("one day exceeds raw budget")
    return min(selected)


def sample_report(client: Client, sql: str, params: dict[str, Any], count: int,
                  warmups: int) -> dict[str, Any]:
    samples: list[dict[str, Any]] = []
    progress = time.monotonic()
    for index in range(warmups + count):
        resource = TARGET_RESOURCE.get()
        if resource is not None:
            verify_target(client,resource)
        if time.monotonic()-progress>=30:
            print(f"WIP | role=developer | phase=sample | sample={index}/{warmups+count}",flush=True)
            progress = time.monotonic()
        reply = None
        try:
            reply = client.query(sql+" FORMAT JSONEachRow", params=params, settings=REPORT,
                                 check=False, timeout=15)
            result = [json.loads(line) for line in reply.text.splitlines()] if reply.status == 200 else []
            valid = bool(result) and any(any(isinstance(value, (int, float)) and value > 0 or
                       isinstance(value, str) and value.isdigit() and int(value)>0
                       for value in row.values()) for row in result)
            samples.append({"warmup": index<warmups, "query_id": reply.query_id,
                            "wall_seconds": reply.wall_seconds, "status": reply.status,"engine_code":reply.code,
                            "response_body":reply.text if reply.status!=200 else None,"result": result, "error": None if valid else reply.text[:800] or "empty/nonpositive result"})
        except Exception as error:
            identity = ({"query_id":reply.query_id,"wall_seconds":reply.wall_seconds,"status":reply.status,
                         "engine_code":reply.code,"response_body":reply.text} if reply else {"status":None})
            samples.append({"warmup":index<warmups,"error":str(error),**identity})
    merged,log_error = merge_query_logs(client,samples)
    measured = [row for row in merged if not row["warmup"]]
    verdict = measurement_verdict(merged,GIB,30_000_000)
    wall = [row["wall_seconds"] for row in measured if "wall_seconds" in row]
    server = server_seconds(measured)
    return {"successful":verdict=="PASS","verdict":verdict,"query_log_error":log_error,"samples":merged,
            "wall": {"p50": percentile(wall,.5), "p95": percentile(wall,.95), "max": max(wall)} if wall else None,
            "server": {"p50": percentile(server,.5), "p95": percentile(server,.95), "max": max(server)} if server else None}


def validate_funnel_oracle(client: Client, profile: Profile) -> list[dict[str,Any]]:
    queries = templates(profile.database)
    needle = f"FROM {profile.database}.events_raw FINAL"
    if queries["funnel"].count(needle)!=1:
        raise AssertionError("actual funnel source cannot be replaced unambiguously")
    sql = queries["funnel"].replace(needle,"FROM ("+queries["funnel_fixture_input"]+")")
    observations: list[dict[str,Any]] = []
    for name,events,expected in funnel_cases():
        if reference_funnel(events)!=expected:
            raise AssertionError(f"hand-calculated fixture and exhaustive reference disagree:{name}")
        params = {"organization":ORGANIZATION,"project":PROJECT,"environment":ENVIRONMENT,
                  "from":str(min(event.day for event in events)),"today":str(max(event.day for event in events)),
                  "fixture":json.dumps([event.json_row() for event in events])}
        result = client.rows(sql,params=params,settings=REPORT)
        actual = tuple(int(result[0][key]) for key in ("step1","step2","step3")) if len(result)==1 else ()
        if actual!=expected:
            raise AssertionError(f"actual funnel SQL failed {name}: expected{expected},observed{actual}")
        observations.append({"case":name,"expected":expected,"observed":actual})
    return observations




def performance(client: Client, profile: Profile) -> dict[str, Any]:
    queries = templates(profile.database)
    base = {"organization": ORGANIZATION, "project": PROJECT, "environment": ENVIRONMENT,
            "today": str(profile.today)}
    raw_start = choose_raw_start(profile.days)
    with heartbeat("reference-validation",client):
        oracle = validate_funnel_oracle(client,profile)
        correctness = validate_seeded_reports(client,profile.database,profile.today,profile.days,
                                              raw_start,queries,BUILD)
    reports: dict[str, Any] = {}
    for name, start, limit in (
            ("dashboard", profile.today-timedelta(days=29), 1),
            ("paths", shift_month(profile.today, -12), 3),
            ("funnel", raw_start, 5), ("multifilter", raw_start, 5)):
        sampled = sample_report(client, queries[name], {**base,"from": str(start)},
                                profile.samples, profile.warmups)
        sampled["slo_seconds"] = limit
        sampled["passed"] = bool(sampled["successful"] and sampled["server"] and sampled["wall"] and
                                  max(sampled["server"]["p95"],sampled["wall"]["p95"]) <= limit)
        reports[name] = sampled
    boundaries = client.rows("SELECT n,n<=20000000 AS allowed FROM "
                             "(SELECT arrayJoin([toUInt64(19999999),20000000,20000001]) AS n)")
    if [int(row["allowed"]) for row in boundaries] != [1,1,0]:
        raise AssertionError("SQL estimate boundary prototype failed")
    return {"verdict":performance_verdict(reports,profile.full_scale),
            "reports": reports,"correctness":correctness,"adversarial_funnel_oracle":oracle, "raw_start": str(raw_start), "raw_estimated_rows": sum(
                day.rows for day in profile.days if day.value>=raw_start),
            "budget_boundary_prototype": boundaries, "api_422_tested": False,
            "cache_policy": "result cache off; warm series only; cold isolated-VM series NOT_RUN"}


def control_digest(client: Client, profile: Profile) -> str:
    return client.scalar(f"SELECT count(),sum(cityHash64(toString(tuple(*)))) "
                         f"FROM {identifier(profile.database)}.events_raw FINAL "
                         "WHERE project_id!={project:UUID}", params={"project": PROJECT},
                         settings=BUILD, timeout=3660)


def key_coverage(client: Client, profile: Profile) -> dict[str, Any]:
    return client.rows("SELECT count() AS rows,countIf(mapContains(properties,{key:String})) AS properties,"
                       "countIf(mapContains(redacted_keys,{key:String})) AS redacted,"
                       "countIf(has(removed_keys,{key:String})) AS removed,"
                       "countIf(mapContains(properties,'plan')) AS safe_properties,"
                       "countIf(mapContains(redacted_keys,'safe_key')) AS safe_redacted,"
                       "countIf(has(removed_keys,'safe_key')) AS safe_removed,"
                       "sum(cityHash64(toString(tuple(mapFilter((k,v)->k!={key:String},properties),"
                       "mapFilter((k,v)->k!={key:String},redacted_keys),"
                       "arrayFilter(k->k!={key:String},removed_keys))))) AS safe_digest "
                       f"FROM {identifier(profile.database)}.events_raw FINAL WHERE project_id={{project:UUID}}",
                       params={"project": PROJECT, "key": "campaign_tag"},settings=BUILD,timeout=3660)[0]


def mutation_full(client: Client, profile: Profile) -> dict[str, Any]:
    assert_owned(client,profile)
    db = identifier(profile.database)
    before, controls = key_coverage(client,profile), control_digest(client,profile)
    if int(before["rows"]) != FULL_ROWS or any(int(before[key]) == 0 for key in ("properties","redacted","removed")):
        raise AssertionError("full mutation precondition absent")
    prior = {row["mutation_id"] for row in client.rows(
        "SELECT mutation_id FROM system.mutations WHERE database={db:String} AND table='events_raw'",
        params={"db":db})}
    key_hash,hash_setup = prepare_key_hash(client,"campaign_tag",REPORT)
    started = time.monotonic()
    reply = client.query(mutation_sql(db),params={"hash":key_hash,"project":PROJECT},
        settings=BUILD,check=False,timeout=60)
    if reply.status != 200:
        return {"verdict":"REFUTED","http_status":reply.status,"error":reply.text,"before":before,"key_hash_setup":hash_setup}
    samples: list[dict[str,Any]] = []
    progress = time.monotonic()
    while time.monotonic()-started < 3600:
        if time.monotonic()-progress>=30:
            print("WIP | role=developer | phase=mutation | action=waiting for measured full mutation",flush=True)
            progress = time.monotonic()
        rows = client.rows("SELECT mutation_id,is_done,latest_fail_reason,parts_to_do FROM system.mutations "
                           "WHERE database={db:String} AND table='events_raw'",params={"db":db})
        new = [row for row in rows if row["mutation_id"] not in prior]
        if len(new) != 1:
            raise AssertionError(f"exact mutation not identified: {new}")
        samples.append({"mutation":new[0],"footprint":footprint(client,db,profile.resource_path)})
        if new[0]["latest_fail_reason"]:
            return {"verdict":"REFUTED","failure":new[0],"samples":samples,"key_hash_setup":hash_setup}
        if new[0]["is_done"]:
            after = key_coverage(client,profile)
            safe = all(after[key] == before[key] for key in ("rows","safe_properties","safe_redacted","safe_removed","safe_digest"))
            deleted = all(int(after[key]) == 0 for key in ("properties","redacted","removed"))
            elapsed = time.monotonic()-started
            return {"verdict":"PASS" if safe and deleted and controls==control_digest(client,profile)
                    and elapsed<3600 else "REFUTED", "seconds":elapsed,"before":before,"after":after,
                    "other_tenant_digest":controls,"samples":samples,"mutation_query_id":reply.query_id,"key_hash_setup":hash_setup}
        time.sleep(2)
    return {"verdict":"REFUTED","reason":"mutation exceeded 1h; left observed state intact", "samples":samples,"key_hash_setup":hash_setup}


def fallback_full(client: Client, profile: Profile, main_passed: bool) -> dict[str, Any]:
    assert_owned(client,profile)
    db = identifier(profile.database)
    pending = client.rows("SELECT mutation_id FROM system.mutations WHERE database={db:String} "
                          "AND table='events_raw' AND NOT is_done",params={"db":db})
    if pending:
        raise RuntimeError("fallback blocked while previous raw mutation is unfinished")
    before, controls = key_coverage(client,profile),control_digest(client,profile)
    if int(before["rows"])!=FULL_ROWS:
        raise AssertionError("fallback requires full logical dataset")
    for name in ("fallback_original","fallback_source","fallback_empty_target"):
        execute(client,f"CREATE TABLE {db}.{name} AS {db}.events_raw")
    columns = [row["name"] for row in client.rows("SELECT name FROM system.columns "
               "WHERE database={db:String} AND table='events_raw' ORDER BY position",params={"db":db})]
    projection = fallback_projection(tuple(columns))
    key_hash,hash_setup = prepare_key_hash(client,"campaign_tag",REPORT)
    params = {"hash":key_hash,"project":PROJECT}
    started = time.monotonic()
    operation_seconds = 0.0
    samples: list[dict[str,Any]] = []
    for day in profile.days:
        day_params = {**params,"day":str(day.value)}
        # Independent known-positive input: regenerate original largest-project
        # records and copy all other tenants unchanged before scrubbing.
        generate_day(client,profile,day,table="fallback_original")
        execute(client,f"INSERT INTO {db}.fallback_original SELECT * FROM {db}.events_raw FINAL "
                "WHERE analytic_date={day:Date} AND project_id!={project:UUID}",day_params)
        positive = int(client.scalar(f"SELECT countIf(mapContains(properties,'campaign_tag')) "
                       f"FROM {db}.fallback_original FINAL WHERE analytic_date={{day:Date}} "
                       "AND project_id={project:UUID}",params=day_params,settings=BUILD,timeout=3660))
        if positive==0:
            raise AssertionError("fallback has no key-bearing source rows")
        operation_started = time.monotonic()
        execute(client,f"INSERT INTO {db}.fallback_source SELECT {projection} "
                f"FROM {db}.fallback_original FINAL WHERE analytic_date={{day:Date}}",day_params)
        expected = client.scalar(f"SELECT count(),sum(cityHash64(toString(tuple(*)))) "
                                  f"FROM {db}.fallback_source FINAL WHERE analytic_date={{day:Date}}",
                                  params=day_params,settings=BUILD,timeout=3660)
        execute(client,f"ALTER TABLE {db}.events_raw REPLACE PARTITION {{day:Date}} "
                f"FROM {db}.fallback_source SETTINGS allow_replace_partition_from_empty_source=1",day_params)
        actual = client.scalar(f"SELECT count(),sum(cityHash64(toString(tuple(*)))) "
                                f"FROM {db}.events_raw FINAL WHERE analytic_date={{day:Date}}",
                                params=day_params,settings=BUILD,timeout=3660)
        if actual!=expected:
            raise AssertionError("fallback replacement differs from scrubbed source")
        operation_seconds += time.monotonic()-operation_started
        samples.append({"day":str(day.value),"source_positive_keys":positive,
                        "digest":actual,"footprint":footprint(client,db,profile.resource_path)})
        for name in ("fallback_original","fallback_source"):
            execute(client,f"ALTER TABLE {db}.{name} DROP PARTITION {{day:Date}}",day_params)
    execute(client,f"INSERT INTO {db}.fallback_empty_target SELECT * FROM {db}.events_raw FINAL "
            "WHERE analytic_date={day:Date} LIMIT 1",{"day":str(profile.today)})
    empty_before = client.scalar(f"SELECT count() FROM {db}.fallback_empty_target")
    empty_reply = client.query(f"ALTER TABLE {db}.fallback_empty_target REPLACE PARTITION {{day:Date}} "
                               f"FROM {db}.fallback_source SETTINGS allow_replace_partition_from_empty_source=1",
                               params={"day":str(profile.today)},check=False)
    empty_after = client.scalar(f"SELECT count() FROM {db}.fallback_empty_target")
    after = key_coverage(client,profile)
    safe = controls==control_digest(client,profile) and before["rows"]==after["rows"] and all(
        before[key]==after[key] for key in ("safe_properties","safe_redacted","safe_removed","safe_digest"))
    removed = all(int(after[key])==0 for key in ("properties","redacted","removed"))
    return {"verdict":"PASS" if safe and removed and empty_before=="1" and empty_after=="0" and
            empty_reply.status==200 and operation_seconds<3600 else "REFUTED",
            "operation_seconds":operation_seconds,"wall_including_independent_fixture_regeneration":time.monotonic()-started,
            "partitions":samples,"before":before,"after":after,"main_mutation_passed":main_passed,"key_hash_setup":hash_setup,
            "fallback_actually_executed":True,"empty_source_candidate_http":empty_reply.status,
            "empty_target_before":empty_before,"empty_target_after":empty_after,
            "allow_replace_partition_from_empty_source":1,"default_ADR_empty_behavior_unchanged":True}


def builder_all_projects(client: Client, profile: Profile) -> dict[str, Any]:
    assert_owned(client,profile)
    chosen = choose_builder_day(profile.days,profile.today)
    yesterday,existing = chosen.value,chosen.rows
    remainder = max(0,1_700_000-existing)
    for index in range(2,201):
        rows = remainder//199+(index-2<remainder%199)
        generate_day(client,profile,Day(yesterday,rows,FULL_ROWS+(index-2)*1_700_000),
                     project=f"00000000-0000-0000-0000-{index:012d}")
    result = build_day(client,profile,yesterday)
    params = {"day":str(yesterday)}
    expected = client.rows(f"SELECT project_id,countIf(source_class='public_browser' AND name='pageview') AS pageviews,"
        "countIf(source_class='public_browser' AND name!='pageview') AS events,"
        "countIf(source_class='trusted_server') AS server_events,"
        "uniqExactIf(visitor_id,source_class='public_browser' AND visitor_id IS NOT NULL) AS visitors "
        f"FROM {profile.database}.events_raw FINAL WHERE analytic_date={{day:Date}} "
        "AND device_type!='bot' AND bill_class!='diagnostic' GROUP BY project_id ORDER BY project_id",
        params=params,settings=BUILD,timeout=3660)
    actual = client.rows(f"SELECT project_id,pageviews,events,server_events,visitors FROM {profile.database}.agg_day "
                        "WHERE analytic_date={day:Date} ORDER BY project_id",params=params)
    if expected!=actual or len(actual)!=200:
        raise AssertionError("all-project builder counters/markers differ from raw reference")
    counts = client.rows(f"SELECT count() AS rows,uniqExact(project_id) AS projects FROM {profile.database}.events_raw FINAL "
                         "WHERE analytic_date={day:Date}",params={"day":str(yesterday)},settings=BUILD,timeout=3660)[0]
    if int(counts["rows"]) != 1_700_000 or int(counts["projects"]) != 200:
        raise AssertionError(f"builder envelope wrong: {counts}")
    return {"verdict":"MEASURED_UNQUANTIFIED",**result,"input":counts,"counter_reference":expected,"scope":"SQL prototype all-project partition replacement; no product worker implementation",
            "claim_not_validated":True,"residual":"ADR gives no numeric seconds threshold; follow-up5-02",
            "numeric_latency_threshold":None,"criterion":"seconds measured; ADR supplies no numeric builder SLA"}


def retention_topology(client: Client, profile: Profile) -> dict[str, Any]:
    assert_owned(client,profile)
    db = identifier(profile.database)
    history = identifier(db+"_history")
    execute(client,f"CREATE DATABASE {history}")
    actual = client.rows(f"SELECT analytic_date,count() AS rows FROM {db}.events_raw FINAL "
        "WHERE project_id={project:UUID} GROUP BY analytic_date ORDER BY analytic_date",
        params={"project":PROJECT},settings=BUILD,timeout=3660)
    if {row["analytic_date"]:int(row["rows"]) for row in actual}!={str(day.value):day.rows for day in profile.days if day.rows}:
        raise AssertionError("parts experiment requires the complete largest-project calendar dataset")
    # Independent history accounting: only extra aggregate days older than raw.
    start = shift_month(profile.today.replace(day=1),-24)
    raw_start = profile.days[0].value
    for table in ("agg_day","agg_15m","agg_dim_daily"):
        execute(client,f"CREATE TABLE {history}.{table} AS {db}.{table}")
        for offset in range((raw_start-start).days):
            day = start+timedelta(days=offset)
            execute(client,f"INSERT INTO {history}.{table} SELECT * REPLACE ({{day:Date}} AS analytic_date) "
                    f"FROM {db}.{table} WHERE analytic_date={{source:Date}}",
                    {"day":str(day),"source":str(raw_start)})
    for table in ("agg_day","agg_15m","agg_dim_daily"):
        retained = int(client.scalar(f"SELECT uniqExact(analytic_date) FROM (SELECT analytic_date FROM {db}.{table} "
                     f"UNION ALL SELECT analytic_date FROM {history}.{table})",settings=BUILD,timeout=3660))
        if retained!=(profile.today-start).days:
            raise AssertionError("aggregate retention topology has missing calendar partitions")
    # Retained worker tables each have their proper horizon and partition keys.
    for offset in range(7):
        day = profile.today-timedelta(days=offset)
        source = next(item for item in profile.days if item.value==day)
        generate_day(client,profile,Day(day,min(100,source.rows),source.offset),
                     environment="00000000-0000-0000-0000-000000000002",table="events_raw_staging")
        execute(client,f"INSERT INTO {db}.dirty_days SELECT toUUID({{p:String}}),toUUID({{e:String}}),"
                "{day:Date},1,1,1,toDateTime({day:Date})",{"p":PROJECT,"e":ENVIRONMENT,"day":str(day)})
        execute(client,f"INSERT INTO {db}.ingest_checkpoint SELECT {{dataset:UUID}},{{activation:UUID}},'synthetic',"
                "toUInt32(1),'known',toNullable(journal_txid),toNullable(journal_seq),toNullable(accepted_at),accepted_at,accepted_at "
                f"FROM {db}.events_raw FINAL WHERE analytic_date={{day:Date}} AND project_id={{project:UUID}} "
                "AND journal_txid>0 AND journal_seq>0 ORDER BY journal_seq DESC LIMIT 1",
                {"day":str(day),"project":PROJECT,"dataset":profile.database_uuid,
                 "activation":str(uuid.uuid5(uuid.UUID(str(profile.database_uuid)),"full-spike-activation"))})
    for offset in range(14):
        day = profile.today-timedelta(days=offset)
        execute(client,f"INSERT INTO {db}.quarantine SELECT organization_id,project_id,environment_id,generation,"
                "source_class,event_id,accepted_at,analytic_date,toUInt32(1),journal_txid,journal_seq,ver,mapping_v,"
                f"'synthetic',bill_class,'properties','{{}}' FROM {db}.events_raw FINAL "
                "WHERE analytic_date={day:Date} LIMIT 1",{"day":str(day)})
    for offset in range(90):
        day = profile.today-timedelta(days=offset)
        execute(client,f"INSERT INTO {db}.diag_purge SELECT organization_id,project_id,environment_id,generation,"
                f"analytic_date,'quarantine_purged',toUInt64(1),toDateTime(analytic_date) FROM {db}.events_raw FINAL "
                "WHERE analytic_date={day:Date} LIMIT 1",{"day":str(day)})
    boundary_counts = [int(client.scalar(f"SELECT uniqExact(analytic_date) FROM {db}.{table} FINAL "
        "WHERE analytic_date>={day:Date}",params={"day":str(profile.today-timedelta(days=2))},settings=BUILD,timeout=3660))
        for table in ("events_raw","events_raw_staging")]
    boundaries_valid = boundary_counts==[3,3]
    if not boundaries_valid:
        raise AssertionError("worker cycle sources do not span the three requested analytic dates")
    samples = [footprint(client,db,profile.resource_path)]
    cycle_work: list[float] = []
    for cycle in range(-5,profile.part_cycles):
        if cycle==0:
            series_started = time.monotonic()
        started = time.monotonic()
        for table in ("events_raw","events_raw_staging"):
            # Three analytical-date boundaries per flush, immutable duplicate replay.
            execute(client,f"INSERT INTO {db}.{table} SELECT * FROM {db}.{table} FINAL "
                    "WHERE analytic_date>={day:Date} LIMIT 30 BY analytic_date",
                    {"day":str(profile.today-timedelta(days=2))})
            samples.append(footprint(client,db,profile.resource_path))
        for table in ("dirty_days","ingest_checkpoint"):
            execute(client,f"INSERT INTO {db}.{table} SELECT * FROM {db}.{table} LIMIT 3")
            samples.append(footprint(client,db,profile.resource_path))
        execute(client,f"INSERT INTO {db}.quarantine SELECT organization_id,project_id,environment_id,generation,"
                "source_class,event_id,accepted_at,analytic_date,toUInt32(1),journal_txid,journal_seq,ver,mapping_v,"
                f"'synthetic',bill_class,'properties','{{}}' FROM {db}.events_raw FINAL "
                "WHERE analytic_date>={day:Date} LIMIT 1 BY analytic_date",
                {"day":str(profile.today-timedelta(days=2))})
        samples.append(footprint(client,db,profile.resource_path))
        elapsed = time.monotonic()-started
        if cycle>=0:
            cycle_work.append(elapsed)
        if cycle%10==0:
            print(f"WIP | role=developer | phase=parts | cycle={cycle}/{profile.part_cycles}",flush=True)
        if elapsed<2:
            time.sleep(2-elapsed)
    peak = max(sum(int(row["parts"]) for row in sample["parts"] if row["active"]) for sample in samples)
    measured_seconds = time.monotonic()-series_started
    accepted = parts_accepted(profile.full_scale,profile.part_cycles,measured_seconds,cycle_work,peak,boundaries_valid)
    verdict = "PASS" if accepted else "MEASURED_UNQUANTIFIED" if profile.part_cycles<300 else "REFUTED"
    return {"verdict":verdict,"claim_not_validated":not accepted,"peak_node_active_parts":peak,
            "measured_seconds":measured_seconds,"warmup_cycles":5,"boundary_date_counts":boundary_counts,
            "cycles":profile.part_cycles,"sampled_after_each_insert":True,"inserts_per_cycle":5,"cycle_seconds_target":2,
            "samples":samples,"cycle_work_seconds":cycle_work,"cadence_achieved":max(cycle_work)<=2,
            "measurement":"bounded preimplementation spike; observed node-wide parts after each INSERT; no production endurance claim",
            "extra_history_database":history,
            "history_accounting":"topology only, excluded from same-horizon storage-baseline"}


def run(arguments: Any, manifest: Manifest) -> None:
    require_gate(arguments,"full")
    if not manifest.directory.resolve().is_relative_to(ROOT):
        raise ValueError("full evidence must stay inside this spike")
    client = Client(manifest.directory/"queries",port=getattr(arguments,"full_port",18300),
                    user=getattr(arguments,"full_user","default"))
    today = current_utc_date(client)
    profile = Profile(identifier(getattr(arguments,"full_database","spike_full")),today,
                      getattr(arguments,"full_monthly_rows",MONTH_ROWS),
                      getattr(arguments,"full_warmups",5),getattr(arguments,"full_samples",100),
                      getattr(arguments,"full_part_cycles",300),getattr(arguments,"full_resources",None))
    selected = set(getattr(arguments,"only",None) or FULL_IDS)
    if not selected.issubset(FULL_IDS):
        raise ValueError("--only contains a test outside the full profile")
    token = None
    try:
        preflight(client,manifest,profile,profile.resource_path)
        token = TARGET_RESOURCE.set(profile.resource_path)
        profile = replace(profile,database_uuid=create_schema(client,profile.database))
        manifest.metadata["owned_database_uuid"] = profile.database_uuid
        manifest.metadata["owned_database"] = profile.database
        for index,day in enumerate(profile.days):
            if day.rows and day.value==today:
                execute(client,f"SYSTEM STOP MERGES {profile.database}.events_raw")
                for start in range(0,day.rows,max(1,day.rows//3)):
                    generate_day(client,profile,day,start=start,count=min(max(1,day.rows//3),day.rows-start))
            elif day.rows:
                generate_day(client,profile,day)
            if index%10==0:
                print(f"WIP | role=developer | phase=generate | day={day.value} rows={day.offset+day.rows}",flush=True)
        if "full-distribution" in selected:
            manifest.attempt("full-distribution","195m distinct complete-schema identities;13 calendar months×15m",lambda:distribution_check(client,profile))
        for day in profile.days:
            if day.rows and day.value<today:
                build_day(client,profile,day.value)
                print(f"WIP | role=developer | phase=build | day={day.value}",flush=True)
        actions = (
            ("storage-baseline","<=60B raw + <=20B all derived /195m logical identities, before destructive checks",lambda:storage_baseline(client,profile)),
            ("query-performance","5 warmups+100 samples;dashboard1s,paths3s,funnel+multifilter5s/1GiB",lambda:performance(client,profile)),
            ("builder-all-projects","rebuild 1.7m raw rows/day across200projects with measured seconds",lambda:builder_all_projects(client,profile)),
            ("mutation-full","all195m across13months;remove3keycollections<1h;otherkeys/tenants preserved",lambda:mutation_full(client,profile)),
            ("fallback-full","actual INSERT SELECT+REPLACE PARTITION fallback on full13monthraw",lambda:fallback_full(client,profile,manifest.results.get("mutation-full",{}).get("status")=="PASS")),
            ("parts-retention-peak","node-wide peak<5000 at full retention during5INSERT/2sec including3dayboundaries",lambda:retention_topology(client,profile)),
        )
        for name,expected,action in actions:
            if name=="builder-all-projects":
                execute(client,f"SYSTEM START MERGES {profile.database}.events_raw")
            if name in selected:
                manifest.attempt(name,expected,action)
    except Exception as error:
        for name in FULL_IDS:
            if name not in manifest.results:
                manifest.record(name,"BLOCKED","execute full-scale experiment",{"error":str(error)},blocker=str(error))
        raise
    finally:
        if token is not None:
            TARGET_RESOURCE.reset(token)
        manifest.metadata["full_suite_prepared"] = True
        manifest.metadata["full_suite_execution_complete"] = all(name in manifest.results and
            manifest.results[name]["status"] in {"PASS","REFUTED","MEASURED_UNQUANTIFIED"} for name in FULL_IDS)
        manifest.metadata["ticket_completion_claimed"] = False
        manifest.save()
