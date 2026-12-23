"""Small functional engine experiments; no performance claims."""

from __future__ import annotations

import json
import gzip
import struct
import threading
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import date
from typing import Any

from harness import Client, Manifest, ROOT, command, container, digest

CANARY = "spike300_private_property_key_" + uuid.uuid4().hex
VALUE = "spike300_private_value_" + uuid.uuid4().hex
DAY = "2026-11-10"
FIXTURE_DDL = """(tenant UInt64, day Date, identity UInt64, ver UInt64,
properties Map(LowCardinality(String),String),
redacted_keys Map(LowCardinality(String),UInt16),
removed_keys Array(LowCardinality(String)))
ENGINE=ReplacingMergeTree(ver) PARTITION BY day ORDER BY (tenant,day,identity)
SETTINGS non_replicated_deduplication_window=0,finished_mutations_to_keep=20,
fsync_after_insert=1,fsync_part_directory=1,old_parts_lifetime=2,
cleanup_delay_period=1,cleanup_delay_period_random_add=0"""
FINAL_SETTINGS = {
    "do_not_merge_across_partitions_select_final": 1,
    "optimize_move_to_prewhere_if_final": 1,
    "use_query_cache": 0,
}


def create(client: Client, name: str) -> None:
    # Names are closed constants owned by this suite, never user input.
    client.query(f"DROP TABLE IF EXISTS spike.{name} SYNC")
    client.query(f"CREATE TABLE spike.{name} {FIXTURE_DDL}")


def fixture(
    identity: int, tenant: int = 1, day: str = DAY, ver: int = 1
) -> dict[str, Any]:
    return {
        "tenant": tenant,
        "day": day,
        "identity": identity,
        "ver": ver,
        "properties": {CANARY: VALUE, "safe": "control"},
        "redacted_keys": {CANARY: 2, "safe": 1},
        "removed_keys": [CANARY, "safe"],
    }


def insert(client: Client, table: str, rows: list[dict[str, Any]]) -> None:
    payload = "\n".join(json.dumps(row, separators=(",", ":")) for row in rows).encode()
    client.query(f"INSERT INTO spike.{table} FORMAT JSONEachRow", payload=payload)


def map_update(client: Client, literal: bool = False) -> dict[str, Any]:
    table = "map_literal" if literal else "map_probe"
    create(client, table)
    original = [fixture(1), fixture(2, tenant=2), fixture(3, day="2026-11-09")]
    insert(client, table, original)
    key_hash = client.scalar("SELECT cityHash64({k:String})", params={"k": CANARY})
    predicate = "k != {key:String}" if literal else "cityHash64(k) != {key:UInt64}"
    mutation = client.mutate(
        table,
        f"ALTER TABLE spike.{table} UPDATE "
        f"properties=mapFilter((k,v)->{predicate},properties), "
        f"redacted_keys=mapFilter((k,v)->{predicate},redacted_keys), "
        f"removed_keys=arrayFilter(k->{predicate},removed_keys) "
        "IN PARTITION {day:Date} WHERE tenant={tenant:UInt64}",
        {"key": CANARY if literal else key_hash, "day": DAY, "tenant": 1},
    )
    rows = client.rows(f"SELECT * FROM spike.{table} ORDER BY tenant,day,identity")
    expected = [
        {
            **row,
            "properties": {"safe": "control"},
            "redacted_keys": {"safe": 1},
            "removed_keys": ["safe"],
        }
        if row["tenant"] == 1 and row["day"] == DAY
        else row
        for row in original
    ]
    assert rows == sorted(
        expected, key=lambda row: (row["tenant"], row["day"], row["identity"])
    )
    return {
        "mutation": mutation,
        "rows": rows,
        "key_hash": key_hash,
        "production_form": not literal,
        "literal_is_capability_only": literal,
    }


