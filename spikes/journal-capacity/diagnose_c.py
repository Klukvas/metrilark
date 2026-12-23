"""Read-only 2-13 differential EXPLAIN harness; never selects a candidate C.

Run: python3 -B spikes/journal-capacity/diagnose_c.py
The saved project is started with compose start and always stopped, never removed.
"""

from __future__ import annotations

import argparse
from collections import Counter
from collections.abc import Callable
from datetime import datetime, timedelta, timezone
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
import socket
import statistics
import struct
import subprocess
import threading
import time
from typing import Any
from uuid import UUID

from runtime import ROOT, execute
from sql_pair import validate_triples
from wire import Pg

OUTPUT = ROOT / "results" / "2-13-diagnostic"
COMPOSE = ["docker", "compose", "-p", "metrilark-spike-journal-210",
           "-f", str(ROOT / "compose.yml")]
VARIANTS = ("any", "unnest", "any_tsparam", "unnest_tsparam")
NOJIT_VARIANTS = ("any_tsparam_nojit", "unnest_tsparam_nojit")
EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
EXPLAIN = "EXPLAIN (ANALYZE, BUFFERS, SETTINGS, FORMAT JSON) "


def utc() -> str:
    return datetime.now(timezone.utc).isoformat()


def command(arguments: list[str], timeout: float = 30) -> str:
    return subprocess.run(arguments, check=True, text=True, capture_output=True,
                          timeout=timeout).stdout


def save(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x") as target:
        json.dump(value, target, separators=(",", ":"))
        target.write("\n")


def microseconds(value: datetime) -> int:
    delta = value - EPOCH
    return (delta.days * 86400 + delta.seconds) * 1_000_000 + delta.microseconds


def timestamp(value: int) -> str:
    return (EPOCH + timedelta(microseconds=value)).isoformat()


def array(values: list[Any]) -> str:
    def item(value: Any) -> str:
        text = "\\x" + value.hex() if isinstance(value, bytes) else str(value)
        return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'
    return "{" + ",".join(item(value) for value in values) + "}"


class Budget:
    """Monotonic active budget; only the explicit CI quiet wait is excluded."""

    def __init__(self, started: float | None = None,
                 clock: Callable[[], float] = time.monotonic, *, limit: int = 1800) -> None:
        self.clock = clock
        self.started = clock() if started is None else started
        self.waited = 0.0
        self.limit = limit

    def remaining(self, *, cleanup: bool = False) -> float:
        # SQL/startup stop at 28min; reserve covers stop60s, transport and finalization.
        reserve = 5 if cleanup else 120
        remaining = self.limit - (self.clock() - self.started - self.waited) - reserve
        if remaining <= 0:
            raise TimeoutError("active diagnostic budget exhausted; cleanup reserve")
        return remaining

    def stop_timeout(self) -> float:
        return min(60.0, self.remaining(cleanup=True))

    def wait(self, label: str, evidence: list[dict[str, Any]]) -> float:
        started = time.monotonic()
        try:
            return quiet(label, evidence)
        finally:
            self.waited += time.monotonic() - started


class BoundPg(Pg):
    """Use real extended-protocol text Bind, without SQL literal interpolation."""

    def __init__(self, user: str = "postgres", port: int = 27432,
                 application: str = "journal_213", *, budget: Budget | None = None,
                 deadline: float | None = None) -> None:
        self.budget = budget
        self.deadline = deadline
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=self.io_timeout())
        try:
            self.sock.settimeout(self.io_timeout())
            body = struct.pack("!I", 196608) + (
                f"user\0{user}\0database\0journal\0application_name\0{application}\0\0"
            ).encode()
            self.sock.sendall(struct.pack("!I", len(body) + 4) + body)
            self.pid = 0
            while True:
                tag, payload = self.message()
                if tag == "K":
                    self.pid = struct.unpack("!II", payload)[0]
                if tag == "E":
                    raise RuntimeError(self.fields(payload))
                if tag == "Z":
                    break
        except BaseException:
            self.sock.close()
            raise

    def io_timeout(self) -> float:
        seconds = min(20.0, self.budget.remaining()) if self.budget else 20.0
        deadline = getattr(self, "deadline", None)
        if deadline is not None:
            seconds = min(seconds, deadline - time.monotonic())
        if seconds <= 0:
            raise TimeoutError("PostgreSQL readiness deadline exhausted")
        return seconds

    def guard(self) -> None:
        if self.budget is not None:
            seconds = self.io_timeout()
            self.sock.settimeout(seconds)
            self.raw_bound("SELECT set_config('statement_timeout',$1::text,false)",
                           [str(max(1, int(seconds * 1000)))])
            # Configuring the server consumed active time; never reuse its stale timeout.
            self.sock.settimeout(self.io_timeout())

    def read(self, count: int) -> bytes:
        if self.budget is None:
            return super().read(count)
        chunks = bytearray()
        while len(chunks) < count:
            self.sock.settimeout(self.io_timeout())
            chunk = self.sock.recv(count - len(chunks))
            if not chunk:
                raise EOFError("PostgreSQL closed connection")
            chunks.extend(chunk)
        return bytes(chunks)

    def query(self, statement: str) -> dict[str, Any]:
        self.guard()
        return super().query(statement)

    def bound(self, statement: str, parameters: list[str]) -> list[list[str]]:
        self.guard()
        return self.raw_bound(statement, parameters)

    def raw_bound(self, statement: str, parameters: list[str]) -> list[list[str]]:
        def frame(tag: bytes, body: bytes) -> bytes:
            return tag + struct.pack("!I", len(body) + 4) + body
        parsed = b"\0" + statement.encode() + b"\0" + struct.pack("!H", 0)
        encoded = [value.encode() for value in parameters]
        bound = (b"\0\0" + struct.pack("!HH", 0, len(encoded))
                 + b"".join(struct.pack("!I", len(value)) + value for value in encoded)
                 + struct.pack("!H", 0))
        self.sock.sendall(frame(b"P", parsed) + frame(b"B", bound)
                          + frame(b"D", b"P\0") + frame(b"E", b"\0\0\0\0\0")
                          + frame(b"S", b""))
        result = self.receive()
        if result.get("errors") or result.get("eof"):
            raise RuntimeError(result)
        return result["rows"]


