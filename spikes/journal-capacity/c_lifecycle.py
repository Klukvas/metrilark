"""Finite native healthy-service lifecycle proof, with explicit accepted/due time translation."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import secrets
import subprocess
import sys
import threading
import time
from typing import Any, Callable

from c_runtime import (HOUR, MINUTE, OUTPUT, SCHEMA, NamedPg, array, bounds, gate,
                       now, require_writer, save, source, timestamp)
import c_readback as readback
from physical_native import clock_probe, node_clocks
from runtime import execute, wait_sync


def clock() -> dict[str, Any]:
    authority = clock_probe()
    nodes = node_clocks()
    problems = []
    intervals = []
    if authority["status"] != "OBSERVED":
        problems.append("independent external UTC authority unavailable")
    else:
        for node in nodes:
            # Host->authority offset and the entire host request/response bracket.
            lower = authority["offset_interval_us"][0] + node["host_before_us"] - node["node_utc_us"]
            upper = authority["offset_interval_us"][1] + node["host_after_us"] - node["node_utc_us"]
            intervals.append({"node": node["node"], "utc_minus_node_interval_us": [lower, upper]})
            if max(abs(lower), abs(upper)) > 1_000_000:
                problems.append("clock <=1s not established: " + node["node"])
    # Endpoint observations cannot bound clock evolution between observations. No
    # justified host/VM rate/no-hidden-step envelope is available in this harness.
    # Historical attempt2's endpoint-only inner PASS remains immutable evidence;
    # current aggregate acceptance supersedes it and must fail closed.
    problems.append("CLOCK_CONTINUITY_NOT_PROVEN: no justified bound for unsampled host/node clock evolution")
    return {"status": "ADR_REVIEW_REQUIRED", "problems": problems,
            "endpoint_scope": "raw diagnostic intervals, not a continuous error attestation; legacy NTP lacks authenticated source/originate correlation and root-delay proof",
            "authority": authority, "nodes": nodes, "combined_intervals": intervals}


def retired_setup(admin: NamedPg) -> None:
    execute(admin, f"CREATE TABLE {SCHEMA}.writer_generation(id int PRIMARY KEY,generation int); INSERT INTO {SCHEMA}.writer_generation VALUES(1,1)")
    execute(admin, f"CREATE TABLE {SCHEMA}.retired_rows(writer int,kid smallint,accepted_at timestamptz)")
    execute(admin, f"GRANT SELECT,UPDATE ON {SCHEMA}.writer_generation TO ingest_writer; GRANT SELECT,INSERT ON {SCHEMA}.retired_rows TO ingest_writer")


def writer(number: int, ready: threading.Barrier, release: threading.Event,
           admissions: list[dict[str, Any]], admission_lock: threading.Lock,
           physical: dict[str, Any]) -> dict[str, Any]:
    with NamedPg("ingest_writer", application=f"c210-drain-{number:02}") as connection:
        session = require_writer(connection)
        registration = now()
        with admission_lock:
            admissions.append({"writer": number, "registered_us": registration, "pid": connection.pid})
        complete_body = bytes(4096).hex()
        assert len(complete_body) == 8192
        received = now()
        actual_received_utc_ns = time.time_ns()
        received_utc = actual_received_utc_ns // 1000 + physical["translation_us"]
        execute(connection, "BEGIN; SET LOCAL statement_timeout='5s'")
        begin = now()
        environment = "00000000-0000-0000-0000-000000000210"
        event_key = physical["canaries"][0] + f"_{number}".encode()
        business_key = physical["canaries"][1] + f"_{number}".encode()
        other_live_tag = business_key + b"_Y"
        materials = [b"e|" + environment.encode() + b"|2|" + event_key,
                     b"b|" + environment.encode() + b"|purchase|" + business_key,
                     b"b|" + environment.encode() + b"|purchase|" + other_live_tag]
        hashes = sorted({int.from_bytes(hashlib.sha256(value).digest()[:8], "big", signed=True) for value in materials})
        connection.bound("SELECT journal.lock_keys($1::bigint[])", [array(hashes)])
        generation = connection.bound(f"SELECT generation::text FROM {SCHEMA}.writer_generation WHERE id=1 FOR SHARE", [])
        assert generation == [["1"]]
        results = []
        for table in ("event", "business"):
            query = source(table).replace(f"journal.dedup_{table}_key", f"{SCHEMA}.physical_{table}")
            key = physical["canaries"][0 if table == "event" else 1] + f"_{number}".encode()
            results.append(connection.bound(query,
                ["00000000-0000-0000-0000-000000000210", "2" if table == "event" else "purchase",
                 array([key.decode()] if table == "event" else [key, other_live_tag]),
                 *bounds(table, received_utc)]))
            assert len(results[-1]) == 1, ("protected due leaf reader did not hit", table, results[-1])
        last_read = now()
        if physical.get("emit") is not None:
            physical["emit"]("reader_read", {"writer": number, "received_us": received, "begin_us": begin,
                                             "read_end_us": last_read,
                                             "actual_received_utc_ns": actual_received_utc_ns})
        connection.bound(f"INSERT INTO {SCHEMA}.retired_rows VALUES($1::int,1,$2::timestamptz)", [str(number), timestamp(received_utc)])
        identity = connection.bound("SELECT backend_start::text,backend_xid::text,backend_xmin::text FROM pg_stat_activity WHERE pid=pg_backend_pid()", [])
        ready.wait(timeout=4)
        if not release.wait(timeout=4):
            raise TimeoutError("48-writer release missing")
        execute(connection, "SET LOCAL statement_timeout=0; COMMIT")
        committed = now()
    assert registration <= received <= begin <= last_read <= committed
    assert received <= physical["due_monotonic_us"] - MINUTE
    assert begin - received <= 2_000_000 and last_read - begin <= 8_000_000
    assert last_read + 1_000_000 <= physical["due_monotonic_us"]
    return {"writer": number, "pid": connection.pid, "identity": identity, "settings": session,
            "registered_us": registration, "received_after_body_us": received, "received_utc_us": received_utc,
            "actual_received_utc_ns": actual_received_utc_ns,
            "begin_response_us": begin, "last_read_end_us": last_read, "commit_response_us": committed,
            "results": results, "sorted_canonical_advisory_hashes": hashes, "queried_event_key": event_key.decode(), "business_tags_all_live_kids": [business_key.hex(), other_live_tag.hex()]}


def drain(physical: dict[str, Any]) -> dict[str, Any]:
    ready = threading.Barrier(49)
    release = threading.Event()
    admissions: list[dict[str, Any]] = []
    admission_lock = threading.Lock()
    with ThreadPoolExecutor(max_workers=49) as pool, NamedPg(application="c210-retirement") as rotation:
        jobs = [pool.submit(writer, number, ready, release, admissions, admission_lock, physical) for number in range(48)]
        try:
            ready.wait(timeout=6)
            # The admitted finite roster is closed BEFORE rotation/drain begins.
            admission_closed = now()
            rotation_utc = time.time_ns() // 1000 + physical["translation_us"]
            overlap = rotation.bound("SELECT pid::text,backend_start::text,state,backend_xid::text,backend_xmin::text FROM pg_stat_activity WHERE application_name LIKE 'c210-drain-%' ORDER BY pid", [])
            assert len(overlap) == len(admissions) == 48
            cut_future = pool.submit(rotation.bound,
                f"UPDATE {SCHEMA}.writer_generation SET generation=2 WHERE id=1 RETURNING generation::text", [])
            time.sleep(0.1)
            with NamedPg() as observer:
                rotation_wait = observer.bound("SELECT wait_event_type,wait_event FROM pg_stat_activity WHERE pid=$1::int", [str(rotation.pid)])
            assert rotation_wait[0][0] == "Lock"
        finally:
            release.set()
        writers = [job.result(timeout=10) for job in jobs]
        assert cut_future.result(timeout=5) == [["2"]]
        cut = now()
        samples = []
        deadline = now() + 8_000_000
        while True:
            backends = rotation.bound("SELECT pid::text,backend_start::text,state,backend_xid::text,backend_xmin::text FROM pg_stat_activity WHERE application_name LIKE 'c210-drain-%'", [])
            samples.append({"observed_us": now(), "backends": backends})
            if not backends:
                break
            if now() >= deadline:
                raise RuntimeError("backend drain not established")
            time.sleep(0.01)
        before = rotation.bound(f"SELECT count(*)::text,max(accepted_at)::text FROM {SCHEMA}.retired_rows WHERE kid=1", [])
        # Stale admitted generation must be rejected before another old-kid insert.
        with NamedPg("ingest_writer") as stale:
            execute(stale, "BEGIN; SET LOCAL statement_timeout='5s'")
            stale.bound("SELECT journal.lock_keys($1::bigint[])", [array([900219999])])
            generation = stale.bound(f"SELECT generation::text FROM {SCHEMA}.writer_generation WHERE id=1 FOR SHARE", [])
            rejected = generation != [["1"]]
            assert rejected
            execute(stale, "ROLLBACK")
        after = rotation.bound(f"SELECT count(*)::text,max(accepted_at)::text FROM {SCHEMA}.retired_rows WHERE kid=1", [])
        assert before == after and before[0][0] == "48"
        from diagnose_c import microseconds
        from datetime import datetime
        maximum = microseconds(datetime.fromisoformat(before[0][1]))
        assert maximum + 168 * HOUR + 89 * MINUTE < rotation_utc + 168 * HOUR + 240 * MINUTE
    return {"admissions": admissions, "admission_closed_us": admission_closed, "rotation_utc_us": rotation_utc,
            "rotation_lock_wait": rotation_wait, "overlap": overlap, "writers": writers,
            "cut_us": cut, "backend_drain_samples": samples, "inventory_before_after": [before, after],
            "stale_generation_rejected": rejected, "max_old_accepted_utc_us": maximum,
            "retirement_bound_margin_us": rotation_utc + 240 * MINUTE - maximum - 89 * MINUTE,
            "destruction_policy": "not before rotation+7d+4h; no key destruction performed",
            "scope": "all 48 registered fixture admissions; fixed generation validation after sorted lock_keys, SHARE held through COMMIT; closed roster, not production implementation"}


def physical_fixture(admin: NamedPg) -> tuple[list[str], list[bytes], int]:
    # Exact UTC hourly partitions, distinct isolated parents. Both leaves share one due.
    due = (time.time_ns() // 1000 // HOUR - 400) * HOUR + MINUTE
    leaves = []
    canaries = [("C210_" + secrets.token_hex(24)).encode() for _ in range(2)]
    for table, window, canary_value in zip(("event", "business"), (96, 168), canaries, strict=True):
        parent = f"physical_{table}"
        leaf = parent + "_due"
        upper = due - window * HOUR - MINUTE
        lower = upper - HOUR
        execute(admin, f"CREATE TABLE {SCHEMA}.{parent} (LIKE journal.dedup_{table}_key INCLUDING DEFAULTS) PARTITION BY RANGE(accepted_at)")
        dimension = "source_class,event_id" if table == "event" else "name,bk_tag"
        execute(admin, f"CREATE INDEX ON {SCHEMA}.{parent}(environment_id,{dimension})")
        execute(admin, f"CREATE TABLE {SCHEMA}.{leaf} PARTITION OF {SCHEMA}.{parent} FOR VALUES FROM ('{timestamp(lower)}') TO ('{timestamp(upper)}')")
        columns = ("event_id", "fp_tag") if table == "event" else ("name", "bk_tag", "original_event_id")
        for target in (parent, leaf):
            execute(admin, f"ALTER TABLE {SCHEMA}.{target} " + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
            execute(admin, f"ALTER TABLE {SCHEMA}.{target} OWNER TO journal_maint")
        random_bytes = secrets.token_bytes(12000)
        if table == "event":
            for number in range(48):
                admin.bound(f"INSERT INTO {SCHEMA}.{leaf} VALUES($1::uuid,2,$2,$3::timestamptz,$1::uuid,$4::bytea,1,1,1)",
                            ["00000000-0000-0000-0000-000000000210", canary_value.decode() + f"_{number}", timestamp(upper - 1), "\\x" + random_bytes.hex()])
        else:
            for number in range(48):
                admin.bound(f"INSERT INTO {SCHEMA}.{leaf} VALUES($1::uuid,$2,$3::bytea,1,$4::timestamptz,$1::uuid,$5)",
                            ["00000000-0000-0000-0000-000000000210", "purchase", "\\x" + (canary_value + f"_{number}".encode()).hex(), timestamp(upper - 1), random_bytes.hex()])
        execute(admin, f"GRANT SELECT ON {SCHEMA}.{parent} TO worker_reader,ingest_writer")
        leaves.append(leaf)
    return leaves, canaries, due


def budget(state: dict[str, Any], step: str) -> dict[str, Any]:
    current = now()
    state["short_used_us"] = current - state["start_us"] - state.get("detach_wait_us", 0)
    assert state["deadline_us"] == state["start_us"] + 25 * MINUTE
    assert current <= state["deadline_us"] and state["short_used_us"] <= 3 * MINUTE
    terms = {"width": 60, "guard": 1, "dispatch": 1, "round": 25, "standby": 1, "clock_reserve": 1}
    assert sum(terms.values()) == 89 < 90
    return {"step": step, "observed_us": current, "short_used_us": state["short_used_us"],
            "global_deadline_us": state["deadline_us"], "bound_terms_minutes": terms, "bound_minutes": 89}


def interrupted_detach(maint: NamedPg, state: dict[str, Any], leaf: str) -> dict[str, Any]:
    absolute = state["leaf_deadlines_us"][leaf]
    leaf_state = {"round_id": state["round_id"], "round_deadline_us": state["deadline_us"], "round_start_us": state["start_us"],
                  "leaf_deadline_us": absolute, "leaf": leaf}
    path = save("detach-restart-state", leaf_state)
    with NamedPg("worker_reader", application="c210-old-snapshot") as reader:
        execute(reader, "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        execute(reader, f"SELECT count(*) FROM {SCHEMA}.physical_event")
        execute(maint, "SET statement_timeout='11min'; SET transaction_timeout='11min'")
        detach_start = now()
        maint.send(f"ALTER TABLE {SCHEMA}.physical_event DETACH PARTITION {SCHEMA}.{leaf} CONCURRENTLY")
        trace = []
        with NamedPg(application="c210-detach-observer") as observer:
            while True:
                sample = observer.bound("SELECT i.inhdetachpending::text,a.backend_xid::text,a.wait_event_type,a.wait_event FROM pg_inherits i CROSS JOIN pg_stat_activity a WHERE i.inhrelid=$1::regclass AND a.pid=$2::int", [SCHEMA + "." + leaf, str(maint.pid)])
                trace.append({"observed_us": now(), "rows": sample})
                if sample and sample[0][0] == "true" and sample[0][1] is None and sample[0][2] == "Lock":
                    break
                if now() >= min(absolute, state["deadline_us"]):
                    raise TimeoutError("real pending-detach phase2 not observed")
                time.sleep(0.01)
            terminated = observer.bound("SELECT pg_terminate_backend($1::int)::text", [str(maint.pid)])
            assert terminated == [["true"]]
            detach_response = maint.receive()
            detach_end = now()
            assert detach_response.get("eof") or detach_response["errors"]
            # Backend-drain polling after the command ended is short work.
            while observer.bound("SELECT pid::text FROM pg_stat_activity WHERE pid=$1::int", [str(maint.pid)]):
                if now() >= absolute:
                    raise TimeoutError("interrupted maint backend did not drain")
                time.sleep(0.01)
        state["detach_wait_us"] += detach_end - detach_start
        execute(reader, "COMMIT")
    restored = json.loads(path.read_text())
    assert restored == leaf_state
    tick = now()
    with subprocess.Popen([sys.executable, "-B", str(OUTPUT.parents[1] / "c_finalize.py"), str(path)],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as restarted:
        assert restarted.stdout is not None and restarted.stdin is not None
        acquired = json.loads(restarted.stdout.readline())
        with NamedPg(application="c210-restart-competitor") as competitor:
            competitor_lock = competitor.bound("SELECT pg_try_advisory_lock(210,210)::text", [])
        assert competitor_lock == [["false"]]
        restarted.stdin.write("FINALIZE\n")
        restarted.stdin.flush()
        final = json.loads(restarted.stdout.readline())
        restarted.stdin.close()
        restarted.wait(timeout=10)
        assert restarted.stderr is not None
        errors = restarted.stderr.read()
        assert restarted.returncode == 0, errors
    state["short_used_us"] += now() - tick
    return {"persisted_state": restored, "phase2_trace": trace, "terminated_owned_backend": terminated,
            "detach_start_us": detach_start, "detach_end_us": detach_end, "detach_response": detach_response,
            "detach_wait_us": detach_end - detach_start,
            "fresh_process_pid": restarted.pid, "fresh_process_lock": acquired,
            "competitor_lock_refused": competitor_lock, "finalize_result": final,
            "ended_us": now(), "remaining_original_leaf_us": absolute - now()}



class Scheduler:
    """Two due cleanup jobs take precedence over bounded forward jobs under one lock."""
    def __init__(self, leaves: list[str]) -> None:
        self.jobs = tuple(("cleanup", leaf) for leaf in leaves) + (("forward", "event"), ("forward", "business"))
        self.completed: tuple[tuple[str, str], ...] = ()
        self.trace: list[dict[str, Any]] = []

    def next_forward(self) -> str | None:
        pending = tuple(job for job in self.jobs if job not in self.completed)
        allowed = not any(kind == "cleanup" for kind, _ in pending)
        self.trace.append({"observed_us": now(), "pending": pending, "forward_allowed": allowed})
        return next((name for kind, name in pending if kind == "forward"), None) if allowed else None

    def finish(self, kind: str, name: str) -> None:
        assert (kind, name) in self.jobs and (kind, name) not in self.completed
        self.completed = self.completed + ((kind, name),)


def precreate_forward(admin: NamedPg, logical_now: int) -> None:
    current_hour = logical_now // HOUR * HOUR
    for table in ("event", "business"):
        parent = f"physical_{table}"
        columns = ("event_id", "fp_tag") if table == "event" else ("name", "bk_tag", "original_event_id")
        for hour in range(48):
            edge = current_hour + hour * HOUR
            leaf = f"{parent}_ahead_{hour}"
            execute(admin, f"CREATE TABLE {SCHEMA}.{leaf} (LIKE {SCHEMA}.{parent} INCLUDING DEFAULTS)")
            execute(admin, f"ALTER TABLE {SCHEMA}.{leaf} " + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
            execute(admin, f"ALTER TABLE {SCHEMA}.{parent} ATTACH PARTITION {SCHEMA}.{leaf} FOR VALUES FROM ('{timestamp(edge)}') TO ('{timestamp(edge + HOUR)}')")


def forward(admin: NamedPg, state: dict[str, Any] | None, scheduler: Scheduler,
            translation: int) -> dict[str, Any]:
    observations = []
    while (table := scheduler.next_forward()) is not None:
        parent = f"physical_{table}"
        rows = admin.bound("SELECT split_part(pg_get_expr(c.relpartbound,c.oid),chr(39),2),split_part(pg_get_expr(c.relpartbound,c.oid),chr(39),4) FROM pg_inherits i JOIN pg_class c ON c.oid=i.inhrelid WHERE i.inhparent=$1::regclass", [SCHEMA + "." + parent])
        from diagnose_c import microseconds
        from datetime import datetime
        intervals = sorted((microseconds(datetime.fromisoformat(row[0])), microseconds(datetime.fromisoformat(row[1]))) for row in rows)
        current = time.time_ns() // 1000 + translation
        future = [(lower, upper) for lower, upper in intervals if upper > current]
        assert future and future[0][0] <= current
        assert all(left[1] == right[0] and left[1] - left[0] == HOUR for left, right in zip(future, future[1:]))
        edge = future[-1][1]
        coverage = edge - current
        alert = coverage < 48 * HOUR
        assert alert
        tick = now()
        created = []
        columns = ("event_id", "fp_tag") if table == "event" else ("name", "bk_tag", "original_event_id")
        for ordinal in range(25):
            if state is not None:
                budget(state, "forward-before-next-hour")
            lower = edge + ordinal * HOUR
            leaf = parent + f"_forward_{ordinal}"
            execute(admin, f"CREATE TABLE {SCHEMA}.{leaf} (LIKE {SCHEMA}.{parent} INCLUDING DEFAULTS)")
            execute(admin, f"ALTER TABLE {SCHEMA}.{leaf} " + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns))
            execute(admin, f"ALTER TABLE {SCHEMA}.{parent} ATTACH PARTITION {SCHEMA}.{leaf} FOR VALUES FROM ('{timestamp(lower)}') TO ('{timestamp(lower + HOUR)}')")
            created.append(leaf)
        after_edge = edge + len(created) * HOUR
        after_coverage = after_edge - (time.time_ns() // 1000 + translation)
        assert after_coverage >= 72 * HOUR
        scheduler.finish("forward", table)
        observations.append({"table": table, "catalog_intervals": intervals, "translated_now_us": current,
                             "actual_catalog_edge_us": edge, "coverage_us": coverage,
                             "less_than_48h_alert": alert, "created_leaves": created, "after_edge_us": after_edge, "after_coverage_us": after_coverage,
                             "actual_forward_us": now() - tick, "budget": budget(state, "bounded-forward-attach") if state is not None else "outside protected due..standby window"})
    return {"reserved_cleanup_slots": 2, "scheduler_trace": scheduler.trace, "observations": observations,
            "clock_model": "same translated UTC clock as due/readers/retirement; real catalog <48h alert; queued bounded standaloneCREATE/ATTACH restores >=72h after standby readback"}


def run(*, resume_prepared: bool = False, continuous_clock: bool = False,
        emit: Callable[[str, dict[str, Any]], None] | None = None,
        log_gate: Callable[[str, bool], dict[str, Any]] | None = None) -> dict[str, Any]:
    def mark(kind: str, data: dict[str, Any]) -> None:
        if emit is not None:
            emit(kind, data)

    def step(name: str, started: int, ok: bool = True, **details: Any) -> dict[str, Any]:
        value = {"name": name, "start_us": started, "end_us": now(), "ok": ok, **details}
        mark("step", value)
        return value

    preflight_started = now()
    mark("lifecycle_start", {"continuous_clock": continuous_clock})
    ci = gate("C-physical-clock-and-drain")
    initial_clock = {"status": "PENDING_CONTINUOUS_CLASSIFICATION"} if continuous_clock else clock()
    if not continuous_clock and initial_clock["status"] != "PASS":
        result = {"status": "ADR_REVIEW_REQUIRED", "timed_load_allowed": False,
                  "failures": initial_clock["problems"], "clock_before": initial_clock, "ci": ci}
        save("physical-preflight-refusal-" + str(now()), result)
        return result
    if not resume_prepared:
        with NamedPg(application="c210-physical-setup") as admin:
            execute(admin, f"GRANT USAGE ON SCHEMA {SCHEMA} TO worker_reader")
            retired_setup(admin)
            readback.install(admin)
        acl = readback.permissions()
    else:
        acl = readback.permissions()
    ci += gate("C-physical-inventory-controls")
    with NamedPg(application="c210-physical-fixture") as admin:
        if resume_prepared:
            leaves = ["physical_event_due", "physical_business_due"]
            values = admin.bound(f"SELECT DISTINCT regexp_replace(event_id,'_[0-9]+$','') FROM {SCHEMA}.physical_event_due", [])
            tags = admin.bound(f"SELECT DISTINCT regexp_replace(convert_from(bk_tag,'UTF8'),'_[0-9]+$','') FROM {SCHEMA}.physical_business_due", [])
            canaries = [values[0][0].encode(), tags[0][0].encode()]
            edge = admin.bound("SELECT split_part(pg_get_expr(relpartbound,oid),chr(39),4) FROM pg_class WHERE oid=$1::regclass", [SCHEMA + ".physical_event_due"])[0][0]
            from diagnose_c import microseconds
            from datetime import datetime
            due_utc = microseconds(datetime.fromisoformat(edge)) + 96 * HOUR + MINUTE
            assert admin.bound(f"SELECT count(*)::text FROM {SCHEMA}.retired_rows", []) == [["0"]]
        else:
            leaves, canaries, due_utc = physical_fixture(admin)
            precreate_forward(admin, due_utc)
        mark("expected_canaries", {"canaries": [value.decode("ascii") for value in canaries], "recorded_us": now()})
        setup_fence = admin.scalar("SELECT pg_current_wal_flush_lsn()::text")
        with NamedPg(port=27433) as standby:
            replay_deadline = now() + MINUTE
            while standby.bound("SELECT (pg_last_wal_replay_lsn()>=$1::pg_lsn)::text", [str(setup_fence)]) != [["true"]]:
                assert now() < replay_deadline
                time.sleep(0.01)
        objects = readback.inventory(admin, leaves)
        pre_catalog = readback.catalog(admin, objects)
    wait_sync()
    pre_native = {node: readback.native(node, [row["path"] for row in objects],
                                        kinds={row["path"]: row["kind"] for row in objects}) for node in ("primary", "standby")}
    pre_sql = {node: readback.sql_witness(27432 if node == "primary" else 27433) for node in ("primary", "standby")}
    pre_canary = [readback.canary(node, canaries) for node in ("primary", "standby")]
    preparation_started = now()
    preparation_trace = []
    with NamedPg() as observer:
        checkpoint_before = observer.bound("SELECT row_to_json(c)::text FROM pg_stat_checkpointer c", [])
    while not all(any(item["paths"] for item in node["results"] if not item["wal"] and item["canary"] == value.decode()) for node in pre_canary for value in canaries):
        preparation_trace.append({"observed_us": now(), "canary": pre_canary})
        save("canary-preparation/" + str(now()), preparation_trace[-1])
        if now() - preparation_started > 20 * MINUTE:
            raise RuntimeError("STOP ADR_REVIEW_REQUIRED: natural preparation never materialized canary; no due clock or DROP started")
        print("WIP | role=DEVELOPER | phase=verify | action=preparation only: waiting natural data-file materialization, due clock not started", flush=True)
        time.sleep(30)
        ci += gate("C-canary-preparation-readback")
        pre_canary = [readback.canary(node, canaries) for node in ("primary", "standby")]
    with NamedPg() as observer:
        checkpoint_after = observer.bound("SELECT row_to_json(c)::text FROM pg_stat_checkpointer c", [])
    preparation = {"started_us": preparation_started, "ended_us": now(), "checkpoint_before": checkpoint_before,
                   "checkpoint_after": checkpoint_after, "trace": preparation_trace,
                   "scope": "before due anchor and all readers/round; no CHECKPOINT, privilege or timeout change; never used for completion"}
    save("physical-preconditions", {"inventory": objects, "catalog": pre_catalog, "canary": pre_canary, "preparation": preparation})
    live_control = readback.classify(objects, pre_native["primary"], pre_sql["primary"], pre_catalog["gone"], standby=False)
    empty_control = readback.classify([], [], {"rows": []}, True, standby=False)
    assert live_control["status"] == empty_control["status"] == "FAIL"
    ci += gate("C-physical-due-round")
    # The real scheduler starts now; only accepted/due timestamps are translated.
    due_monotonic = now() + 75_000_000
    anchor_utc = time.time_ns() // 1000
    translation = due_utc - (anchor_utc + 75_000_000)
    scheduler = Scheduler(leaves)
    assert scheduler.next_forward() is None
    physical_context = {"translation_us": translation, "due_monotonic_us": due_monotonic, "canaries": canaries, "emit": emit}
    mark("due_anchor", {"due_us": due_monotonic})
    step("preflight", preflight_started)
    retired = drain(physical_context)
    mark("readers", retired)
    with NamedPg("journal_maint", application="c210-old-round") as previous, NamedPg("journal_maint", application="c210-due-cleanup") as maint:
        execute(previous, "SELECT pg_advisory_lock(210,210)")
        reported = now()
        while now() < due_monotonic:
            if now() - reported >= 30_000_000:
                print("WIP | role=DEVELOPER | phase=verify | action=real 60-second last-READ guard", flush=True)
                reported = now()
            time.sleep(0.05)
        with ThreadPoolExecutor(max_workers=1) as pool:
            maint.send("SELECT pg_advisory_lock(210,210)")
            time.sleep(0.15)
            execute(previous, "SELECT pg_advisory_unlock(210,210)")
            acquired = maint.receive()
            assert not acquired["errors"]
        start = now()
        assert start - due_monotonic <= MINUTE
        state: dict[str, Any] = {"round_id": "C210-native-round", "start_us": start, "deadline_us": start + 25 * MINUTE, "short_used_us": 0, "detach_wait_us": 0, "leaf_deadlines_us": {leaves[0]: start + 11 * MINUTE, leaves[1]: start + 22 * MINUTE}}
        mark("round_start", {"start_us": start, "deadline_us": state["deadline_us"],
                             "leaf_deadlines_us": list(state["leaf_deadlines_us"].values())})
        save("round-state", state)
        drain_started = now()
        final_drain = maint.bound("SELECT pid::text FROM pg_stat_activity WHERE application_name LIKE 'c210-drain-%'", [])
        drained_us = now()
        step("reader_drain", drain_started, not final_drain, backends=final_drain)
        if final_drain:
            raise RuntimeError("privacy incident/CLOSED: final readers not drained")
        trace = [budget(state, "dispatch")]
        mark("detach_start", {"leaf": leaves[0], "start_us": now()})
        interrupted = interrupted_detach(maint, state, leaves[0])
        mark("detach", {"leaf": leaves[0], "start_us": interrupted["detach_start_us"],
                        "end_us": interrupted["detach_end_us"], "wait_us": interrupted["detach_wait_us"],
                        "completed_us": interrupted["ended_us"]})
        # Previous maint backend was actually terminated, releasing its advisory lock.
        with NamedPg("journal_maint", application="c210-round-resumed") as resumed:
            execute(resumed, "SELECT pg_advisory_lock(210,210)")
            execute(resumed, "SET statement_timeout='11min'; SET transaction_timeout='11min'")
            leaf2_start = now()
            execute(resumed, f"ALTER TABLE {SCHEMA}.physical_business DETACH PARTITION {SCHEMA}.{leaves[1]} CONCURRENTLY")
            leaf2_end = now()
            leaf2_wait = leaf2_end - leaf2_start
            mark("detach", {"leaf": leaves[1], "start_us": leaf2_start, "end_us": leaf2_end,
                            "wait_us": leaf2_wait, "completed_us": leaf2_end})
            assert leaf2_wait <= 11 * MINUTE and now() <= state["leaf_deadlines_us"][leaves[1]]
            state["detach_wait_us"] += leaf2_wait
            execute(resumed, "SET statement_timeout='5s'; SET transaction_timeout='5s'")
            inventory_started = now()
            # The draft is never a completion witness. Re-read every identity,
            # fork and segment after both DETACHs, with the same persisted SQL set.
            draft_objects = objects
            try:
                with NamedPg(application="c210-final-inventory") as inventory_admin:
                    objects = readback.inventory(inventory_admin, leaves)
                inventory_ok = readback.same_inventory(draft_objects, objects)
            except (AssertionError, ValueError):
                step("final_inventory", inventory_started, False)
                raise RuntimeError("privacy incident/CLOSED: incomplete or empty final inventory")
            inventory_us = now()
            step("final_inventory", inventory_started, inventory_ok, objects=objects, draft=draft_objects)
            if not inventory_ok:
                raise RuntimeError("privacy incident/CLOSED: draft/final inventory mismatch")
            tick = now()
            detached_native = readback.native("primary", [row["path"] for row in objects],
                                             kinds={row["path"]: row["kind"] for row in objects})
            detached_sql = readback.sql_witness()
            detached_catalog = readback.catalog(resumed, objects)
            detach_control = readback.classify(objects, detached_native, detached_sql, detached_catalog["gone"], standby=False)
            assert detach_control["status"] == "FAIL"
            state["short_used_us"] += now() - tick
            trace.append(budget(state, "detached-no-drop-negative-control"))
            drop_started = now()
            mark("drop_start", {"start_us": drop_started})
            for leaf in leaves:
                tick = now()
                dropped = execute(resumed, f"DROP TABLE {SCHEMA}.{leaf}")
                assert not dropped["notices"], dropped
                trace.append({"drop_response": dropped, "leaf": leaf})
                state["short_used_us"] += now() - tick
                scheduler.finish("cleanup", leaf)
                mark("drop_commit", {"leaf": leaf, "committed_us": now()})
                trace.append(budget(state, "committed-drop-" + leaf))
            tick = now()
            fence = resumed.scalar("SELECT pg_current_wal_flush_lsn()::text")
            if log_gate is not None:
                log_started = now()
                primary_log = log_gate("primary", False)
                step("primary_log", log_started, primary_log["ok"], evidence=primary_log)
            else:
                primary_log = {"ok": not continuous_clock}
            primary_catalog = readback.catalog(resumed, objects)
            primary_native = readback.native("primary", [row["path"] for row in objects],
                                             kinds={row["path"]: row["kind"] for row in objects})
            primary_sql = readback.sql_witness()
            primary = readback.classify(objects, primary_native, primary_sql, primary_catalog["gone"], standby=False)
            state["short_used_us"] += now() - tick
            round_end = now()
            mark("round_end", {"end_us": round_end, "primary": primary,
                               "catalog": primary_catalog, "native": primary_native, "sql": primary_sql})
            trace.append(budget(state, "primary-readback"))
            execute(resumed, "SELECT pg_advisory_unlock(210,210)")
    assert round_end - start <= 25 * MINUTE
    with NamedPg(port=27433, application="c210-replay-readback") as standby:
        while True:
            replay = standby.bound("SELECT pg_last_wal_replay_lsn()::text,(pg_last_wal_replay_lsn()>=$1::pg_lsn)::text", [str(fence)])
            if replay[0][1] == "true":
                break
            if now() - round_end > MINUTE:
                raise TimeoutError("standby replay exceeds1min")
            time.sleep(0.01)
        mark("standby_replay", {"replay": replay, "fence_lsn": str(fence), "observed_us": now()})
        if log_gate is not None:
            log_started = now()
            standby_log = log_gate("standby", True)
            step("standby_log", log_started, standby_log["ok"], replay_ge_commit=True, evidence=standby_log)
        else:
            standby_log = {"ok": not continuous_clock}
        standby_catalog = readback.catalog(standby, objects)
    standby_native = readback.native("standby", [row["path"] for row in objects],
                                     kinds={row["path"]: row["kind"] for row in objects})
    standby_sql = readback.sql_witness(27433)
    standby_result = readback.classify(objects, standby_native, standby_sql, standby_catalog["gone"], standby=True)
    standby_end = now()
    standby_readback_utc_ns = time.time_ns()
    mark("standby_end", {"end_us": standby_end, "actual_readback_utc_ns": standby_readback_utc_ns,
                         "standby": standby_result, "catalog": standby_catalog, "native": standby_native, "sql": standby_sql})
    assert standby_end - round_end <= MINUTE
    canary_started = now()
    mark("canary_start", {"start_us": canary_started})
    post_canary = [readback.canary(node, canaries) for node in ("primary", "standby")]
    canary_found = any(item["paths"] for node in post_canary for item in node["results"] if not item["wal"])
    step("post_drop_canary_scans", canary_started, not canary_found, results=post_canary)
    # Forward DDL runs only after all standby readback and canary checks.
    forward_started = now()
    if (not canary_found and primary["status"] == standby_result["status"] == "PASS"
            and primary_log["ok"] and standby_log["ok"]):
        with NamedPg(application="c210-forward") as admin:
            forward_work = forward(admin, None, scheduler, translation)
        step("forward_create_attach", forward_started)
    else:
        forward_work = {"status": "NOT_RUN", "reason": "privacy incident/CLOSED"}
    post_clock = {"status": "PENDING_CONTINUOUS_CLASSIFICATION"} if continuous_clock else clock()
    failures = []
    if not primary_log["ok"] or not standby_log["ok"]:
        failures.append("privacy incident/CLOSED: truncate/remove server log gate")
    if primary["status"] != "PASS" or standby_result["status"] != "PASS":
        failures += primary["reasons"] + standby_result["reasons"]
    if canary_found:
        failures.append("privacy incident/CLOSED: post-DROP canary remains outside WAL")
    if not continuous_clock and post_clock["status"] != "PASS":
        failures += post_clock["problems"]
    telemetry_started = now()
    with NamedPg() as admin:
        checkpoint = admin.bound("SELECT row_to_json(c)::text,current_setting('checkpoint_timeout') FROM pg_stat_checkpointer c", [])
    step("checkpoint_telemetry", telemetry_started, reading_only=True)
    result = {"status": "FAIL" if failures else "INCOMPLETE" if continuous_clock else "PASS",
              "timed_load_allowed": False if continuous_clock else not failures,
              "failures": failures, "ci": ci, "clock_before": initial_clock, "clock_after": post_clock,
              "retired_kid_and_readers": retired, "inventory_security": acl, "relation_inventory": objects,
              "preparation": preparation, "pre_catalog": pre_catalog, "pre_native": pre_native, "pre_sql": pre_sql,
              "negative_controls": {"live": live_control, "detached_no_drop": detach_control, "empty": empty_control},
              "canary_before": pre_canary, "canary_after": post_canary,
              "scheduler": {"both_due_utc_us": due_utc, "due_monotonic_us": due_monotonic,
                            "actual_anchor_utc_us": anchor_utc, "accepted_due_translation_us": translation,
                            "both_dispatch_us": start, "dispatch_delay_us": start - due_monotonic,
                            "real_old_round_wait": True, "model": "only accepted/due time translated; DDL, locks, replay, dispatch and readers real"},
              "round": {"persisted": state, "trace": trace, "round_end_us": round_end,
                        "elapsed_us": round_end - start, "interrupted_detach": interrupted,
                        "business_detach_start_us": leaf2_start, "business_detach_end_us": leaf2_end,
                        "drain_us": drained_us, "inventory_us": inventory_us, "drop_us": drop_started,
                        "forward": forward_work},
              "primary": {"catalog": primary_catalog, "native": primary_native, "sql": primary_sql, "decision": primary},
              "standby": {"catalog": standby_catalog, "native": standby_native, "sql": standby_sql,
                          "replay": replay, "fence_lsn": fence, "confirmed_us": standby_end,
                          "actual_readback_utc_ns": standby_readback_utc_ns,
                          "after_round_us": standby_end - round_end, "decision": standby_result},
              "actual_combined_bound_minutes": 60 + 1 + (start - due_monotonic + round_end - start + standby_end - round_end) / MINUTE + 1,
              "natural_checkpoint_informational": checkpoint,
              "privacy_scope": "physical freeing of relation bytes only; WAL tail reported, no CHECKPOINT issued, no timeout change, no secure wipe or unreachable-media claim"}
    mark("native_result", result)
    save("physical-summary", result)
    return result