def privacy(client: Client, manifest: Manifest) -> dict[str, Any]:
    client.query(
        "SELECT count() FROM spike.map_probe WHERE properties[{key:String}]={v:String}",
        params={"key": CANARY, "v": VALUE},
    )
    client.query("SYSTEM FLUSH LOGS")
    # The literal capability probe deliberately puts the key into mutation metadata.
    # Evaluate hashed production form separately, never claim literal privacy.
    mutations = client.rows(
        "SELECT table,mutation_id,command FROM system.mutations "
        "WHERE database='spike' AND table='map_probe'"
    )
    assert not any(
        CANARY in row["command"] or VALUE in row["command"] for row in mutations
    )
    logs = client.rows(
        "SELECT name FROM system.tables WHERE database='system' AND name LIKE '%_log%'"
    )
    discovered = []
    leaks = []
    for row in logs:
        name = row["name"]
        assert name.replace("_", "").isalnum()
        summary = scan_log(client, name, CANARY, VALUE)
        discovered.append({"table": name, **summary})
        if summary["matching_rows"]:
            leaks.append(name)
    process = client.scalar("SELECT * FROM system.processes FORMAT JSONEachRow")
    if CANARY in process or VALUE in process:
        leaks.append("system.processes")
    owned = container()
    files = command(
        [
            "docker",
            "exec",
            owned,
            "sh",
            "-c",
            "find /var/lib/clickhouse/store -name 'mutation_*.txt' -type f -print -exec cat {} \\;",
        ],
        text=True,
    )
    files.check_returncode()
    stdout = command(["docker", "logs", owned], text=True)
    stdout.check_returncode()
    # Literal probe is run after this check, so files are all production-hash mutations.
    for name, content in [
        ("mutation-files", files.stdout),
        ("stdout", stdout.stdout + stdout.stderr),
    ]:
        path = manifest.directory / f"privacy-{name}.txt.gz"
        path.write_bytes(gzip.compress(content.encode(), mtime=0))
        if CANARY in content or VALUE in content:
            leaks.append(name)
    return {
        "verdict": "REFUTED" if leaks else "PASS",
        "leaks": leaks,
        "discovered_logs": discovered,
        "mutation_rows": mutations,
        "masking_rule": (ROOT / "config/server.xml").read_text(),
        "scope": "ClickHouse only; no Loki deployment in this isolated spike",
        "raw_evidence": [
            str((manifest.directory / f"privacy-{name}.txt.gz").relative_to(ROOT))
            for name in ["mutation-files", "stdout"]
        ],
    }


def scan_log(client: Client, table: str, key: str, value: str) -> dict[str, Any]:
    """Inspect every base column of every row, retain counts and only matching rows.

    Avoid persisting unrelated profiler/metric datasets as evidence. Query IDs,
    hashes and exact predicate preserve a reviewable complete-table scan.
    """
    assert table.replace("_", "").isalnum()
    predicate = "position(toJSONString(tuple(*)),{scan_k:String})>0 OR position(toJSONString(tuple(*)),{scan_v:String})>0"
    params = {"scan_k": key, "scan_v": value}
    counts = client.rows(
        f"SELECT count() AS total_rows,countIf({predicate}) AS matching_rows FROM system.{table}",
        params=params,
    )
    matches = client.rows(
        f"SELECT * FROM system.{table} WHERE {predicate}", params=params
    )
    assert len(matches) == int(counts[0]["matching_rows"]), (
        "log scan changed during matching-row read"
    )
    return {
        "total_rows": int(counts[0]["total_rows"]),
        "matching_rows": len(matches),
        "matches": matches,
    }