def query_source(table: str, variant: str) -> str:
    variant = variant.removesuffix("_nojit")
    shape = variant.split("_")[0]
    source = (ROOT / "sql" / f"{table}_{shape}.sql").read_text().strip()
    if "tsparam" not in variant:
        return source
    parameter = 3 if shape == "any" else 4
    lower = source.index(">=(timestamptz")
    upper = source.index("AND ", lower)
    # Only the two bounds change; identity/JOIN/DISTINCT remain the original SQL.
    return (source[:lower] + f">=${parameter}::timestamptz\n"
            + source[upper:source.index("<(timestamptz", upper)]
            + f"<${parameter + 1}::timestamptz")


def bounds(table: str, received_us: int) -> list[str]:
    window_us = (96 if table == "event" else 168) * 3600 * 1_000_000
    return [timestamp(received_us - window_us),
            timestamp(received_us + 3600 * 1_000_000)]


def calls(table: str, variant: str, inputs: list[dict[str, Any]],
          received_us: int) -> list[list[str]]:
    tail = bounds(table, received_us) if "tsparam" in variant else [str(received_us)]
    if variant.startswith("any"):
        environments = sorted({row["environment"] for row in inputs})
        return [[environment, array([row["key"] for row in inputs
                                     if row["environment"] == environment]), *tail]
                for environment in environments]
    environments = [str(UUID(hashlib.md5(row["environment"].encode()).hexdigest()))
                    for row in inputs]
    dimensions = ["purchase" if table == "business" else 2 for _ in inputs]
    keys = [row["key"] for row in inputs]
    validate_triples(environments, dimensions, keys, business=table == "business")
    return [list(map(array, (environments, dimensions, keys))) + tail]


def seed_inputs(table: str, batch: int) -> list[dict[str, Any]]:
    # All-hit diagnostic, B lookup tuples; four environments, history-wide slots.
    slots = 34560 if table == "event" else 6048
    result = []
    for index in range(batch):
        environment = index % 4
        slot = (index * 7919 + 17) % slots
        ordinal = slot * 400 + environment
        kid = index % 2 + 1
        prefix = (f"event_{ordinal}" if table == "event"
                  else f"business_{ordinal}_{kid}")
        digest = hashlib.md5(prefix.encode()).hexdigest()
        result.append({"environment": str(environment), "ordinal": ordinal,
                       "kid": kid if table == "business" else None,
                       "key": bytes.fromhex(digest) if table == "business" else digest})
    return result


