"""Small role, settings, mutation admission and failure classification probes."""

from __future__ import annotations

import struct
import gzip
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from typing import Any

import functional
from harness import Client, Manifest, ROOT, command, container


def setup(client: Client) -> None:
    for user in ["query_ro", "worker", "maint", "maint_candidate", "builder"]:
        client.query(f"CREATE USER IF NOT EXISTS {user} IDENTIFIED WITH no_password")
    client.query(
        "CREATE SETTINGS PROFILE IF NOT EXISTS spike_ro SETTINGS readonly=2 CONST, "
        "max_memory_usage=1073741824 MIN 1 MAX 1073741824, "
        "max_execution_time=10 MIN 0.001 MAX 10, "
        "max_rows_to_read=30000000 MIN 1 MAX 30000000, "
        "max_memory_usage_for_user=6442450944 CONST, use_query_cache=0 CONST, "
        "do_not_merge_across_partitions_select_final=1 CONST, "
        "optimize_move_to_prewhere_if_final=1 CONST TO query_ro"
    )
    client.query("GRANT SELECT ON spike.map_probe TO query_ro")
    client.query("ALTER USER query_ro SETTINGS log_queries=1")
    client.query("GRANT SELECT ON system.mutations TO maint")
    client.query("GRANT SELECT ON system.parts TO maint")
    client.query("GRANT INSERT ON spike.worker_live TO worker")
    client.query(
        "ALTER USER worker SETTINGS receive_timeout=60,send_timeout=60,async_insert=0"
    )