def replace_concurrent(client: Client) -> dict[str, Any]:
    for name in ("replace_target", "replace_a", "replace_b"):
        client.query(f"DROP TABLE IF EXISTS spike.{name} SYNC")
        client.query(
            f"CREATE TABLE spike.{name} (day Date,n UInt64,state UInt8) ENGINE=MergeTree "
            "PARTITION BY day ORDER BY n"
        )
    for name, state, size in [("replace_a", 1, 257), ("replace_b", 2, 509)]:
        client.query(
            f"INSERT INTO spike.{name} SELECT toDate('{DAY}'),number,{state} FROM numbers({size})"
        )
    client.query(
        "INSERT INTO spike.replace_target SELECT toDate('2026-11-09'),number,9 FROM numbers(11)"
    )
    client.query(
        f"ALTER TABLE spike.replace_target REPLACE PARTITION '{DAY}' FROM spike.replace_a"
    )
    sql = "SELECT count(),sum(n),sum(state),uniqExact(state) FROM spike.replace_target WHERE day={d:Date}"
    a, b = "257\t32896\t257\t1", "509\t129286\t1018\t1"
    barrier = threading.Barrier(4)
    saw_a, saw_b, stop = threading.Event(), threading.Event(), threading.Event()

    def reader() -> list[str]:
        local = Client(client.evidence)
        barrier.wait(timeout=10)
        observations = []
        while not stop.is_set():
            value = local.scalar(sql, params={"d": DAY})
            observations.append(value)
            if value == a:
                saw_a.set()
            elif value == b:
                saw_b.set()
            else:
                raise AssertionError(f"mixed state: {value}")
        return observations

    with ThreadPoolExecutor(max_workers=3) as pool:
        readers = [pool.submit(reader) for _ in range(3)]
        barrier.wait(timeout=10)
        try:
            assert saw_a.wait(10), "readers never saw A before replacement"
            client.query(
                f"ALTER TABLE spike.replace_target REPLACE PARTITION '{DAY}' FROM spike.replace_b"
            )
            assert saw_b.wait(10), "readers never saw B after replacement"
            for index in range(10):
                name = "replace_a" if index % 2 == 0 else "replace_b"
                client.query(
                    f"ALTER TABLE spike.replace_target REPLACE PARTITION '{DAY}' FROM spike.{name}"
                )
        finally:
            stop.set()
        observations = [
            value for future in readers for value in future.result(timeout=10)
        ]
    assert (
        client.scalar(
            "SELECT count(),sum(state) FROM spike.replace_target WHERE day='2026-11-09'"
        )
        == "11\t99"
    )
    return {
        "observations": dict(Counter(observations)),
        "readers": 3,
        "single_select_per_observation": True,
        "barrier_both_states": True,
    }