def serial_inputs(inputs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [{**row, "key": row["key"].hex() if isinstance(row["key"], bytes)
             else row["key"]} for row in inputs]


def ci_sample(label: str) -> dict[str, Any]:
    names = command(["docker", "ps", "--format", "{{.Names}}"])
    active = [name for name in names.splitlines() if name.startswith("metrilark-ci")]
    return {"utc": utc(), "label": label, "ci_count": len(active), "ci_names": active}


def quiet(label: str, evidence: list[dict[str, Any]]) -> float:
    started = time.monotonic()
    deadline = started + 90 * 60
    while True:
        sample = ci_sample(label)
        evidence.append(sample)
        if not sample["ci_count"]:
            return time.monotonic() - started
        if time.monotonic() >= deadline:
            raise TimeoutError("CI did not become quiet within 90 minutes")
        print(f"WIP | role=DEVELOPER | phase=verify | action=quiet wait {sample['utc']} "
              f"ci={sample['ci_count']}", flush=True)
        time.sleep(30)


def monitor(stop: threading.Event, samples: list[dict[str, Any]],
            failures: list[str]) -> None:
    while not stop.wait(2):
        try:
            sample = ci_sample("during-measurements")
            samples.append(sample)
            if sample["ci_count"]:
                failures.append("foreign CI became active during measurement")
        except Exception as error:
            failures.append(str(error))


def walk(node: dict[str, Any]) -> list[dict[str, Any]]:
    return [node] + [child for plan in node.get("Plans", []) for child in walk(plan)]


def extract(plan: dict[str, Any], total_leaves: int) -> dict[str, Any]:
    nodes = walk(plan["Plan"])
    leaves = [node for node in nodes if node.get("Relation Name", "").startswith("dedup_")]
    removed = sum(node.get("Subplans Removed", 0) for node in nodes)
    return {
        "planning_ms": plan["Planning Time"], "execution_ms": plan["Execution Time"],
        "total_ms": plan["Planning Time"] + plan["Execution Time"],
        "joins": [{key: node[key] for key in ("Node Type", "Join Type", "Plan Rows",
                   "Actual Rows", "Actual Loops") if key in node}
                  for node in nodes if "Join Type" in node],
        "append": [{key: node[key] for key in ("Node Type", "Plan Rows", "Actual Rows",
                    "Actual Loops", "Subplans Removed") if key in node}
                   | {"visible_children": len(node.get("Plans", []))}
                   for node in nodes if "Append" in node["Node Type"]],
        "represented_leaves": len(leaves), "startup_subplans_removed": removed,
        "plan_time_pruned": total_leaves - len(leaves) - removed,
        "never_executed_leaves": sum(node.get("Actual Loops", 0) == 0 for node in leaves),
        "leaf_loop_sum": sum(node.get("Actual Loops", 0) for node in leaves),
        "shared_hit": plan["Plan"].get("Shared Hit Blocks", 0),
        "shared_read": plan["Plan"].get("Shared Read Blocks", 0),
        "planning_shared_hit": plan.get("Planning", {}).get("Shared Hit Blocks", 0),
        "planning_shared_read": plan.get("Planning", {}).get("Shared Read Blocks", 0),
    }


def percentile(values: list[float]) -> float:
    return sorted(values)[math.ceil(len(values) * 0.95) - 1]


def validate_saved_runtime(existing: list[dict[str, Any]]) -> None:
    if len(existing) != 3 or any(item["State"]["Running"] for item in existing):
        raise RuntimeError("expected three stopped saved containers; no start/stop attempted")
    if any(item["Config"]["Labels"].get("com.docker.compose.project")
           != "metrilark-spike-journal-210" for item in existing):
        raise RuntimeError("foreign container; no start/stop attempted")
    baseline = json.loads((OUTPUT / "environment-before.json").read_text())["containers"]
    previous = {item["name"]: item for item in baseline}
    for item in existing:
        old = previous.get(item["Name"])
        labels = item["Config"]["Labels"]
        service = labels.get("com.docker.compose.service")
        expected_mounts = {(str(ROOT / "sql" / name), destination, False)
                           for name, destination in (
                               ("bootstrap.sql", "/docker-entrypoint-initdb.d/bootstrap.sql"),
                               ("replication.sh", "/journal-fixtures/replication.sh"),
                               ("lock_keys.sql", "/journal-fixtures/lock_keys.sql"))}
        mounts = {(mount["Source"], mount["Destination"], mount["RW"])
                  for mount in item["Mounts"] if mount["Type"] == "bind"}
        volumes = [{"name": mount["Name"], "destination": mount["Destination"]}
                   for mount in item["Mounts"] if mount["Type"] == "volume"]
        if (old is None or service not in ("primary", "standby", "control")
                or labels.get("metrilark.spike.owner") != "journal-210"
                or item["Image"] != old["image_id"] or volumes != old["volumes"]
                or item["HostConfig"]["Memory"] != old["memory_bytes"]
                or mounts != (expected_mounts if service == "primary" else set())
                or not all(Path(source).is_file() for source, _, _ in mounts)):
            raise RuntimeError("saved image/volume/bind/ownership mismatch; no start attempted")


def distribution(values: list[float]) -> dict[str, float]:
    return {"median": statistics.median(values), "p95": percentile(values),
            "min": min(values), "max": max(values)}


def lock_snapshot(connection: BoundPg) -> list[list[str]]:
    return connection.bound(
        "SELECT c.relkind,l.mode,count(*)::text FROM pg_locks l "
        "JOIN pg_class c ON c.oid=l.relation JOIN pg_namespace n ON n.oid=c.relnamespace "
        "WHERE l.pid=pg_backend_pid() AND n.nspname='journal' "
        "GROUP BY c.relkind,l.mode ORDER BY c.relkind,l.mode", [])


def one_run(connection: BoundPg, source: str, parameters: list[list[str]],
            leaf_count: int, capture_locks: bool, *, jit_off: bool = False) -> dict[str, Any]:
    execute(connection, "BEGIN READ ONLY")
    if jit_off:
        execute(connection, "SET LOCAL jit = off")
    plans = [json.loads(connection.bound(EXPLAIN + source, values)[0][0])[0]
             for values in parameters]
    locks = lock_snapshot(connection) if capture_locks else []
    execute(connection, "COMMIT")
    if jit_off:
        assert all(plan.get("Settings", {}).get("jit") == "off" and "JIT" not in plan
                   for plan in plans), "jit=off not proven in every physical plan"
    metrics = [extract(plan, leaf_count) for plan in plans]
    totals = {key: sum(metric[key] for metric in metrics) for key in
              ("planning_ms", "execution_ms", "total_ms", "shared_hit", "shared_read",
               "planning_shared_hit", "planning_shared_read", "leaf_loop_sum")}
    return {"utc": utc(), "plans": plans, "metrics": metrics,
            "logical_totals": totals, "locks_same_transaction_after": locks}


def block(connection: BoundPg, table: str, batch: int, variant: str,
          received_us: int, leaf_count: int, ci: list[dict[str, Any]],
          failures: list[str]) -> tuple[dict[str, Any], float]:
    label = f"{table}-B{batch}-{variant}"
    assert connection.budget is not None
    waited = connection.budget.wait("before-" + label, ci)
    inputs = seed_inputs(table, batch)
    source = query_source(table, variant)
    parameters = calls(table, variant, inputs, received_us)
    started = utc()
    runs = []
    stop = threading.Event()
    observer = threading.Thread(target=monitor, args=(stop, ci, failures), daemon=True)
    observer.start()
    try:
        for index in range(21):
            if failures:
                raise RuntimeError(failures)
            runs.append(one_run(connection, source, parameters, leaf_count, index == 20,
                                jit_off=variant in NOJIT_VARIANTS))
    finally:
        stop.set()
        observer.join(timeout=10)
    ci.append(ci_sample("after-" + label))
    if ci[-1]["ci_count"] or failures:
        raise RuntimeError("quiet condition violated; do not accept this block")
    path = OUTPUT / "plans" / f"{label}.json"
    save(path, {"table": table, "batch": batch, "variant": variant,
                "started_utc": started, "finished_utc": utc(), "source": source,
                "bound_parameters": parameters, "runs": runs})
    warm = {key: distribution([run["logical_totals"][key] for run in runs[1:]])
            for key in runs[0]["logical_totals"]}
    result = {"table": table, "batch": batch, "variant": variant,
              "tuple_count": len(inputs), "environment_count": len(parameters)
              if variant.startswith("any") else len({row["environment"] for row in inputs}),
              "physical_queries_per_lookup": len(parameters), "warm": warm,
              "cold_first": runs[0]["logical_totals"],
              "warm_final_shapes": runs[-1]["metrics"],
              "locks": runs[-1]["locks_same_transaction_after"],
              "plans": str(path.relative_to(ROOT)), "qps": 1000 / batch,
              "cpu_proxy_cores": warm["total_ms"]["median"] / batch,
              "cpu_proxy_percent_of_5": warm["total_ms"]["median"] / batch / 5 * 100}
    print(f"WIP | role=DEVELOPER | phase=verify | action={label} "
          f"warm total median={warm['total_ms']['median']:.3f}ms", flush=True)
    return result, waited


def fixture_source(table: str, variant: str) -> tuple[str, int]:
    source = query_source(table, variant)
    next_parameter = max(map(int, re.findall(r"\$(\d+)", source))) + 1
    rows = ("SELECT md5('fixture')::uuid AS environment_id,2::smallint AS source_class,"
            "'purchase'::text COLLATE \"C\" AS name,'X'::text COLLATE \"C\" AS event_id,"
            "decode('78','hex') AS fp_tag,decode('58','hex') AS bk_tag,"
            "'stored-X-A'::text AS original_event_id,1::smallint AS kid,"
            f"${next_parameter}::timestamptz AS accepted_at UNION ALL "
            "SELECT md5('fixture')::uuid,2,'purchase','Y',decode('79','hex'),"
            f"decode('59','hex'),'stored-Y-B',2,${next_parameter}::timestamptz")
    source = source.replace(f"journal.dedup_{table}_key", "fixture")
    prefix = f"WITH fixture AS ({rows})"
    return (prefix + "," + source[5:] if source.startswith("WITH ")
            else prefix + " " + source), next_parameter


def equivalence(connection: BoundPg, received_us: int) -> list[dict[str, Any]]:
    evidence = []
    for table in ("event", "business"):
        lower, upper = [microseconds(datetime.fromisoformat(value))
                        for value in bounds(table, received_us)]
        for label, accepted, expected in (
            ("W-minus-epsilon", lower + 1, 2), ("W", lower, 2),
            ("W-plus-epsilon", lower - 1, 0), ("upper-minus-epsilon", upper - 1, 2),
            ("upper", upper, 0), ("upper-plus-epsilon", upper + 1, 0),
        ):
            keys: list[Any] = [b"X", b"Y", b"X"] if table == "business" else ["X", "Y", "X"]
            inputs = [{"environment": "fixture", "key": key, "input_kid": kid}
                      for key, kid in zip(keys, (2, 1, 2), strict=True)]
            assert inputs[0]["input_kid"] == 2 and inputs[1]["input_kid"] == 1
            results = {}
            for variant in VARIANTS:
                source, _ = fixture_source(table, variant)
                parameters = calls(table, variant, inputs, received_us)
                rows = [row for values in parameters for row in
                        connection.bound(source, values + [timestamp(accepted)])]
                results[variant] = sorted(rows)
            reference = results["any"]
            assert len(reference) == expected and all(value == reference
                   for value in results.values()), (table, label, results)
            if table == "business" and expected:
                assert ["\\x58", "stored-X-A"] in reference
                assert ["\\x59", "stored-Y-B"] in reference
            evidence.append({"table": table, "case": label,
                             "accepted_at": timestamp(accepted), "results": results,
                             "expected_rows": expected,
                             "inputs": serial_inputs(inputs),
                             "stored_rows": [{"key": "58", "stored_kid": 1},
                                             {"key": "59", "stored_kid": 2}],
                             "input_provenance": "X/kidB, Y/kidA; duplicate X",
                             "stored_provenance": "X/kidA, Y/kidB; Y!=X",
                             "fixture": "read-only CTE; no stored-kid predicate"})
    return evidence


def metadata(connection: BoundPg) -> dict[str, Any]:
    queries = {
        "settings": "SELECT name,setting,unit FROM pg_settings WHERE name IN "
                    "('server_version','shared_buffers','work_mem','plan_cache_mode',"
                    "'max_locks_per_transaction','TimeZone','default_transaction_read_only') "
                    "ORDER BY name",
        "leaves": "SELECT p.relname,count(*)::text FROM pg_inherits i "
                  "JOIN pg_class p ON p.oid=i.inhparent WHERE "
                  "p.oid IN ('journal.dedup_event_key'::regclass,"
                  "'journal.dedup_business_key'::regclass) GROUP BY p.relname",
        "stats_targets": "SELECT c.relname,a.attname,a.attstattarget::text "
                         "FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid "
                         "JOIN pg_namespace n ON n.oid=c.relnamespace "
                         "WHERE n.nspname='journal' AND a.attstattarget=0 "
                         "ORDER BY c.relname,a.attnum",
        "counts": "SELECT (SELECT count(*) FROM journal.dedup_event_key)::text,"
                  "(SELECT count(*) FROM journal.dedup_business_key)::text",
        "stable_operators": "SELECT p.oid::regprocedure::text,p.provolatile::text "
                            "FROM pg_proc p WHERE p.proname IN "
                            "('timestamptz_pl_interval','timestamptz_mi_interval') ORDER BY 1",
    }
    return {name: connection.bound(source, []) for name, source in queries.items()}


def persisted_equivalence(connection: BoundPg, received_us: int) -> list[dict[str, Any]]:
    evidence = []
    for table in ("event", "business"):
        for batch in (1, 10, 100):
            inputs = seed_inputs(table, batch)
            results = {variant: sorted(row for parameters in calls(table, variant, inputs,
                       received_us) for row in connection.bound(query_source(table, variant),
                       parameters)) for variant in VARIANTS}
            assert all(len(value) == batch and value == results["any"]
                       for value in results.values()), (table, batch, results)
            evidence.append({"table": table, "batch": batch, "hit_rate": 1.0,
                             "inputs": serial_inputs(inputs), "results": results})
    return evidence


def budget_selftest() -> None:
    class Clock:
        value = 1790.0

        def now(self) -> float:
            return self.value

    class Socket:
        timeout = 0.0

        def settimeout(self, seconds: float) -> None:
            self.timeout = seconds

    clock = Clock()
    connection: Any = object.__new__(BoundPg)
    connection.budget = Budget(0, clock.now)
    connection.sock = Socket()
    calls_sent = []

    def delayed_config(statement: str, parameters: list[str]) -> list[list[str]]:
        calls_sent.append(statement)
        clock.value += 4
        return []

    connection.raw_bound = delayed_config
    try:
        connection.bound("SELECT 1", [])
    except TimeoutError:
        pass
    else:
        raise AssertionError("1790s SQL attempt accepted without cleanup reserve")
    assert calls_sent == []
    assert connection.budget.stop_timeout() <= 5
    clock.value = 1678
    try:
        connection.bound("SELECT 1", [])
    except TimeoutError:
        pass
    else:
        raise AssertionError("delayed config allowed main query past phase deadline")
    assert len(calls_sent) == 1 and "set_config" in calls_sent[0]
    clock.value += connection.budget.stop_timeout()
    assert clock.value == 1742 and clock.value < 1800
    clock.value = 1670
    connection.guard()
    assert 0 < connection.sock.timeout <= 6


def selftest() -> None:
    received = microseconds(datetime(2026, 11, 13, 21, 0, 0, 123457, tzinfo=timezone.utc))
    assert microseconds(datetime.fromisoformat(timestamp(received))) == received
    assert microseconds(datetime.fromisoformat(bounds("event", received)[0])) == received - 96 * 3600_000_000
    for table in ("event", "business"):
        for variant in (*VARIANTS, *NOJIT_VARIANTS):
            source = query_source(table, variant)
            assert ("interval" not in source) == ("tsparam" in variant)
            assert len(seed_inputs(table, 100)) == 100
            assert len(calls(table, variant, seed_inputs(table, 100), received)) == (4 if variant.startswith("any") else 1)
    try:
        Budget(time.monotonic() - 1800).remaining()
    except TimeoutError:
        pass
    else:
        raise AssertionError("expired budget accepted")
    assert 0 < Budget(time.monotonic() - 1670).remaining() <= 10
    paused = Budget(time.monotonic() - 1900)
    paused.waited = 1900
    assert 1679 < paused.remaining() <= 1680
    for containers in ([], [{"State": {"Running": True}}] * 3):
        try:
            validate_saved_runtime(containers)
        except RuntimeError:
            pass
        else:
            raise AssertionError("runtime ownership/start guard accepted unsafe state")
    budget_selftest()
    assert 479 < Budget(limit=600).remaining() <= 480
    for table in ("event", "business"):
        for variant in NOJIT_VARIANTS:
            assert query_source(table, variant) == query_source(table, variant.removesuffix("_nojit"))
    recorded: list[str] = []

    class FakeConnection:
        def query(self, statement: str) -> dict[str, Any]:
            recorded.append(statement)
            return {"rows": []}

        def scalar(self, statement: str) -> str:
            recorded.append(statement)
            return "off"

        def bound(self, statement: str, parameters: list[str]) -> list[list[str]]:
            recorded.append(statement)
            if statement.startswith(EXPLAIN):
                return [[json.dumps([{"Plan": {"Node Type": "Result"},
                                     "Planning Time": 1, "Execution Time": 2,
                                     "Settings": {"jit": "off"}}])]]
            return [[parameters[0]]]

    fake: Any = FakeConnection()
    assert nojit_rows(fake, "SELECT $1", [["X"], ["Y"]]) == [["X"], ["Y"]]
    assert recorded == ["BEGIN READ ONLY", "SET LOCAL jit = off", "SHOW jit",
                        "SELECT $1", "SELECT $1", "COMMIT"]
    recorded.clear()
    sample = one_run(fake, "SELECT $1", [["X"]], 0, False, jit_off=True)
    assert sample["logical_totals"]["total_ms"] == 3
    assert recorded == ["BEGIN READ ONLY", "SET LOCAL jit = off", EXPLAIN + "SELECT $1", "COMMIT"]
    print("PASS selftest: integer microseconds, SQL shapes, B counts, deadline/pause, delayed guard+stop reserve, runtime guard")


def run(resume: bool = False) -> None:
    if (OUTPUT / "plans").exists():
        raise FileExistsError(f"measurement evidence already exists: {OUTPUT}")
    attempt_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    if (OUTPUT / "summary.json").exists():
        previous = json.loads((OUTPUT / "summary.json").read_text())
        if not resume or previous["status"] not in ("BLOCKED", "FAILED"):
            raise FileExistsError("resume requires prior BLOCKED/FAILED summary and explicit --resume")
        for name in ("summary.json", "report.md"):
            path = OUTPUT / name
            if path.exists():
                path.rename(OUTPUT / "attempts" / (attempt_id + "-prior-" + name))
    frozen_source = OUTPUT / "attempts" / (attempt_id + "-executed.py")
    with frozen_source.open("xb") as target:
        target.write(Path(__file__).read_bytes())
    disk = command(["df", "-h", "/"])
    if shutil.disk_usage(ROOT).free < 10 * 1024**3:
        raise RuntimeError("free disk below 10GiB")
    started = time.monotonic()
    budget = Budget(started)
    started_utc = utc()
    ci: list[dict[str, Any]] = []
    failures: list[str] = []
    attempted_start = False
    summary: dict[str, Any] = {
        "status": "INCOMPLETE", "started_utc": started_utc,
        "executed_source": str(frozen_source.relative_to(OUTPUT)),
        "source_sha256": hashlib.sha256(frozen_source.read_bytes()).hexdigest(),
    }
    try:
        identifiers = command(COMPOSE + ["ps", "-aq"],
                              timeout=min(30, budget.remaining())).split()
        existing = json.loads(command(["docker", "inspect", *identifiers],
                                      timeout=min(30, budget.remaining())))
        validate_saved_runtime(existing)
        save(OUTPUT / "attempts" / (attempt_id + "-environment-before.json"), existing)
        budget.remaining()
        attempted_start = True
        command(COMPOSE + ["start"],
                timeout=min(60, budget.remaining()))
        readiness_deadline = time.monotonic() + min(20, budget.remaining())
        while time.monotonic() < readiness_deadline:
            try:
                with BoundPg(budget=budget, deadline=readiness_deadline) as connection:
                    assert connection.scalar("SELECT 1") == "1"
                break
            except TimeoutError:
                raise
            except (EOFError, OSError, RuntimeError):
                budget.remaining()
                time.sleep(0.2)
        else:
            raise RuntimeError("saved primary did not start")
        budget.wait("after-start-before-sql", ci)
        base = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())["base_hour"]
        received_us = microseconds(datetime.fromisoformat(base)) + 123457
        with BoundPg(application="journal_213_readonly_diagnostic", budget=budget) as connection:
            connection.sock.settimeout(30)
            execute(connection, "SET default_transaction_read_only=on; SET timezone='UTC'; "
                    "SET plan_cache_mode=force_custom_plan; SET statement_timeout='20s'")
            before = metadata(connection)
            plans = []
            for table in ("event", "business"):
                leaf_count = int(next(row[1] for row in before["leaves"]
                                     if row[0] == f"dedup_{table}_key"))
                for batch in (1, 10, 100):
                    for variant in VARIANTS:
                        budget.remaining()
                        result, wait = block(connection, table, batch, variant, received_us,
                                             leaf_count, ci, failures)
                        plans.append(result)
            # Correctness checks follow timings, so fixtures do not prewarm first runs.
            synthetic = equivalence(connection, received_us)
            persisted = persisted_equivalence(connection, received_us)
            after = metadata(connection)
            assert before == after, "fixture metadata/counts changed"
        summary = {"status": "PASS", "started_utc": started_utc,
                   "received_at_us": received_us, "received_at": timestamp(received_us),
                   "received_at_source": "saved seed base +123457us; diagnostic frozen clock, not live eligibility",
                   "cold_definition": "first query per block, uncontrolled shared/OS caches; no purge/restart per block",
                   "B_definition": "exactly B lookup tuples for either table; business tags alternate kids; all-hit seed diagnostic",
                   "cpu_definition": "median of per-logical-lookup planning+execution ms * (1000/B)/1000; wall-time CPU proxy, not CPU measurement",
                   "capacity": "NOT_TESTED; target provisional1000EPS; owner O7 unconfirmed; C not selected",
                   "metadata_before": before, "metadata_after": after, "plans": plans,
                   "synthetic_equivalence": synthetic, "persisted_equivalence": persisted,
                   "disk_before": disk, "source_sha256": hashlib.sha256(frozen_source.read_bytes()).hexdigest(),
                   "executed_source": str(frozen_source.relative_to(OUTPUT))}
    except BaseException as error:
        summary = {**summary, "status": "FAILED", "error": repr(error)}
        raise
    finally:
        stop_arguments = ["docker", "stop", "--time", "10", *identifiers] if attempted_start else []
        try:
            stop_result = (subprocess.run(stop_arguments, capture_output=True, text=True,
                                         timeout=budget.stop_timeout()) if attempted_start
                           else subprocess.CompletedProcess([], 0, "", "start not attempted"))
        except (subprocess.TimeoutExpired, TimeoutError, OSError) as error:
            stop_result = subprocess.CompletedProcess(stop_arguments, -1, "", repr(error))
            summary = {**summary, "status": "FAILED", "stop_error": repr(error)}
        elapsed = time.monotonic() - started
        save(OUTPUT / "summary.json", {**summary, "finished_utc": utc(),
             "elapsed_seconds": elapsed, "quiet_wait_seconds": budget.waited,
             "active_seconds": elapsed - budget.waited, "limit_seconds": 1800,
             "ci_poll_seconds": 2, "ci_samples": ci, "ci_monitor_failures": failures,
             "stop_returncode": stop_result.returncode, "stop_stdout": stop_result.stdout,
             "stop_stderr": stop_result.stderr})
        if stop_result.returncode:
            raise RuntimeError("owned compose stop failed")


