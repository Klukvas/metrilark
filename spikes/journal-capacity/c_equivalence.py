"""Native partitioned equivalence, cached custom plans and finite RC/atomicity proof for C."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import hashlib
import json
import time
from typing import Any
from uuid import UUID

from c_runtime import (HOUR, SCHEMA, NamedPg, array, bounds, gate, metrics, now,
                       require_writer, save, seed_base, source, timestamp)
from diagnose_c import EXPLAIN, Budget, seed_inputs
from runtime import execute

ENV = str(UUID(hashlib.md5(b"c210-equivalence").hexdigest()))
OTHER_ENV = str(UUID(hashlib.md5(b"c210-other").hexdigest()))


def fixture(connection: NamedPg) -> None:
    execute(connection, f"CREATE SCHEMA {SCHEMA} AUTHORIZATION journal_maint")
    execute(connection, f"GRANT USAGE ON SCHEMA {SCHEMA} TO ingest_writer,journal_owner")
    for table in ("event", "business"):
        # Isolated copies: never ALTER/INSERT the retained seed or its indexes/statistics.
        execute(connection, f"CREATE TABLE {SCHEMA}.dedup_{table}_key "
                f"(LIKE journal.dedup_{table}_key INCLUDING DEFAULTS) PARTITION BY RANGE(accepted_at)")
        dimension = "source_class,event_id" if table == "event" else "name,bk_tag"
        execute(connection, f"CREATE INDEX ON {SCHEMA}.dedup_{table}_key(environment_id,{dimension})")
        columns = ("event_id", "fp_tag") if table == "event" else ("name", "bk_tag", "original_event_id")
        for hour in range(-(96 if table == "event" else 168) - 1, 73):
            leaf = f"dedup_{table}_key_h{hour + 200}"
            execute(connection, f"CREATE TABLE {SCHEMA}.{leaf} PARTITION OF {SCHEMA}.dedup_{table}_key "
                    f"FOR VALUES FROM ('{timestamp(seed_base() + hour * HOUR)}') "
                    f"TO ('{timestamp(seed_base() + (hour + 1) * HOUR)}')")
            execute(connection, f"ALTER TABLE {SCHEMA}.{leaf} " + ",".join(
                f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
        execute(connection, f"ALTER TABLE {SCHEMA}.dedup_{table}_key " + ",".join(
            f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
        execute(connection, f"ALTER TABLE {SCHEMA}.dedup_{table}_key OWNER TO journal_maint")
        execute(connection, f"GRANT SELECT,INSERT ON {SCHEMA}.dedup_{table}_key TO ingest_writer")
    execute(connection, f"CREATE TABLE {SCHEMA}.atomic_journal(event_id text COLLATE \"C\")")
    execute(connection, f"GRANT SELECT,INSERT ON {SCHEMA}.atomic_journal TO ingest_writer")


def insert(connection: NamedPg, table: str, key: str | bytes, accepted: int,
           *, env: str = ENV, dimension: str = "purchase", kid: int = 1) -> None:
    if table == "event":
        sql = f"INSERT INTO {SCHEMA}.dedup_event_key VALUES($1::uuid,$2::smallint,$3::text,$4::timestamptz,$1::uuid,$5::bytea,$6::smallint,1,1)"
        values = [env, "2" if dimension == "purchase" else dimension, str(key), timestamp(accepted), "\\x58", str(kid)]
    else:
        assert isinstance(key, bytes)
        sql = f"INSERT INTO {SCHEMA}.dedup_business_key VALUES($1::uuid,$2::text,$3::bytea,$4::smallint,$5::timestamptz,$1::uuid,$6::text)"
        values = [env, dimension, "\\x" + key.hex(), str(kid), timestamp(accepted), "stored-" + key.hex()]
    connection.bound(sql, values)


def compare(connection: NamedPg, table: str, parameters: list[str], expected: int) -> dict[str, Any]:
    query = source(table, fixture=True)
    normal = sorted(connection.bound(query, parameters))
    execute(connection, "SET enable_partition_pruning=off")
    reference = sorted(connection.bound(query, parameters))
    execute(connection, "SET enable_partition_pruning=on")
    assert normal == reference and len(normal) == expected, (table, parameters, normal, reference, expected)
    return {"parameters": parameters, "candidate": normal, "pruning_off_reference": reference,
            "expected": expected}


def boundary_vectors(connection: NamedPg) -> list[dict[str, Any]]:
    results = []
    for offset in (0, 123457):
        received = seed_base() + offset
        for table in ("event", "business"):
            lower = received - (96 if table == "event" else 168) * HOUR
            upper = received + HOUR
            for label, accepted, expected in (("W-minus-1us", lower + 1, 1),
                    ("W", lower, 1), ("W-plus-1us", lower - 1, 0),
                    ("upper-minus-1us", upper - 1, 1), ("upper", upper, 0)):
                key = f"{table}-{offset}-{label}"
                value = key.encode() if table == "business" else key
                insert(connection, table, value, accepted)
                parameters = [ENV, "purchase" if table == "business" else "2",
                              array([value, value]), *bounds(table, received)]
                result = compare(connection, table, parameters, expected)
                results.append({"table": table, "case": label, "received_offset_us": offset,
                                "accepted_at": timestamp(accepted), **result})
    return results


def identity_vectors(connection: NamedPg) -> list[dict[str, Any]]:
    received = seed_base() + 123457
    insert(connection, "business", b"X", received, kid=1)
    insert(connection, "business", b"Y", received, kid=2)
    insert(connection, "business", b"refund-only", received, dimension="refund")
    insert(connection, "event", "Case", received)
    insert(connection, "event", "case", received)
    insert(connection, "event", "source-only", received, dimension="3")
    cases = []
    for table, env, dimension, keys, expected, label in (
        ("business", ENV, "purchase", [b"X", b"Y", b"X"], 2, "X-kidB-vs-stored-kidA-live-Y"),
        ("business", ENV, "purchase", [b"refund-only"], 0, "refund-purchase-miss"),
        ("business", OTHER_ENV, "purchase", [b"X"], 0, "environment-isolation"),
        ("business", ENV, "purchase", [b"x", b"X\x00", b"\x00X"], 0, "bytea-exact"),
        ("business", ENV, "purchase", [], 0, "empty-business"),
        ("event", ENV, "2", ["Case", "case", "CASE", "Case"], 2, "C-collation-exact-and-dedup"),
        ("event", ENV, "2", ["source-only"], 0, "source-isolation"),
        ("event", OTHER_ENV, "2", ["Case"], 0, "event-environment-isolation"),
    ):
        result = compare(connection, table, [env, dimension, array(keys), *bounds(table, received)], expected)
        cases.append({"case": label, "table": table, **result})
    for table in ("event", "business"):
        keys = [f"mix-{i}" for i in range(100)]
        for key in keys[:50]:
            insert(connection, table, key.encode() if table == "business" else key, received)
        values = [key.encode() for key in keys] if table == "business" else keys
        cases.append({"case": "B100-half-hit-half-miss", "table": table,
                      **compare(connection, table, [ENV, "purchase" if table == "business" else "2",
                                array(values), *bounds(table, received)], 50)})
    return [{**case, "input_kids": {"X": 2, "Y": 1}, "stored_kids": {"X": 1, "Y": 2}} if case["case"] == "X-kidB-vs-stored-kidA-live-Y" else case for case in cases]


def prepared_vectors(connection: NamedPg, *, fixture: bool) -> list[dict[str, Any]]:
    result = []
    for table in ("event", "business"):
        for offset in (0, 123457):
            received = seed_base() + offset
            expected = (97 if table == "event" else 169) + bool(offset)
            total = int(connection.scalar(f"SELECT count(*) FROM pg_inherits WHERE inhparent='{SCHEMA if fixture else 'journal'}.dedup_{table}_key'::regclass") or 0)
            name = f"c_{table}_{offset}_{int(fixture)}"
            connection.prepare(name, EXPLAIN + source(table, fixture=fixture))
            keys: list[Any] = [b"X"] if table == "business" else ["Case"]
            parameters = [ENV, "purchase" if table == "business" else "2", array(keys), *bounds(table, received)]
            runs = []
            for _ in range(6):
                execute(connection, "BEGIN READ ONLY")
                plan = json.loads(connection.prepared(name, parameters)[0][0])[0]
                metric = metrics(plan, total)
                assert metric["represented_leaves"] == expected, metric
                locks = connection.bound("SELECT count(*)::text,count(*) FILTER(WHERE fastpath)::text FROM pg_locks WHERE pid=pg_backend_pid()", [])
                assert int(locks[0][0]) <= 1024
                relation_locks = connection.bound("SELECT c.relkind,count(*)::text,count(*) FILTER(WHERE l.fastpath)::text FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE l.pid=pg_backend_pid() AND c.relnamespace=$1::regnamespace GROUP BY c.relkind ORDER BY c.relkind", [SCHEMA if fixture else "journal"])
                execute(connection, "COMMIT")
                runs.append({"plan": plan, "metrics": metric, "all_locks": locks, "relation_locks": relation_locks})
            counts = connection.bound("SELECT custom_plans::text,generic_plans::text FROM pg_prepared_statements WHERE name=$1", [name])
            assert counts == [["6", "0"]], counts
            if not fixture and offset:
                assert runs[-1]["metrics"]["planning_pruned"] == 71
            result.append({"table": table, "offset_us": offset, "fixture": fixture,
                           "prepared_name": name, "counts": counts, "runs": runs})
    return result


def dst_vectors(connection: NamedPg) -> list[dict[str, Any]]:
    from diagnose_c import microseconds
    results = []
    # Real partition fixtures at both US DST changes; bind bounds are UTC durations.
    for received_text in ("2026-03-08T07:00:00.123457+00:00", "2026-11-01T06:00:00.123457+00:00"):
        received = microseconds(datetime.fromisoformat(received_text))
        for table in ("event", "business"):
            accepted = received - (96 if table == "event" else 168) * HOUR
            leaf = f"dedup_{table}_key_dst_{received}"
            lower_hour = accepted // HOUR * HOUR
            execute(connection, f"CREATE TABLE {SCHEMA}.{leaf} PARTITION OF {SCHEMA}.dedup_{table}_key FOR VALUES FROM ('{timestamp(lower_hour)}') TO ('{timestamp(lower_hour + HOUR)}')")
            columns = ("event_id", "fp_tag") if table == "event" else ("name", "bk_tag", "original_event_id")
            execute(connection, f"ALTER TABLE {SCHEMA}.{leaf} " + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
            key = f"dst-{received}"
            value = key.encode() if table == "business" else key
            insert(connection, table, value, accepted)
            parameters = [ENV, "purchase" if table == "business" else "2", array([value]), *bounds(table, received)]
            execute(connection, "SET TimeZone='UTC'")
            utc_rows = connection.bound(source(table, fixture=True), parameters)
            execute(connection, "SET TimeZone='America/New_York'")
            local_rows = connection.bound(source(table, fixture=True), parameters)
            assert utc_rows == local_rows and len(utc_rows) == 1
            results.append({"table": table, "received": received_text, "bounds": bounds(table, received), "utc": utc_rows, "non_utc_dst": local_rows})
    execute(connection, "SET TimeZone='UTC'")
    return results


def atomic_rc() -> dict[str, Any]:
    received = seed_base() + 123457
    with NamedPg("ingest_writer", application="c210-rc-winner") as winner, NamedPg("ingest_writer", application="c210-rc-loser") as loser:
        require_writer(winner)
        require_writer(loser)
        execute(winner, "BEGIN; SET LOCAL statement_timeout='5s'")
        winner.bound("SELECT journal.lock_keys($1::bigint[])", [array([210991])])
        insert(winner, "event", "atomic-rc", received)
        winner.bound(f"INSERT INTO {SCHEMA}.atomic_journal VALUES($1)", ["atomic-rc"])
        execute(loser, "BEGIN; SET LOCAL statement_timeout='5s'")
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(loser.bound, "SELECT journal.lock_keys($1::bigint[])", [array([210991])])
            time.sleep(0.1)
            with NamedPg() as observer:
                wait = observer.bound("SELECT wait_event_type,wait_event FROM pg_stat_activity WHERE pid=$1::int", [str(loser.pid)])
            assert wait == [["Lock", "advisory"]]
            execute(winner, "SET LOCAL statement_timeout=0; COMMIT")
            future.result(timeout=2)
        rows = loser.bound(source("event", fixture=True), [ENV, "2", array(["atomic-rc"]), *bounds("event", received)])
        assert len(rows) == 1
        execute(loser, "SET LOCAL statement_timeout=0; COMMIT")
        execute(winner, "BEGIN; SET LOCAL statement_timeout='5s'")
        winner.bound("SELECT journal.lock_keys($1::bigint[])", [array([210992])])
        insert(winner, "event", "atomic-rollback", received)
        winner.bound(f"INSERT INTO {SCHEMA}.atomic_journal VALUES($1)", ["atomic-rollback"])
        execute(winner, "ROLLBACK")
        counts = winner.bound(f"SELECT (SELECT count(*) FROM {SCHEMA}.dedup_event_key WHERE event_id=$1)::text,(SELECT count(*) FROM {SCHEMA}.atomic_journal WHERE event_id=$1)::text", ["atomic-rollback"])
        committed = winner.bound(f"SELECT (SELECT count(*) FROM {SCHEMA}.dedup_event_key WHERE event_id=$1)::text,(SELECT count(*) FROM {SCHEMA}.atomic_journal WHERE event_id=$1)::text", ["atomic-rc"])
        assert counts == [["0", "0"]] and committed == [["1", "1"]]
    return {"wait": wait, "fresh_rc_rows": rows, "atomic_rollback": counts, "atomic_commit": committed}


def combined_locks() -> dict[str, Any]:
    with NamedPg("ingest_writer", application="c210-combined-B100-locks") as writer:
        require_writer(writer)
        received = seed_base() + 123457
        event_keys = [f"lock-{index}" for index in range(100)]
        tags = [f"lock-{index}-{kid}".encode() for index in range(100) for kid in (1, 2)]
        hashes = list(range(921000, 921300))
        execute(writer, "BEGIN; SET LOCAL statement_timeout='5s'")
        writer.bound("SELECT journal.lock_keys($1::bigint[])", [array(hashes)])
        writer.bound(source("event", fixture=True), [ENV, "2", array(event_keys), *bounds("event", received)])
        writer.bound(source("business", fixture=True), [ENV, "purchase", array(tags), *bounds("business", received)])
        insert(writer, "event", "combined-lock-insert", received)
        insert(writer, "business", b"combined-lock-insert-A", received, kid=1)
        insert(writer, "business", b"combined-lock-insert-B", received, kid=2)
        writer.bound(f"INSERT INTO {SCHEMA}.atomic_journal VALUES($1)", ["combined-lock-insert"])
        grouped = writer.bound("SELECT locktype,mode,fastpath::text,count(*)::text FROM pg_locks WHERE pid=pg_backend_pid() GROUP BY locktype,mode,fastpath ORDER BY locktype,mode,fastpath", [])
        total = sum(int(row[3]) for row in grouped)
        advisory = sum(int(row[3]) for row in grouped if row[0] == "advisory")
        assert advisory == 300 and total <= 1024, grouped
        envelope = writer.bound("SELECT current_setting('server_version_num'),current_setting('max_locks_per_transaction')", [])
        assert envelope[0][0].startswith("18") and envelope[0][1] == "1024"
        execute(writer, "ROLLBACK")
    return {"batch": 100, "event_keys": 100, "business_tags_all_two_live_kids": 200,
            "sorted_advisory_hashes": hashes, "lock_groups": grouped, "total_locks": total,
            "advisory_locks": advisory, "postgres_envelope": envelope,
            "scope": "same transaction event+business lookup, both key INSERTs and journal INSERT; rolled back; actual PG18 fastpath flags"}


def run() -> dict[str, Any]:
    ci = gate("C-partition-equivalence")
    started = now()
    with NamedPg(application="c210-equivalence") as connection:
        execute(connection, "SET jit=off; SET plan_cache_mode=force_custom_plan; SET TimeZone='UTC'; SET statement_timeout='20s'")
        fixture(connection)
        vectors = boundary_vectors(connection)
        identities = identity_vectors(connection)
        fixture_plans = prepared_vectors(connection, fixture=True)
        dst = dst_vectors(connection)
    ci += gate("C-prepared-live")
    with NamedPg("ingest_writer", application="c210-prepared-live") as writer:
        sessions = require_writer(writer)
        live_plans = prepared_vectors(writer, fixture=False)
    atomic = atomic_rc()
    combined = combined_locks()
    result = {"status": "PASS", "boundary_vectors": vectors, "identity_vectors": identities,
              "dst": dst, "fixture_prepared": fixture_plans, "live_prepared": live_plans,
              "atomic_rc": atomic, "combined_locks": combined, "session": sessions, "ci": ci,
              "elapsed_seconds": (now() - started) / 1e6}
    save("equivalence", result)
    return result


def diagnostics() -> dict[str, Any]:
    started = now()
    active_budget = Budget(limit=1800)
    results = []
    for table in ("event", "business"):
        for batch in (1, 10, 100):
            wait_start = time.monotonic()
            ci = gate(f"C-diagnostic-{table}-B{batch}")
            active_budget.waited += time.monotonic() - wait_start
            active_budget.remaining()
            with NamedPg("ingest_writer", application="c210-diagnostic") as writer:
                require_writer(writer)
                inputs = seed_inputs(table, batch)
                runs = []
                for execution in range(6):
                    plans = []
                    for env in sorted({row["environment"] for row in inputs}):
                        parameters = [str(UUID(hashlib.md5(env.encode()).hexdigest())),
                                      "purchase" if table == "business" else "2",
                                      array([row["key"] for row in inputs if row["environment"] == env]),
                                      *bounds(table, seed_base() + 123457)]
                        writer.sock.settimeout(min(20, active_budget.remaining()))
                        plan = json.loads(writer.bound(EXPLAIN + source(table), parameters)[0][0])[0]
                        metric = metrics(plan, 169 if table == "event" else 241)
                        plans.append({"parameters": parameters, "plan": plan, "metrics": metric})
                    total = sum(item["metrics"]["planning_ms"] + item["metrics"]["execution_ms"] for item in plans)
                    runs.append({"execution": execution + 1, "plans": plans, "total_ms": total})
            value = {"table": table, "B": batch, "groups": len(plans), "runs": runs,
                     "ci": ci, "cpu_proxy_cores_first": runs[0]["total_ms"] / batch,
                     "cpu_proxy_percent_of_5_first": runs[0]["total_ms"] / batch * 20,
                     "scope": "six finite EXPLAIN diagnostics; not capacity/p95/load"}
            save(f"plans/{table}-B{batch}", value)
            results.append({key: value[key] for key in ("table", "B", "groups", "cpu_proxy_cores_first", "cpu_proxy_percent_of_5_first")})
    elapsed = (now() - started) / 1e6
    assert elapsed - active_budget.waited <= 1800
    result = {"status": "PASS", "results": results, "elapsed_seconds": elapsed,
              "quiet_wait_seconds": active_budget.waited, "active_seconds": elapsed - active_budget.waited, "active_limit_seconds": 1800}
    save("diagnostics", result)
    return result