def replace_empty(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.replace_empty SYNC")
    client.query("CREATE TABLE spike.replace_empty AS spike.replace_target")
    count = client.scalar(
        "SELECT count() FROM system.parts WHERE database='spike' "
        "AND table='replace_empty' AND active"
    )
    assert count == "0"
    before = client.scalar(
        f"SELECT count() FROM spike.replace_target WHERE day='{DAY}'"
    )
    assert int(before) > 0
    response = client.query(
        f"ALTER TABLE spike.replace_target REPLACE PARTITION '{DAY}' "
        "FROM spike.replace_empty",
        check=False,
    )
    after = client.scalar(f"SELECT count() FROM spike.replace_target WHERE day='{DAY}'")
    return {
        "verdict": "PASS" if response.status == 200 and after == "0" else "REFUTED",
        "source_active_parts": 0,
        "before": before,
        "after": after,
        "http_status": response.status,
        "error": response.text,
        "drop_partition_substituted": False,
    }


def varuint(number: int) -> bytes:
    result = bytearray()
    while number >= 128:
        result.append((number & 127) | 128)
        number >>= 7
    result.append(number)
    return bytes(result)


def string(value: str) -> bytes:
    encoded = value.encode()
    return varuint(len(encoded)) + encoded


def rowbinary(row: dict[str, Any]) -> bytes:
    day = (date.fromisoformat(row["day"]) - date(1970, 1, 1)).days
    result = struct.pack("<QHQQ", row["tenant"], day, row["identity"], row["ver"])
    result += varuint(len(row["properties"])) + b"".join(
        string(key) + string(value) for key, value in row["properties"].items()
    )
    result += varuint(len(row["redacted_keys"])) + b"".join(
        string(key) + struct.pack("<H", value)
        for key, value in row["redacted_keys"].items()
    )
    return (
        result
        + varuint(len(row["removed_keys"]))
        + b"".join(map(string, row["removed_keys"]))
    )


def final_equivalence(client: Client) -> dict[str, Any]:
    create(client, "final_probe")
    client.query("SYSTEM STOP MERGES spike.final_probe")
    expected = [
        fixture(index, tenant=1 + index % 2, day=DAY if index % 3 else "2026-11-09")
        for index in range(101)
    ]
    try:
        for chunks in (17, 23, 31):
            for start in range(0, len(expected), chunks):
                insert(client, "final_probe", expected[start : start + chunks])
        physical = int(client.scalar("SELECT count() FROM spike.final_probe"))
        assert physical == 303 and physical > len(expected)
        sql = "SELECT * FROM spike.final_probe FINAL ORDER BY tenant,day,identity FORMAT RowBinary"
        before = client.query(sql, settings=FINAL_SETTINGS)
        independent = b"".join(
            rowbinary(row)
            for row in sorted(
                expected, key=lambda row: (row["tenant"], row["day"], row["identity"])
            )
        )
        assert before.data == independent, (
            "FINAL differs from independent full-row RowBinary encoder"
        )
    finally:
        client.query("SYSTEM START MERGES spike.final_probe")
    client.query("OPTIMIZE TABLE spike.final_probe FINAL")
    after = client.query(sql, settings=FINAL_SETTINGS)
    assert after.data == before.data == independent
    return {
        "physical_before": physical,
        "unique": len(expected),
        "python_expected_sha256": digest(independent),
        "before_sha256": digest(before.data),
        "after_sha256": digest(after.data),
        "settings": FINAL_SETTINGS,
        "columns": "all fixture columns, full sort, same Map/Array types and ReplacingMergeTree engine",
    }


def delete_physical(client: Client) -> dict[str, Any]:
    create(client, "delete_probe")
    rows = [
        fixture(index, tenant=tenant, day=day, ver=version)
        for day in [DAY, "2026-11-09"]
        for tenant in [1, 2]
        for index in range(5)
        for version in [1, 2]
    ]
    insert(client, "delete_probe", rows)
    parts = client.rows(
        "SELECT name,path FROM system.parts WHERE database='spike' AND table='delete_probe' AND active"
    )
    mutation = client.mutate(
        "delete_probe",
        "ALTER TABLE spike.delete_probe DELETE IN PARTITION {d:Date} "
        "WHERE tenant={t:UInt64}",
        {"d": DAY, "t": 1},
    )
    assert (
        client.scalar(
            "SELECT count() FROM spike.delete_probe WHERE tenant=1 AND day={d:Date}",
            params={"d": DAY},
        )
        == "0"
    )
    assert (
        client.scalar("SELECT count() FROM spike.delete_probe FINAL WHERE tenant=2")
        == "10"
    )
    assert (
        client.scalar(
            "SELECT count() FROM spike.delete_probe FINAL WHERE tenant=1 AND day='2026-11-09'"
        )
        == "5"
    )
    deadline = time.monotonic() + 120
    affected = [part for part in parts if part["name"].startswith(DAY.replace("-", ""))]
    assert affected
    while time.monotonic() < deadline:
        inactive = client.scalar(
            "SELECT count() FROM system.parts WHERE database='spike' AND table='delete_probe' AND NOT active"
        )
        if inactive == "0":
            break
        time.sleep(1)
    assert inactive == "0", "inactive parts still retained"
    checked = []
    owned = container()
    for part in affected:
        result = command(["docker", "exec", owned, "test", "!", "-e", part["path"]])
        assert result.returncode == 0, f"old physical path persists: {part['path']}"
        checked.append(part["path"])
    detached = client.scalar(
        "SELECT count() FROM system.detached_parts WHERE database='spike' AND table='delete_probe'"
    )
    assert detached == "0"
    return {
        "mutation": mutation,
        "old_parts_lifetime": 2,
        "physical_paths_absent": checked,
        "inactive": inactive,
        "detached": detached,
        "controls": "other tenant/day unchanged",
    }


def ttl_probe(client: Client, fallback: bool) -> dict[str, Any]:
    table = "ttl_fallback" if fallback else "ttl_direct"
    client.query(f"DROP TABLE IF EXISTS spike.{table} SYNC")
    expression = "toDateTime(written_at)" if fallback else "written_at"
    ddl = client.query(
        f"CREATE TABLE spike.{table} (p UInt8,id UInt8,written_at DateTime64(6,'UTC')) "
        "ENGINE=MergeTree PARTITION BY p ORDER BY id "
        f"TTL {expression} + INTERVAL 2 SECOND "
        "SETTINGS ttl_only_drop_parts=1,merge_with_ttl_timeout=1",
        check=False,
    )
    if ddl.status != 200:
        return {
            "verdict": "REFUTED",
            "phase": "CREATE",
            "http": ddl.status,
            "error": ddl.text,
        }
    # Separate parts: wholly expired, mixed, and future boundary.
    client.query(f"INSERT INTO spike.{table} SELECT 0,1,now64(6)-INTERVAL 5 SECOND")
    client.query(
        f"INSERT INTO spike.{table} SELECT 1,id,if(id=2,now64(6)-INTERVAL 5 SECOND,"
        "now64(6)+INTERVAL 1 DAY) FROM (SELECT arrayJoin([toUInt8(2),toUInt8(3)]) AS id)"
    )
    client.query(f"INSERT INTO spike.{table} SELECT 2,4,now64(6)+INTERVAL 1 DAY")
    parts = client.rows(
        f"SELECT partition,rows,delete_ttl_info_min,delete_ttl_info_max FROM system.parts "
        f"WHERE database='spike' AND table='{table}' AND active"
    )
    assert any(part["partition"] == "1" and int(part["rows"]) == 2 for part in parts)
    deadline = time.monotonic() + 30
    while (
        time.monotonic() < deadline
        and client.scalar(f"SELECT count() FROM spike.{table} WHERE id=1") != "0"
    ):
        time.sleep(1)
    ids = client.scalar(
        f"SELECT groupArray(id) FROM (SELECT id FROM spike.{table} ORDER BY id)"
    )
    assert ids == "[2,3,4]", f"ttl_only_drop_parts mixed-part semantics: {ids}"
    # Fresh wholly expired part at an explicit subsecond boundary.
    client.query(f"INSERT INTO spike.{table} SELECT 3,5,now64(6)-INTERVAL 1 SECOND")
    immediate = client.scalar(f"SELECT count() FROM spike.{table} WHERE id=5")
    deadline = time.monotonic() + 30
    while (
        time.monotonic() < deadline
        and client.scalar(f"SELECT count() FROM spike.{table} WHERE id=5") != "0"
    ):
        time.sleep(1)
    expired = client.scalar(f"SELECT count() FROM spike.{table} WHERE id=5")
    assert immediate == "1" and expired == "0"
    return {
        "expression": expression,
        "initial_parts": parts,
        "mixed_part_ids": ids,
        "boundary_before": immediate,
        "boundary_after": expired,
    }


def run(client: Client, manifest: Manifest, only: list[str] | None = None) -> None:
    client.query("CREATE DATABASE IF NOT EXISTS spike")
    cases = [
        (
            "map-update",
            "hashed UInt64 key removes Maps/Array in one tenant/day",
            lambda: map_update(client),
        ),
        (
            "mutation-privacy",
            "no production key/value in discovered logs, metadata, mutation files/stdout",
            lambda: privacy(client, manifest),
        ),
        (
            "map-literal-key",
            "literal String parameter accepted (capability only)",
            lambda: map_update(client, True),
        ),
        (
            "replace-concurrent",
            "each SELECT sees whole A or B; both observed",
            lambda: replace_concurrent(client),
        ),
        (
            "replace-empty",
            "true empty source with zero active parts clears target",
            lambda: replace_empty(client),
        ),
        (
            "final-byte-equivalence",
            "unmerged and optimized FINAL equals independent Python bytes",
            lambda: final_equivalence(client),
        ),
        (
            "delete-physical",
            "zero matching rows and physical old part files gone",
            lambda: delete_physical(client),
        ),
        (
            "ttl-datetime64",
            "DateTime64 TTL works directly",
            lambda: ttl_probe(client, False),
        ),
        (
            "ttl-fallback",
            "toDateTime fallback; mixed parts kept until all expire",
            lambda: ttl_probe(client, True),
        ),
    ]
    for identifier, expected, action in cases:
        if not only or identifier in only:
            manifest.attempt(identifier, expected, action)
