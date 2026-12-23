"""One bounded original/candidate diagnostic; no timed capacity experiment."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta
import os
import json
import time
from typing import Any

from runtime import ROOT, RUN, execute, save, sql
from sql_pair import validate_triples
from wire import Pg


def quoted(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def prepare(connection: Pg) -> None:
    execute(connection, "SET plan_cache_mode=force_custom_plan; SET timezone='UTC'")
    for table in ("event", "business"):
        for variant in ("any", "unnest"):
            source = (ROOT / "sql" / f"{table}_{variant}.sql").read_text()
            execute(connection, f"PREPARE {table}_{variant} AS {source}")


def vector_sql(
    table: str,
    variant: str,
    environments: list[str],
    dimensions: list[Any],
    keys: list[str],
    received: str,
) -> str:
    business = table == "business"
    received_literal = str(
        int(datetime.fromisoformat(received).timestamp()) * 1000000
        + datetime.fromisoformat(received).microsecond
    )
    environment = environments[0]
    if variant == "any":
        # ANY baseline's contract: one environment and one dimension per request.
        values = ",".join(
            (f"decode({quoted(key)},'hex')" if business else quoted(key))
            for key in keys
        )
        kind = "bytea" if business else "text"
        return f"EXECUTE {table}_any({quoted(environment)},ARRAY[{values}]::{kind}[],{received_literal})"
    env_values = ",".join(f"md5({quoted(env)})::uuid::text" for env in environments)
    dimensions_sql = ",".join(quoted(str(value)) for value in dimensions)
    key_values = ",".join(
        (f"decode({quoted(key)},'hex')" if business else quoted(key)) for key in keys
    )
    dimension_kind, key_kind = ("text", "bytea") if business else ("smallint", "text")
    return f"EXECUTE {table}_unnest(ARRAY[{env_values}]::text[],ARRAY[{dimensions_sql}]::{dimension_kind}[],ARRAY[{key_values}]::{key_kind}[],{received_literal})"


def equivalence(connection: Pg, base: str) -> list[dict[str, Any]]:
    execute(connection, "BEGIN")
    received = datetime.fromisoformat(base)
    for table, history, columns in (
        ("dedup_event_key", 97, ("event_id", "fp_tag")),
        ("dedup_business_key", 169, ("name", "bk_tag", "original_event_id")),
    ):
        leaf = f"{table}_equivalence"
        execute(
            connection,
            f"CREATE TABLE journal.{leaf} PARTITION OF journal.{table} FOR VALUES FROM ('{base}'::timestamptz-interval '{history} hours') TO ('{base}'::timestamptz-interval '{history - 1} hours')",
        )
        execute(
            connection,
            f"ALTER TABLE journal.{leaf} "
            + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns),
        )
    cases = []
    for table, window in (
        ("event", timedelta(hours=96)),
        ("business", timedelta(days=7)),
    ):
        for label, delta, expected in (
            ("W-minus-epsilon", timedelta(microseconds=1), 1),
            ("W-inclusive", timedelta(), 1),
            ("W-plus-epsilon", -timedelta(microseconds=1), 0),
            ("upper-minus-epsilon", window + timedelta(hours=1, microseconds=-1), 1),
            ("upper-exclusive", window + timedelta(hours=1), 0),
        ):
            accepted = (received - window + delta).isoformat()
            key = f"eq-{table}-{label}"
            tag = key.encode().hex()
            if table == "event":
                execute(
                    connection,
                    "INSERT INTO journal.dedup_event_key VALUES(md5('eq')::uuid,2,"
                    f"{quoted(key)},{quoted(accepted)},md5('eqorg')::uuid,decode('aa','hex'),1,1,1)",
                )
            else:
                execute(
                    connection,
                    "INSERT INTO journal.dedup_business_key VALUES(md5('eq')::uuid,'purchase',"
                    f"decode({quoted(tag)},'hex'),1,{quoted(accepted)},md5('eqorg')::uuid,'original')",
                )
            keys = [tag if table == "business" else key] * 2
            results = [
                execute(
                    connection,
                    vector_sql(
                        table,
                        variant,
                        ["eq"] * 2,
                        ["purchase" if table == "business" else 2] * 2,
                        keys,
                        base,
                    ),
                )["rows"]
                for variant in ("any", "unnest")
            ]
            assert (
                sorted(results[0]) == sorted(results[1]) and len(results[0]) == expected
            ), (label, results)
            cases.append(
                {
                    "table": table,
                    "case": label,
                    "accepted_at": accepted,
                    "expected": expected,
                    "original": results[0],
                    "candidate": results[1],
                    "input_duplicate": True,
                }
            )
        # Missing key and cross-environment must miss both paths.
        for env, key, label in (
            (
                "other-env",
                (
                    f"eq-{table}-W-inclusive".encode().hex()
                    if table == "business"
                    else f"eq-{table}-W-inclusive"
                ),
                "environment-isolation",
            ),
            ("eq", "ff" if table == "business" else "missing", "new-key"),
        ):
            results = [
                execute(
                    connection,
                    vector_sql(
                        table,
                        v,
                        [env],
                        ["purchase" if table == "business" else 2],
                        [key],
                        base,
                    ),
                )["rows"]
                for v in ("any", "unnest")
            ]
            assert results == [[], []]
            cases.append(
                {"table": table, "case": label, "original": [], "candidate": []}
            )
    # Required kid provenance mismatch: input X generated by B; stored X belongs A.
    execute(
        connection,
        f"INSERT INTO journal.dedup_business_key VALUES(md5('eq')::uuid,'purchase',decode('58','hex'),1,{quoted(base)},md5('eqorg')::uuid,'stored-X-A'),(md5('eq')::uuid,'purchase',decode('59','hex'),2,{quoted(base)},md5('eqorg')::uuid,'stored-Y-B')",
    )
    original = execute(
        connection,
        vector_sql(
            "business", "any", ["eq", "eq"], ["purchase"] * 2, ["58", "59"], base
        ),
    )["rows"]
    candidate = execute(
        connection,
        vector_sql(
            "business", "unnest", ["eq"] * 3, ["purchase"] * 3, ["58", "59", "58"], base
        ),
    )["rows"]
    assert sorted(original) == sorted(candidate) and len(candidate) == 2
    assert any(row[1] == "stored-X-A" for row in candidate)
    cases.append(
        {
            "case": "input-X-kidB/stored-X-kidA/other-live-tagY",
            "input_provenance": {"X": "kidB", "Y": "kidA"},
            "stored_provenance": {"X": "kidA", "Y": "kidB"},
            "original": original,
            "candidate": candidate,
            "stored_kid_predicate": False,
        }
    )
    # Mixed full tuples cannot produce Cartesian env/name/tag combinations.
    execute(
        connection,
        f"INSERT INTO journal.dedup_business_key VALUES(md5('eq')::uuid,'other-name',decode('5a','hex'),2,{quoted(base)},md5('eqorg')::uuid,'wrong-name')",
    )
    wrong_name = execute(
        connection, vector_sql("business", "unnest", ["eq"], ["purchase"], ["5a"], base)
    )["rows"]
    wrong_source = execute(
        connection,
        vector_sql("event", "unnest", ["eq"], [3], ["eq-event-W-inclusive"], base),
    )["rows"]
    mixed = execute(
        connection,
        vector_sql(
            "business",
            "unnest",
            ["eq", "other-env"],
            ["purchase", "other-name"],
            ["5a", "58"],
            base,
        ),
    )["rows"]
    assert wrong_name == wrong_source == mixed == []
    # UUID casing differences deduplicate after UUID conversion, before JOIN.
    uuid_env = connection.scalar("SELECT md5('eq')::uuid::text")
    normalized = execute(
        connection,
        f"EXECUTE business_unnest(ARRAY['{uuid_env}','{uuid_env.upper()}'],ARRAY['purchase','purchase'],ARRAY[decode('58','hex'),decode('58','hex')],{int(received.timestamp()) * 1000000})",
    )["rows"]
    assert normalized == [["\\x58", "stored-X-A"]], normalized
    cases.append(
        {
            "case": "mixed-tuples/dimension-isolation/uuid-normalization",
            "wrong_name": wrong_name,
            "wrong_source": wrong_source,
            "mixed": mixed,
            "normalized": normalized,
        }
    )
    # Actual typed lengths/nulls are rejected before native UNNEST can pad/truncate.
    rejects = []
    for envs, dims, keys, business in (
        (["00000000-0000-0000-0000-000000000000"], [], [], False),
        ([None], [2], ["x"], False),
        (["00000000-0000-0000-0000-000000000000"], ["2"], ["x"], False),
        (["00000000-0000-0000-0000-000000000000"], ["purchase"], ["not-bytes"], True),
    ):
        try:
            validate_triples(envs, dims, keys, business=business)
        except ValueError as error:
            rejects.append(str(error))
        else:
            raise AssertionError("bad typed tuple accepted")
    cases.append({"case": "invalid-input-rejections", "errors": rejects})
    execute(connection, "ROLLBACK")
    return cases


def concurrency(base: str) -> dict[str, Any]:
    with (
        Pg("ingest_writer", application="capacity_rc_winner") as winner,
        Pg("ingest_writer", application="capacity_rc_loser") as loser,
    ):
        execute(winner, "BEGIN; SET LOCAL statement_timeout='5s'")
        execute(
            winner, "SELECT journal.lock_keys(ARRAY[91003,91001,91002,91001]::bigint[])"
        )
        execute(
            winner,
            f"INSERT INTO journal.dedup_event_key VALUES(md5('rc')::uuid,2,'rc-event',{quoted(base)},md5('rc')::uuid,decode('aa','hex'),1,1,1)",
        )
        execute(loser, "BEGIN; SET LOCAL statement_timeout='5s'")
        with ThreadPoolExecutor(max_workers=1) as executor:
            pending = executor.submit(
                execute,
                loser,
                "SELECT journal.lock_keys(ARRAY[91001,91002,91003]::bigint[])",
            )
            time.sleep(0.1)
            with Pg() as observer:
                blocked = execute(
                    observer,
                    f"SELECT wait_event_type,wait_event FROM pg_stat_activity WHERE pid={loser.pid}",
                )["rows"]
            assert blocked == [["Lock", "advisory"]], blocked
            execute(winner, "SET LOCAL statement_timeout=0; COMMIT")
            lock_result = pending.result(timeout=3)
        with Pg() as observer:
            held_locks = execute(
                observer,
                f"SELECT classid,objid,objsubid,mode,granted FROM pg_locks WHERE pid={loser.pid} AND locktype='advisory' ORDER BY classid,objid",
            )["rows"]
        rows = execute(
            loser,
            "SELECT event_id FROM journal.dedup_event_key WHERE environment_id=md5('rc')::uuid AND event_id='rc-event'",
        )["rows"]
        assert rows == [["rc-event"]]
        execute(loser, "ROLLBACK")
    # Test writes are in the current future leaf; remove only exact synthetic key.
    sql(
        "DELETE FROM journal.dedup_event_key WHERE environment_id=md5('rc')::uuid AND event_id='rc-event'"
    )
    with Pg("ingest_writer") as connection:
        execute(connection, "BEGIN; SET LOCAL statement_timeout='5s'")
        execute(
            connection,
            f"INSERT INTO journal.dedup_event_key VALUES(md5('atomic')::uuid,2,'atomic-event',{quoted(base)},md5('atomic')::uuid,decode('aa','hex'),1,1,1)",
        )
        execute(
            connection,
            f"INSERT INTO journal.bench_event(accepted_at,event_id,payload) VALUES({quoted(base)},'atomic-event',decode('aa','hex'))",
        )
        execute(connection, "ROLLBACK")
    with Pg() as observer:
        counts = execute(
            observer,
            "SELECT (SELECT count(*) FROM journal.dedup_event_key WHERE event_id='atomic-event'),(SELECT count(*) FROM journal.bench_event WHERE event_id='atomic-event')",
        )["rows"]
    assert counts == [["0", "0"]]
    with Pg("ingest_writer") as connection:
        execute(connection, "BEGIN; SET LOCAL statement_timeout='5s'")
        execute(
            connection,
            f"INSERT INTO journal.dedup_event_key VALUES(md5('atomic-commit')::uuid,2,'atomic-commit',{quoted(base)},md5('atomic')::uuid,decode('aa','hex'),1,1,1)",
        )
        execute(
            connection,
            f"INSERT INTO journal.bench_event(accepted_at,event_id,payload) VALUES({quoted(base)},'atomic-commit',decode('aa','hex'))",
        )
        execute(connection, "SET LOCAL statement_timeout=0; COMMIT")
    with Pg() as observer:
        positive = execute(
            observer,
            "SELECT (SELECT count(*) FROM journal.dedup_event_key WHERE event_id='atomic-commit'),(SELECT count(*) FROM journal.bench_event WHERE event_id='atomic-commit')",
        )["rows"]
    assert positive == [["1", "1"]]
    sql(
        "DELETE FROM journal.dedup_event_key WHERE event_id='atomic-commit'; DELETE FROM journal.bench_event WHERE event_id='atomic-commit'"
    )
    return {
        "atomic_commit_counts": positive,
        "native_advisory_locks": held_locks,
        "blocked_before_commit": blocked,
        "lock_result": lock_result,
        "fresh_rc_lookup": rows,
        "atomic_rollback_counts": counts,
        "sorted_hashes": [91001, 91002, 91003],
    }


def run() -> None:
    started = time.monotonic()
    deadline = started + 1800
    base = json.loads((RUN / "seed-manifest.json").read_text())["base_hour"]
    with Pg() as connection:
        connection.sock.settimeout(10)
        prepare(connection)
        cases = equivalence(connection, base)
        plans = []
        for table in ("event", "business"):
            for batch in (1, 10, 100):
                # Spread seed hits across retained history in environment zero.
                if table == "event":
                    keys = execute(
                        connection,
                        f"SELECT event_id FROM journal.dedup_event_key WHERE environment_id=md5('0')::uuid ORDER BY accepted_at LIMIT {batch}",
                    )["rows"]
                    keys = [row[0] for row in keys]
                else:
                    keys = execute(
                        connection,
                        f"SELECT encode(bk_tag,'hex') FROM journal.dedup_business_key WHERE environment_id=md5('0')::uuid ORDER BY accepted_at LIMIT {batch}",
                    )["rows"]
                    keys = [row[0] for row in keys]
                for variant in ("any", "unnest"):
                    if time.monotonic() > deadline:
                        raise RuntimeError("30min diagnostic deadline")
                    statement = vector_sql(
                        table,
                        variant,
                        ["0"] * len(keys),
                        ["purchase" if table == "business" else 2] * len(keys),
                        keys,
                        base,
                    )
                    tick = time.monotonic()
                    plan = execute(
                        connection, "EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) " + statement
                    )["rows"]
                    plans.append(
                        {
                            "table": table,
                            "batch": batch,
                            "variant": variant,
                            "wall_seconds": time.monotonic() - tick,
                            "plan": json.loads(plan[0][0]),
                        }
                    )
                    print(
                        f"plan {table} B{batch} {variant} {time.monotonic() - tick:.3f}s",
                        flush=True,
                    )
    concurrent = concurrency(base)
    revision = os.environ.get("CAPACITY_DIAGNOSTIC_REVISION", "v2")
    path = save("diagnostic-plans-" + revision, plans, raw=True)
    save(
        "diagnostic-summary-" + revision,
        {
            "status": "PASS",
            "elapsed_seconds": time.monotonic() - started,
            "limit_seconds": 1800,
            "equivalence": cases,
            "concurrency": concurrent,
            "full_plans": str(path.relative_to(ROOT)),
            "plans": [
                {
                    "table": p["table"],
                    "batch": p["batch"],
                    "variant": p["variant"],
                    "execution_ms": p["plan"][0]["Execution Time"],
                    "planning_ms": p["plan"][0]["Planning Time"],
                }
                for p in plans
            ],
        },
    )


if __name__ == "__main__":
    run()