def readonly_http(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.quarantine SYNC")
    client.query(
        "CREATE TABLE spike.quarantine (code String,payload String) ENGINE=MergeTree ORDER BY code"
    )
    client.query("GRANT SELECT(code) ON spike.quarantine TO query_ro")
    reader = Client(client.evidence, user="query_ro")
    actual = reader.rows("SELECT name,value,min,max,readonly FROM system.settings")
    cases: list[dict[str, Any]] = []
    for method in ["GET", "POST"]:
        result = reader.query(
            "SELECT {v:UInt64} + 1",
            params={"v": 40},
            method=method,
            settings={
                "max_memory_usage": 536870912,
                "max_rows_to_read": 1000000,
                "max_execution_time": 5,
            },
        )
        assert result.text == "41"
        cases.append({"method": method, "allowed_tightening": result.query_id})
    negatives: list[tuple[str, str, dict[str, Any]]] = [
        ("memory_raise", "SELECT 1", {"max_memory_usage": 1073741825}),
        ("memory_zero", "SELECT 1", {"max_memory_usage": 0}),
        ("time_raise", "SELECT 1", {"max_execution_time": 11}),
        ("time_zero", "SELECT 1", {"max_execution_time": 0}),
        ("rows_raise", "SELECT 1", {"max_rows_to_read": 30000001}),
        ("rows_zero", "SELECT 1", {"max_rows_to_read": 0}),
        ("readonly_zero", "SELECT 1", {"readonly": 0}),
        ("cache", "SELECT 1", {"use_query_cache": 1}),
        ("profile", "SELECT 1", {"profile": "default"}),
        ("compatibility", "SELECT 1", {"compatibility": "24.1"}),
        ("other_setting", "SELECT 1", {"max_threads": 1}),
        ("insert", "INSERT INTO spike.map_probe (tenant) VALUES (9)", {}),
        ("alter", "ALTER TABLE spike.map_probe DELETE WHERE tenant=9", {}),
        ("create", "CREATE TABLE spike.forbidden (x UInt8) ENGINE=Memory", {}),
        ("backup", "BACKUP TABLE spike.map_probe TO File('spike-forbidden')", {}),
        ("restore", "RESTORE TABLE spike.map_probe FROM File('spike-forbidden')", {}),
        ("payload", "SELECT payload FROM spike.quarantine", {}),
        ("file", "SELECT * FROM file('probe','LineAsString')", {}),
        ("url", "SELECT * FROM url('http://127.0.0.1:1/probe','LineAsString')", {}),
    ]
    escapes = []
    for label, sql, settings in negatives:
        for method in ["GET", "POST"]:
            response = reader.query(sql, settings=settings, method=method, check=False)
            cases.append(
                {
                    "label": label,
                    "method": method,
                    "http": response.status,
                    "code": response.code,
                    "query_id": response.query_id,
                }
            )
            if response.status == 200:
                escapes.append(label + ":" + method)
    grants = client.scalar("SHOW GRANTS FOR query_ro")
    override_effective = {
        name: reader.rows(
            "SELECT name,value,min,max,readonly FROM system.settings WHERE name IN "
            "('readonly','max_memory_usage','max_execution_time','max_rows_to_read','use_query_cache')",
            settings={name: setting},
        )
        for name, setting in [("profile", "default"), ("compatibility", "24.1")]
    }
    return {
        "verdict": "REFUTED" if escapes else "PASS",
        "allowed_unlisted_settings": escapes,
        "actual_settings": actual,
        "effective_grants": grants,
        "cases": cases,
        "profile_ddl": client.scalar("SHOW CREATE SETTINGS PROFILE spike_ro"),
        "accepted_override_effective_limits": override_effective,
    }


def role_privacy(client: Client, manifest: Manifest) -> dict[str, Any]:
    key, value = "rolekey_" + uuid.uuid4().hex, "rolevalue_" + uuid.uuid4().hex
    reader = Client(client.evidence, user="query_ro")
    response = reader.query(
        "SELECT count() FROM spike.map_probe WHERE properties[{k:String}]={v:String}",
        params={"k": key, "v": value},
    )
    client.query("SYSTEM FLUSH LOGS")
    discovered = client.rows(
        "SELECT name FROM system.tables WHERE database='system' AND name LIKE '%_log%'"
    )
    fields = []
    for table in discovered:
        name = table["name"]
        assert name.replace("_", "").isalnum()
        scan = functional.scan_log(client, name, key, value)
        rows = scan["matches"]
        for row in rows:
            for field, content in row.items():
                if key in str(content) or value in str(content):
                    fields.append(
                        {
                            "table": name,
                            "field": field,
                            "query_id": row.get("query_id"),
                            "value": content,
                        }
                    )
    mutation_rows = client.rows(
        "SELECT * FROM system.mutations WHERE database='spike' AND table='map_probe'"
    )
    assert all(key not in str(row) and value not in str(row) for row in mutation_rows)
    live = client.scalar("SELECT * FROM system.processes FORMAT JSONEachRow")
    assert key not in live and value not in live
    # Candidate per privacy.md's explicit fallback, separate from failed original settings.
    client.query("ALTER USER query_ro SETTINGS log_queries=0 CONST")
    candidate_key = "disabledkey_" + uuid.uuid4().hex
    candidate_value = "disabledvalue_" + uuid.uuid4().hex
    candidate_id = "spike300-private-live-" + uuid.uuid4().hex
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending = pool.submit(
            reader.query,
            "SELECT sleep(2),count() FROM spike.map_probe WHERE properties[{k:String}]={v:String}",
            params={"k": candidate_key, "v": candidate_value},
            query_id=candidate_id,
        )
        deadline = time.monotonic() + 1.5
        live_candidate = []
        while time.monotonic() < deadline:
            live_candidate = client.rows("SELECT * FROM system.processes")
            if any(row["query_id"] == candidate_id for row in live_candidate):
                break
            time.sleep(0.05)
        candidate = pending.result(timeout=5)
    assert any(row["query_id"] == candidate_id for row in live_candidate), (
        "live candidate query not observed"
    )
    client.query("SYSTEM FLUSH LOGS")
    candidate_leaks = []
    for table in discovered:
        scan = functional.scan_log(
            client, table["name"], candidate_key, candidate_value
        )
        if scan["matching_rows"]:
            candidate_leaks.append(table["name"])
    stdout = command(["docker", "logs", container()], text=True)
    stdout.check_returncode()
    if any(
        probe in stdout.stdout + stdout.stderr
        for probe in [candidate_key, candidate_value]
    ):
        candidate_leaks.append("stdout")
    candidate_mutations = client.rows("SELECT * FROM system.mutations")
    for surface, rows in [
        ("system.processes", live_candidate),
        ("system.mutations", candidate_mutations),
    ]:
        if any(probe in str(rows) for probe in [candidate_key, candidate_value]):
            candidate_leaks.append(surface)
    stdout_path = manifest.directory / "query-role-privacy-stdout.txt.gz"
    stdout_path.write_bytes(
        gzip.compress((stdout.stdout + stdout.stderr).encode(), mtime=0)
    )
    client.query("ALTER USER query_ro SETTINGS log_queries=1")
    return {
        "verdict": "REFUTED" if fields else "PASS",
        "original_probe_query_id": response.query_id,
        "leak_fields": fields,
        "configuration": "ADR masking regex + warning + text/thread/span off",
        "known_baseline": "1-02/1-12 query text substitution without 3-01 config; this tests candidate config",
        "log_queries_zero_candidate": {
            "query_id": candidate.query_id,
            "leaks": candidate_leaks,
            "status": "REFUTED" if candidate_leaks else "PASS",
            "fresh_independent_key": candidate_key,
            "fresh_independent_value": candidate_value,
            "live_query_observed": True,
            "surfaces_scanned": [row["name"] for row in discovered]
            + ["stdout", "system.processes", "system.mutations"],
        },
        "raw_evidence": [str(stdout_path.relative_to(ROOT))],
    }


def thresholds(client: Client) -> dict[str, Any]:
    defaults = client.rows(
        "SELECT name,value FROM system.merge_tree_settings WHERE name IN "
        "('number_of_mutations_to_delay','number_of_mutations_to_throw')"
    )
    functional.create(client, "threshold_probe")
    functional.insert(client, "threshold_probe", [functional.fixture(1)])
    client.query(
        "ALTER TABLE spike.threshold_probe MODIFY SETTING number_of_mutations_to_delay=2,"
        "number_of_mutations_to_throw=3,min_delay_to_mutate_ms=100,max_delay_to_mutate_ms=100"
    )
    client.query("SYSTEM STOP MERGES spike.threshold_probe")
    results: list[dict[str, Any]] = []
    try:
        for index in range(5):
            reply = client.query(
                "ALTER TABLE spike.threshold_probe UPDATE properties=map('safe','x') WHERE tenant=1",
                check=False,
            )
            results.append(
                {
                    "attempt": index + 1,
                    "http": reply.status,
                    "code": reply.code,
                    "seconds": reply.wall_seconds,
                    "query_id": reply.query_id,
                }
            )
        # Resolve the symbolic code from this server, never guess its numeric value.
        codes = client.rows(
            "SELECT code,name FROM system.errors WHERE name='TOO_MANY_MUTATIONS'"
        )
        assert codes and any(row["code"] == int(codes[0]["code"]) for row in results)
    finally:
        client.query("SYSTEM START MERGES spike.threshold_probe")
    delay_sample = [
        row for row in results if row["http"] == 200 and row["seconds"] >= 0.08
    ]
    assert delay_sample, "no controlled delay observed"
    # Zero really disables both thresholds, regardless of production defaults.
    client.query(
        "ALTER TABLE spike.threshold_probe MODIFY SETTING number_of_mutations_to_delay=0,number_of_mutations_to_throw=0"
    )
    client.query("SYSTEM STOP MERGES spike.threshold_probe")
    zero = [
        client.query(
            "ALTER TABLE spike.threshold_probe UPDATE properties=map('safe','z') WHERE tenant=1"
        ).query_id
        for _ in range(5)
    ]
    client.query("SYSTEM START MERGES spike.threshold_probe")
    return {
        "effective_defaults": defaults,
        "controlled": results,
        "throw_symbolic": codes,
        "zero_disabled_queries": zero,
        "candidate_batch": 1,
        "candidate_below_controlled_delay": True,
        "production_batch_rule": "pending + candidate must stay below effective nonzero delay threshold",
    }


def empty_candidate(client: Client) -> dict[str, Any]:
    for name in ["empty_candidate", "empty_source", "empty_nonempty"]:
        client.query(f"DROP TABLE IF EXISTS spike.{name} SYNC")
        client.query(
            f"CREATE TABLE spike.{name} (day Date,n UInt64,state UInt8) ENGINE=MergeTree PARTITION BY day ORDER BY n"
        )
    client.query(
        f"INSERT INTO spike.empty_nonempty SELECT toDate('{functional.DAY}'),number,1 FROM numbers(101)"
    )
    client.query(
        f"INSERT INTO spike.empty_candidate SELECT toDate('{functional.DAY}'),number,1 FROM numbers(101)"
    )
    client.query("GRANT SELECT ON spike.empty_source TO builder")
    client.query("GRANT SELECT ON spike.empty_nonempty TO builder")
    client.query("GRANT ALTER DELETE, INSERT ON spike.empty_candidate TO builder")
    client.query(
        "ALTER USER builder SETTINGS allow_replace_partition_from_empty_source=0"
    )
    builder = Client(client.evidence, user="builder")
    sql = f"ALTER TABLE spike.empty_candidate REPLACE PARTITION '{functional.DAY}' FROM spike.empty_source"
    negative = builder.query(sql, check=False)
    assert negative.code == 36
    client.query(
        "ALTER USER builder SETTINGS allow_replace_partition_from_empty_source=1 CONST"
    )
    observed = []
    ready, stop = threading.Barrier(3), threading.Event()
    seen_full, seen_empty = threading.Event(), threading.Event()

    def read() -> list[str]:
        local = Client(client.evidence)
        ready.wait(timeout=10)
        values = []
        while not stop.is_set():
            value = local.scalar(
                f"SELECT count(),sum(n) FROM spike.empty_candidate WHERE day='{functional.DAY}'"
            )
            assert value in {"101\t5050", "0\t0"}, value
            (seen_full if value == "101\t5050" else seen_empty).set()
            values.append(value)
        return values

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(read) for _ in range(2)]
        ready.wait(timeout=10)
        try:
            assert seen_full.wait(5)
            positive = builder.query(sql)
            assert seen_empty.wait(5)
            for _ in range(5):
                builder.query(
                    f"ALTER TABLE spike.empty_candidate REPLACE PARTITION '{functional.DAY}' FROM spike.empty_nonempty"
                )
                builder.query(sql)
        finally:
            stop.set()
        for future in futures:
            observed.extend(future.result(timeout=10))
    source_parts = client.scalar(
        "SELECT count() FROM system.parts WHERE database='spike' AND table='empty_source' AND active"
    )
    assert source_parts == "0"
    assert client.scalar("SELECT count() FROM spike.empty_candidate") == "0"
    return {
        "default_negative_code": negative.code,
        "explicit_setting_query": positive.query_id,
        "source_active_parts": source_parts,
        "observations": dict(__import__("collections").Counter(observed)),
        "grants": client.scalar("SHOW GRANTS FOR builder"),
        "drop_substitution": False,
        "settings": builder.scalar(
            "SELECT name,value,readonly FROM system.settings WHERE name='allow_replace_partition_from_empty_source'"
        ),
    }


