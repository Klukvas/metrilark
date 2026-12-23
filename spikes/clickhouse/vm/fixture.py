"""Representative full worker schemas and complete deterministic RowBinary rows."""
from __future__ import annotations

import re
import uuid
from dataclasses import dataclass
from datetime import date, timedelta
from typing import Any

from harness import ROOT, Client
from vm.control import TABLES, Blocked

GUARDS = {"fsync_after_insert": 1, "fsync_part_directory": 1,
          "ttl_only_drop_parts": 1,
          "max_bytes_to_merge_at_max_space_in_pool": 1,
          "max_bytes_to_merge_at_min_space_in_pool": 1}


def worker_ddl() -> dict[str, str]:
    source = (ROOT / "full_schema.sql").read_text()
    source = "\n".join(line for line in source.splitlines() if not line.lstrip().startswith("--"))
    statements = {}
    for statement in source.split(";"):
        matched = re.match(r"\s*CREATE TABLE __DB__\.([a-z_]+)\b", statement)
        if matched and matched[1] in TABLES:
            statements[matched[1]] = statement.strip().replace("__DB__", "powercut")
    if set(statements) != set(TABLES):
        raise Blocked("full_schema.sql does not define all five worker write targets")
    return statements


def effective_guards(client: Client) -> list[dict]:
    tables = client.rows("SELECT name,create_table_query FROM system.tables WHERE database='powercut' ORDER BY name")
    if {table["name"] for table in tables} != set(TABLES):
        raise Blocked("worker fixture tables differ from the required five schemas")
    for table in tables:
        if "TTL " not in table["create_table_query"]:
            raise Blocked(f"actual worker TTL missing from effective DDL: {table['name']}")
        for setting, expected in GUARDS.items():
            if not re.search(rf"\b{setting}\s*=\s*{expected}\b", table["create_table_query"]):
                raise Blocked(f"effective table guard missing: {table['name']}/{setting}")
    return tables


def effective_fsync(client: Client, enabled: int) -> list[dict]:
    if enabled not in (0, 1):
        raise Blocked("invalid fsync measurement mode")
    tables = client.rows("SELECT name,create_table_query FROM system.tables WHERE database='powercut' ORDER BY name")
    if {table["name"] for table in tables} != set(TABLES):
        raise Blocked("fsync readback did not cover all five worker tables")
    for table in tables:
        for setting in ("fsync_after_insert", "fsync_part_directory"):
            if not re.search(rf"\b{setting}\s*=\s*{enabled}\b", table["create_table_query"]):
                raise Blocked(f"effective fsync readback differs from block mode: {table['name']}/{setting}")
    return tables


def create(client: Client) -> dict[str, tuple[tuple[str, str], ...]]:
    client.query("CREATE DATABASE powercut")
    statements = worker_ddl()
    for table in TABLES:
        client.query(statements[table] + ",max_bytes_to_merge_at_max_space_in_pool=1,max_bytes_to_merge_at_min_space_in_pool=1")
        client.query(f"SYSTEM STOP MERGES powercut.{table}")
    effective_guards(client)
    if client.scalar("SELECT value FROM system.settings WHERE name='async_insert'") != "0":
        raise Blocked("guest async_insert is not disabled")
    return {table: tuple((column["name"], column["type"]) for column in client.rows(f"DESCRIBE TABLE powercut.{table}"))
            for table in TABLES}


def expressions(table: str | None = None) -> dict[str, str]:
    timestamp = "concat({day:String},' 12:00:00.123456')"
    values = {
        "organization_id": "toUUID({organization:String})", "project_id": "toUUID({project:String})",
        "environment_id": "toUUID({environment:String})", "generation": "7",
        "source_class": "'public_browser'", "event_id": "{event:String}",
        "accepted_at": timestamp, "analytic_date": "{day:String}", "project_tz": "'UTC'",
        "batch_index": "{id:UInt64}%100", "journal_txid": "{id:UInt64}+1000",
        "journal_seq": "{id:UInt64}", "ver": "9223372036854775807-{id:UInt64}",
        "mapping_v": "3", "schema_version": "1", "cleaner_version": "2", "config_version": "4",
        "visitor_id": "if({id:UInt64}%2=0,NULL,toNullable({id:UInt64}))",
        "name": "'pageview'", "occurred_at": timestamp, "t_raw": timestamp,
        "late": "{id:UInt64}%2", "clock_skew": "0", "host": "'synthetic.example'",
        "path": "concat('/synthetic/',toString({id:UInt64}))", "referrer_host": "'ref.example'",
        "referrer_source": "'referral'", "utm_source": "'synthetic'", "utm_medium": "'test'",
        "utm_campaign": "'powercut'", "utm_term": "'тест'", "utm_content": "'content'", "ref": "''",
        "browser": "'Synthetic'", "os": "'Linux'", "browser_major": "123", "os_major": "6",
        "device_type": "'desktop'", "properties": "map('plan','synthetic','unicode','тест')",
        "redacted_rules": "map('email',toUInt16(1))", "redacted_keys": "map('contact',toUInt16(2))",
        "removed_keys": "['synthetic_removed']", "has_business_key": "1", "bill_class": "'billable'",
        "journal_epoch": "2", "inserted_at": "concat({day:String},' 12:00:00')",
        "stream": "{event:String}", "processed_until": timestamp, "written_at": timestamp,
        "error_code": "'synthetic_error'", "field_path": "'properties.synthetic'",
        "payload": "concat('{\"synthetic\":true,\"id\":',toString({id:UInt64}),'}')",
    }

    if table=="ingest_checkpoint":
        return {**values,"dataset_id":"toUUID({dataset:String})","activation_id":"toUUID({activation:String})",
            "journal_epoch":"{checkpoint_epoch:UInt32}","position_kind":"{checkpoint_kind:String}",
            "journal_txid":"if({checkpoint_kind:String}='bootstrap_bottom',NULL,toNullable({id:UInt64}+1000))",
            "journal_seq":"if({checkpoint_kind:String}='bootstrap_bottom',NULL,toNullable(toInt64({id:UInt64})))",
            "accepted_at":f"if({{checkpoint_kind:String}}='known',toNullable({timestamp}),NULL)"}
    return values