def original_any_jit() -> list[dict[str, Any]]:
    """Absence of EXPLAIN's JIT field is not a measured zero."""
    evidence = []
    for path in sorted((OUTPUT / "plans").glob("*-any*.json")):
        saved = json.loads(path.read_text())
        if saved["variant"] not in ("any", "any_tsparam"):
            continue
        runs = saved["runs"]
        present = [plan for run in runs for plan in run["plans"] if "JIT" in plan]
        warm = [sum(plan["JIT"]["Timing"]["Total"] for plan in run["plans"]
                    if "JIT" in plan) for run in runs[1:]] if present else None
        evidence.append({"table": saved["table"], "batch": saved["batch"],
                         "variant": saved["variant"], "plans": str(path.relative_to(ROOT)),
                         "physical_plans": sum(len(run["plans"]) for run in runs),
                         "jit_fields": len(present),
                         "cold_jit": [plan.get("JIT") for plan in runs[0]["plans"]],
                         "warm_logical_jit_ms": distribution(warm) if warm else None,
                         "absence": "not reported; not measured zero"})
    assert len(evidence) == 12
    return evidence


def nojit_rows(connection: BoundPg, source: str,
               parameters: list[list[str]]) -> list[list[str]]:
    execute(connection, "BEGIN READ ONLY")
    execute(connection, "SET LOCAL jit = off")
    assert connection.scalar("SHOW jit") == "off"
    rows = sorted(row for values in parameters for row in connection.bound(source, values))
    execute(connection, "COMMIT")
    return rows