def current_role(client: Client) -> dict[str, Any]:
    description = client.rows("DESCRIBE system.processes")
    columns = [row["name"] for row in description]
    maint = Client(client.evidence, user="maint")
    select = maint.query(
        "SELECT query_id,user,elapsed FROM system.processes", check=False
    )
    kill = maint.query(
        "KILL QUERY WHERE query_id='spike300-no-such-query' SYNC", check=False
    )
    return {
        "verdict": "PASS"
        if "query_start_time" in columns and select.status == 200 and kill.status == 200
        else "REFUTED",
        "actual_columns": columns,
        "query_start_time_exists": "query_start_time" in columns,
        "select_status": select.status,
        "kill_status": kill.status,
        "kill_code": kill.code,
        "effective_grants": client.scalar("SHOW GRANTS FOR maint"),
        "required_contract_changes": "do not use nonexistent query_start_time; define explicit observation/KILL privileges",
    }


def kill_candidate(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.worker_live SYNC")
    client.query(
        "CREATE TABLE spike.worker_live (n UInt64) ENGINE=MergeTree ORDER BY n"
    )
    client.query("GRANT SELECT ON system.processes TO maint_candidate")
    client.query("GRANT KILL QUERY ON *.* TO maint_candidate")
    maint = Client(client.evidence, user="maint_candidate")
    worker = Client(client.evidence, user="worker")
    target, neighbor = (
        "spike300-target-" + uuid.uuid4().hex,
        "spike300-neighbor-" + uuid.uuid4().hex,
    )
    started = threading.Event()

    def slow_insert() -> Any:
        started.set()
        return worker.query(
            "INSERT INTO spike.worker_live SELECT number FROM numbers(200) WHERE sleepEachRow(0.05)=0",
            query_id=target,
            check=False,
        )

    with ThreadPoolExecutor(max_workers=2) as pool:
        target_future = pool.submit(slow_insert)
        neighbor_future = pool.submit(
            client.query, "SELECT sleep(2)", query_id=neighbor, check=False
        )
        assert started.wait(2)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            processes = maint.rows(
                "SELECT query_id,user,elapsed,query FROM system.processes WHERE query_id={q:String}",
                params={"q": target},
            )
            if processes:
                break
            time.sleep(0.05)
        assert processes and processes[0]["user"] == "worker"
        killed = maint.query(
            "KILL QUERY WHERE query_id={q:String} AND user={u:String} SYNC",
            params={"q": target, "u": "worker"},
        )
        result = target_future.result(timeout=15)
        neighbor_result = neighbor_future.result(timeout=15)
    assert result.status != 200 and neighbor_result.status == 200
    repeated = maint.query(
        "KILL QUERY WHERE query_id={q:String} AND user={u:String} SYNC",
        params={"q": target, "u": "worker"},
    )
    assert (
        maint.scalar(
            "SELECT count() FROM system.processes WHERE query_id={q:String}",
            params={"q": target},
        )
        == "0"
    )
    return {
        "visible_live_insert": processes,
        "kill": killed.text,
        "target_http": result.status,
        "neighbor_http": neighbor_result.status,
        "repeat": repeated.text,
        "effective_grants": client.scalar("SHOW GRANTS FOR maint_candidate"),
        "scope": "separate minimum candidate, not current maint role; elapsed is not an exact start timestamp",
    }


def kill_mutation(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.kill_mutation SYNC")
    client.query(
        "CREATE TABLE spike.kill_mutation (p UInt8,id UInt64,s String,n UInt8) ENGINE=ReplacingMergeTree "
        "PARTITION BY p ORDER BY id SETTINGS finished_mutations_to_keep=20"
    )
    for partition, text in [(1, "7"), (2, "bad")]:
        client.query(
            "INSERT INTO spike.kill_mutation SELECT {p:UInt8},1,{s:String},0",
            params={"p": partition, "s": text},
        )
    client.query("ALTER TABLE spike.kill_mutation UPDATE n=toUInt8(s) WHERE 1")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        rows = client.rows(
            "SELECT mutation_id,is_done,parts_to_do,latest_fail_reason FROM system.mutations WHERE database='spike' AND table='kill_mutation'"
        )
        good = client.scalar("SELECT n FROM spike.kill_mutation WHERE p=1")
        if rows and good == "7" and rows[0]["latest_fail_reason"]:
            break
        time.sleep(0.1)
    assert good == "7" and rows and not rows[0]["is_done"], (
        "partial mutation not observed"
    )
    identifier = rows[0]["mutation_id"]
    client.query("GRANT ALTER DELETE ON spike.kill_mutation TO maint_candidate")
    client.query("GRANT ALTER UPDATE ON spike.kill_mutation TO maint_candidate")
    client.query("GRANT SELECT ON system.mutations TO maint_candidate")
    maint = Client(client.evidence, user="maint_candidate")
    params = {"m": identifier}
    killed = maint.query(
        "KILL MUTATION WHERE database='spike' AND table='kill_mutation' AND mutation_id={m:String}",
        params=params,
    )
    repeated = maint.query(
        "KILL MUTATION WHERE database='spike' AND table='kill_mutation' AND mutation_id={m:String}",
        params=params,
    )
    after = client.rows("SELECT p,n FROM spike.kill_mutation ORDER BY p")
    assert after == [{"p": 1, "n": 7}, {"p": 2, "n": 0}]
    assert (
        client.scalar(
            "SELECT count() FROM system.mutations WHERE database='spike' AND table='kill_mutation' AND NOT is_done"
        )
        == "0"
    )
    return {
        "exact_mutation_id": identifier,
        "partial_before_kill": rows,
        "kill": killed.text,
        "repeat": repeated.text,
        "after": after,
        "already_applied_not_rolled_back": True,
    }


def data_errors(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.rowbinary_errors SYNC")
    client.query(
        "CREATE TABLE spike.rowbinary_errors (id UInt64,source Enum8('public_browser'=1,'trusted_server'=2),payload String) ENGINE=MergeTree ORDER BY id"
    )
    client.query("GRANT INSERT ON spike.rowbinary_errors TO worker")
    writer = Client(client.evidence, user="worker")
    sql = "INSERT INTO spike.rowbinary_errors FORMAT RowBinary"
    good = struct.pack("<Qb", 1, 1) + b"\x02ok"
    assert writer.query(sql, payload=good).status == 200
    malformed = [
        struct.pack("<Qb", 2, 1) + b"\x0aten",
        struct.pack("<Qb", 3, 99) + b"\x02ok",
    ]
    results = []
    for payload in malformed:
        response = writer.query(sql, payload=payload, check=False)
        results.append(
            {
                "status": response.status,
                "code": response.code,
                "response": response.text,
                "query_id": response.query_id,
            }
        )
    large = writer.query(
        sql,
        payload=struct.pack("<Qb", 4, 1) + functional.varuint(1073741825),
        check=False,
    )
    assert large.code == 131
    results.append(
        {
            "status": large.status,
            "code": large.code,
            "response": large.text,
            "query_id": large.query_id,
            "declared_size": 1073741825,
            "allocated_large_payload": False,
        }
    )
    assert results[0]["status"] != 200, "truncated single-row RowBinary was accepted"
    codes = sorted({row["code"] for row in results if row["code"] is not None})
    symbolic = client.rows(
        "SELECT code,name FROM system.errors WHERE code IN {codes:Array(Int32)}",
        params={"codes": str(codes)},
    )
    return {
        "singleton_RowBinary": results,
        "symbolic": symbolic,
        "good_control": "one worker row accepted",
        "worker_policy": {
            "deterministic_allowlist_observed": symbolic,
            "unknown": "retry entire batch by default; never wildcard CANNOT_PARSE_*",
        },
        "primary_source": "https://github.com/ClickHouse/ClickHouse/blob/master/src/Common/ErrorCodes.cpp",
        "version_proof": "numeric+symbolic responses and system.errors from pinned 26.8.36.3; exact git source fetch returned 404",
        "classification_guard": "33 can also be truncated transport: quarantine only after complete owned singleton buffer reproduces; otherwise retry",
        "enum_probe": "unknown raw enum value 99 accepted; mapping must validate enum invariants itself",
        "scope": "empirical candidates only; not all parsing codes or arbitrary server errors are data errors",
    }


def temporary_errors(client: Client) -> dict[str, Any]:
    client.query("DROP TABLE IF EXISTS spike.parts_errors SYNC")
    client.query(
        "CREATE TABLE spike.parts_errors (id UInt64) ENGINE=MergeTree ORDER BY id "
        "SETTINGS parts_to_delay_insert=1,parts_to_throw_insert=2,min_delay_to_insert_ms=1,max_delay_to_insert=1"
    )
    client.query("SYSTEM STOP MERGES spike.parts_errors")
    results = []
    try:
        for index in range(4):
            response = client.query(
                "INSERT INTO spike.parts_errors SELECT {n:UInt64}",
                params={"n": index},
                check=False,
            )
            results.append(
                {
                    "query_id": response.query_id,
                    "http": response.status,
                    "code": response.code,
                    "text": response.text,
                }
            )
    finally:
        client.query("SYSTEM START MERGES spike.parts_errors")
    assert any(row["code"] == 252 for row in results)
    resource = client.query(
        "SELECT groupArray(number) FROM numbers(100000) SETTINGS max_memory_usage=1",
        check=False,
    )
    assert resource.status != 200
    # Isolated dead loopback port, no network mutation or external target.
    import urllib.error
    import urllib.request

    try:
        urllib.request.urlopen("http://127.0.0.1:18999", timeout=0.25)
    except urllib.error.URLError as error:
        network = type(error.reason).__name__
    else:
        raise AssertionError("negative network port unexpectedly listening")
    return {
        "parts": results,
        "resource": {
            "http": resource.status,
            "code": resource.code,
            "text": resource.text,
        },
        "network": network,
        "unknown_code_policy": "retry; no quarantine",
        "temporary_codes": [252, resource.code],
    }


def tzdata_reference(client: Client) -> dict[str, Any]:
    allow = ROOT.parents[1] / "config/timezones.allow"
    header = allow.read_text().splitlines()[:15]
    version = client.scalar("SELECT version()")
    return {
        "version": version,
        "allowlist_header": header,
        "allowlist_sha256": __import__("hashlib")
        .sha256(allow.read_bytes())
        .hexdigest(),
        "provenance": "scripts/ci/tzdata_offsets.py; ticket 1-12; pinned same Docker digest as docker-compose.dev.yml",
        "control": client.scalar(
            "SELECT timezoneOffset(toDateTime('1960-01-01 00:00:00','Africa/Monrovia'))"
        ),
        "scope": "reuse existing complete 2020-2037 three-runtime allowlist proof; no fresh heavy scan claimed",
    }


def run(client: Client, manifest: Manifest, only: list[str] | None = None) -> None:
    setup(client)
    cases = [
        (
            "readonly-http",
            "only listed bounded settings change; GET/POST read-only/grants enforced",
            lambda: readonly_http(client),
        ),
        (
            "privacy-query-role",
            "ADR candidate config hides all query_ro canaries, all discovered logs",
            lambda: role_privacy(client, manifest),
        ),
        (
            "replace-empty-candidate",
            "builder explicit setting replaces nonempty target with true empty source atomically",
            lambda: empty_candidate(client),
        ),
        (
            "mutation-thresholds",
            "real defaults, controlled delay/throw, zero disabled",
            lambda: thresholds(client),
        ),
        (
            "kill-current-role",
            "current maint schema/grants support ADR fence",
            lambda: current_role(client),
        ),
        (
            "kill-minimum-candidate",
            "target worker INSERT killed; neighbor survives; repeat empty",
            lambda: kill_candidate(client),
        ),
        (
            "kill-mutation",
            "exact partially-applied mutation cancellation never rolls back",
            lambda: kill_mutation(client),
        ),
        (
            "data-error-codes",
            "real worker singleton RowBinary errors, numeric/symbolic, good control",
            lambda: data_errors(client),
        ),
        (
            "temporary-errors",
            "parts/resource/network/unknown errors retry",
            lambda: temporary_errors(client),
        ),
        (
            "tzdata",
            "same pinned image as proven 1-12 allowlist with historical negative control",
            lambda: tzdata_reference(client),
        ),
    ]
    for identifier, expected, action in cases:
        if not only or identifier in only:
            manifest.attempt(identifier, expected, action)