@dataclass(frozen=True)
class Row:
    table: str
    identifier: int
    partition_id: str
    payload: bytes
    columns: tuple[str, ...]
    params: dict[str, Any]

    @property
    def predicate(self) -> str:
        if self.table=="ingest_checkpoint":
            return ("dataset_id={dataset:UUID} AND activation_id={activation:UUID} "
                    "AND stream={event:String} AND journal_epoch={checkpoint_epoch:UInt32}")
        return "event_id={event:String}" if self.table in TABLES[:3] else "journal_seq={id:UInt64}"

    @property
    def select(self) -> str:
        return f"SELECT {','.join(self.columns)} FROM powercut.{self.table} WHERE {self.predicate} FORMAT RowBinary"

    @property
    def insert(self) -> str:
        return f"INSERT INTO powercut.{self.table} ({','.join(self.columns)}) FORMAT RowBinary"


def prepare_row(client: Client, columns: dict[str, tuple[tuple[str, str], ...]], table: str,
                identifier: int, run_id: str, base_date: date) -> Row:
    if table not in TABLES or not 0 < identifier < 20000:
        raise Blocked("invalid bounded synthetic worker row identity")
    day = base_date + timedelta(days=identifier)
    namespace = uuid.UUID(run_id)
    params = {"id": identifier, "day": str(day), "event": f"synthetic-{run_id}-{identifier}",
              **{name: str(uuid.uuid5(namespace, name)) for name in ("organization", "project", "environment")}}
    if table=="ingest_checkpoint":
        params = {**params,"dataset":str(uuid.uuid5(namespace,"dataset")),
                  "activation":str(uuid.uuid5(namespace,"activation")),"checkpoint_epoch":2,
                  "checkpoint_kind":("bootstrap_bottom","known","restored_missing")[identifier%3]}
    values = expressions(table)
    projected = []
    for name, datatype in columns[table]:
        if name not in values or not re.fullmatch(r"[a-z_]+", name):
            raise Blocked(f"worker fixture lacks a complete deterministic expression for {table}/{name}")
        projected.append(f"CAST({values[name]} AS {datatype}) AS {name}")
    # Serialization and partition isolation are established BEFORE the target INSERT.
    reply = client.query("SELECT " + ",".join(projected) + " FORMAT RowBinary", params=params)
    if client.scalar("SELECT toDate(now('UTC')) < toDate({day:String})", params={"day": str(day)}) != "1":
        raise Blocked("synthetic storage fixture date must be strictly in the guest UTC future")
    partition_id = day.strftime("%Y%m%d")
    if client.scalar("SELECT count() FROM system.parts WHERE database='powercut' AND table={table:String} "
                     "AND partition_id={partition:String} AND active", params={"table": table, "partition": partition_id}) != "0":
        raise Blocked("target INSERT partition is not fresh and isolated")
    return Row(table, identifier, partition_id, reply.data,
               tuple(name for name, _ in columns[table]), params)


def ttl_window(client: Client, receipts: list[dict]) -> dict:
    # Seven days is the shortest actual worker TTL. This conservative horizon
    # prevents valid expiration/clock jumps being classified as acknowledged loss.
    deadline = min(date.fromisoformat(receipt["fixture_day"]) + timedelta(days=7) for receipt in receipts)
    today = client.scalar("SELECT toString(toDate(now('UTC')))")
    if date.fromisoformat(today) >= deadline:
        raise Blocked("fixture TTL validity horizon elapsed or guest UTC clock jumped; data loss classification invalid")
    return {"guest_utc_date": today, "conservative_safe_before_utc_date": str(deadline),
            "minimum_actual_ttl_days": 7, "future_storage_fixtures": True,
            "ingestion_event_time_validity_claimed": False}