def nojit_equivalence(connection: BoundPg, previous: dict[str, Any]) -> dict[str, Any]:
    received = previous["received_at_us"]
    evidence: dict[str, Any] = {}
    for kind in ("synthetic_equivalence", "persisted_equivalence"):
        cases = []
        for old in previous[kind]:
            table = old["table"]
            inputs = [{**row, "key": bytes.fromhex(row["key"])
                       if table == "business" else row["key"]} for row in old["inputs"]]
            results = {}
            for variant in NOJIT_VARIANTS:
                source = (fixture_source(table, variant)[0] if kind.startswith("synthetic")
                          else query_source(table, variant))
                parameters = calls(table, variant, inputs, received)
                if kind.startswith("synthetic"):
                    parameters = [values + [old["accepted_at"]] for values in parameters]
                results[variant] = nojit_rows(connection, source, parameters)
                assert results[variant] == old["results"]["any"] == old["results"]["any_tsparam"]
            if kind.startswith("persisted"):
                assert all(len(rows) == old["batch"] for rows in results.values())
            cases.append({**old, "results": results, "reference": "committed summary any/any_tsparam",
                          "transaction": "BEGIN READ ONLY; SET LOCAL jit = off; bound SQL; COMMIT"})
        evidence[kind] = cases
    return evidence


def run_nojit() -> None:
    """Append one counterfactual; never rerun historical timings or write fixture data."""
    previous = json.loads((OUTPUT / "summary.json").read_text())
    if "nojit_diagnostic" in previous or (OUTPUT / "nojit-runtime-summary.json").exists():
        raise FileExistsError("JIT-off evidence already exists; no repeat authorized")
    historical = json.loads((OUTPUT / "nojit-historical-hashes.json").read_text())
    frozen = OUTPUT / "attempts" / "diagnose_c.nojit-executed.py"
    with frozen.open("xb") as target:
        target.write(Path(__file__).read_bytes())
    budget = Budget(limit=600)
    ci: list[dict[str, Any]] = []
    failures: list[str] = []
    identifiers: list[str] = []
    volume_names: list[str] = []
    attempted_start = False
    summary: dict[str, Any] = {
        "status": "INCOMPLETE", "started_utc": utc(), "limit_seconds": 600,
        "head_before": command(["git", "rev-parse", "HEAD"]).strip(),
        "executed_source": str(frozen.relative_to(OUTPUT)),
        "source_sha256": hashlib.sha256(frozen.read_bytes()).hexdigest(),
        "received_at_us": previous["received_at_us"], "received_at": previous["received_at"],
        "cold_definition": previous["cold_definition"] + "; count metadata prewarms cache",
        "cpu_definition": previous["cpu_definition"], "capacity": previous["capacity"],
        "original_any_jit": original_any_jit(), "ci_poll_seconds": 2,
        "quiet_definition": "metrilark-ci prefix count=0; foreign host load not isolated",
        "foreign_before": command(["docker", "ps", "--format", "{{.ID}} {{.Names}}"]),
        "disk_before": command(["df", "-h", "/"]),
    }
    try:
        if shutil.disk_usage(ROOT).free < 10 * 1024**3:
            raise RuntimeError("free disk below 10GiB")
        identifiers = command(COMPOSE + ["ps", "-aq"], timeout=min(30, budget.remaining())).split()
        existing = json.loads(command(["docker", "inspect", *identifiers],
                                      timeout=min(30, budget.remaining())))
        validate_saved_runtime(existing)
        volume_names = [mount["Name"] for item in existing for mount in item["Mounts"]
                        if mount["Type"] == "volume"]
        summary = {**summary, "containers_before": existing,
                   "volumes_before": json.loads(command(["docker", "volume", "inspect", *volume_names]))}
        attempted_start = True
        command(COMPOSE + ["start"], timeout=min(60, budget.remaining()))
        readiness_deadline = time.monotonic() + min(20, budget.remaining())
        while time.monotonic() < readiness_deadline:
            try:
                with BoundPg(budget=budget, deadline=readiness_deadline) as connection:
                    assert connection.scalar("SELECT 1") == "1"
                break
            except TimeoutError:
                raise
            except (EOFError, OSError, RuntimeError):
                budget.remaining()
                time.sleep(0.2)
        else:
            raise RuntimeError("saved primary did not start")
        budget.wait("nojit-after-start-before-sql", ci)
        with BoundPg(application="journal_213_nojit_readonly", budget=budget) as connection:
            execute(connection, "SET default_transaction_read_only=on; SET timezone='UTC'; "
                    "SET plan_cache_mode=force_custom_plan; SET statement_timeout='20s'")
            before = metadata(connection)
            assert before == previous["metadata_after"], "saved fixture metadata changed"
            profiles = []
            for table in ("event", "business"):
                leaf_count = int(next(row[1] for row in before["leaves"]
                                     if row[0] == f"dedup_{table}_key"))
                for batch in (1, 10, 100):
                    for variant in NOJIT_VARIANTS:
                        result, _ = block(connection, table, batch, variant,
                                          previous["received_at_us"], leaf_count, ci, failures)
                        historical_plan = json.loads((ROOT / next(
                            item["plans"] for item in previous["plans"]
                            if (item["table"], item["batch"], item["variant"]) ==
                            (table, batch, variant.removesuffix("_nojit")))).read_text())
                        new_plan = json.loads((ROOT / result["plans"]).read_text())
                        assert new_plan["source"] == historical_plan["source"]
                        assert new_plan["bound_parameters"] == historical_plan["bound_parameters"]
                        profiles.append(result)
            checks = nojit_equivalence(connection, previous)
            after = metadata(connection)
            assert before == after, "fixture metadata/counts changed"
        summary = {**summary, "status": "PASS", "plans": profiles, **checks,
                   "metadata_before": before, "metadata_after": after,
                   "logical_runs": 252, "physical_explain_plans": 504, "plan_files": 12}
    except BaseException as error:
        summary = {**summary, "status": "FAILED", "error": repr(error)}
        raise
    finally:
        stop_arguments = ["docker", "stop", "--time", "10", *identifiers]
        try:
            stopped = (subprocess.run(stop_arguments, capture_output=True, text=True,
                                      timeout=budget.stop_timeout()) if attempted_start
                       else subprocess.CompletedProcess([], 0, "", "start not attempted"))
        except (subprocess.TimeoutExpired, TimeoutError, OSError) as error:
            stopped = subprocess.CompletedProcess(stop_arguments, -1, "", repr(error))
        unchanged = all(hashlib.sha256((OUTPUT / name).read_bytes()).hexdigest() == sha
                        for name, sha in historical["files"].items())
        summary = {**summary, "quiet_wait_seconds": budget.waited,
                   "ci_samples": ci, "ci_monitor_failures": failures,
                   "historical_files_unchanged_before_append": unchanged,
                   "stop_command": stop_arguments if attempted_start else [],
                   "stop_returncode": stopped.returncode, "stop_stdout": stopped.stdout,
                   "stop_stderr": stopped.stderr}
        try:
            summary = {**summary, "containers_after": json.loads(command(
                ["docker", "inspect", *identifiers], timeout=min(30, budget.remaining(cleanup=True))))
                if identifiers else [], "foreign_after": command(
                    ["docker", "ps", "--format", "{{.ID}} {{.Names}}"],
                    timeout=min(30, budget.remaining(cleanup=True)))}
            if attempted_start:
                summary = {**summary, "volumes_after": json.loads(command(
                    ["docker", "volume", "inspect", *volume_names],
                    timeout=min(30, budget.remaining(cleanup=True))))}
        except (subprocess.SubprocessError, OSError, TimeoutError, ValueError) as error:
            summary = {**summary, "status": "FAILED", "post_state_error": repr(error)}
        elapsed = time.monotonic() - budget.started
        summary = {**summary, "finished_utc": utc(), "elapsed_seconds": elapsed,
                   "active_seconds": elapsed - budget.waited}
        if stopped.returncode or not unchanged or elapsed - budget.waited > 600:
            summary = {**summary, "status": "FAILED"}
        save(OUTPUT / "nojit-runtime-summary.json", summary)
        if summary["status"] != "PASS":
            raise RuntimeError("JIT-off diagnostic failed; inspect preserved runtime summary")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--nojit-only", action="store_true")
    arguments = parser.parse_args()
    if arguments.nojit_only and (arguments.resume or arguments.selftest):
        parser.error("--nojit-only cannot be combined with --resume or --selftest")
    selftest() if arguments.selftest else run_nojit() if arguments.nojit_only else run(arguments.resume)
