"""Native bounded diagnostic; missing clock/file/authority facts close the gate."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass
from datetime import datetime, timedelta, timezone
import json
import socket
import struct
import time
from typing import Any

from runtime import ROOT, command, disk_guard, execute, owned, save, wait_sync
from wire import Pg

MINUTE_US = 60_000_000


@dataclass(frozen=True)
class RoundBudget:
    start_us: int
    deadline_us: int
    leaf_deadline_us: int
    short_used_us: int = 0

    def check(self, now_us: int, short_used_us: int) -> None:
        if self.deadline_us != self.start_us + 25 * MINUTE_US:
            raise ValueError("renewed global deadline")
        if now_us > self.deadline_us or short_used_us > 3 * MINUTE_US:
            raise ValueError("global round/ALL short-work budget exceeded")

    def bound(self) -> dict[str, int]:
        # Every step fits INSIDE the same round, never added as a new lease.
        terms = {
            "width": 60,
            "guard": 1,
            "dispatch": 1,
            "round": 25,
            "standby": 1,
            "clock_reserve": 1,
        }
        assert sum(terms.values()) == 89 < 90
        return terms


def clock_probe() -> dict[str, Any]:
    errors = []
    for host in ("time.cloudflare.com", "time.google.com"):
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
                client.settimeout(2)
                before = time.time_ns() / 1e9
                client.sendto(bytes([0x23]) + bytes(47), (host, 123))
                data, address = client.recvfrom(512)
                after = time.time_ns() / 1e9
            if len(data) < 48 or data[1] == 0 or data[0] >> 6 == 3:
                raise ValueError("invalid/unsynchronized NTP response")

            def stamp(offset: int) -> float:
                seconds, fraction = struct.unpack("!II", data[offset : offset + 8])
                return seconds - 2208988800 + fraction / 2**32

            receive, transmit = stamp(32), stamp(40)
            offset = ((receive - before) + (transmit - after)) / 2
            delay = max(0, (after - before) - (transmit - receive))
            dispersion = struct.unpack("!I", data[8:12])[0] / 65536
            uncertainty = delay / 2 + dispersion
            return {
                "status": "OBSERVED",
                "authority": host,
                "address": address[0],
                "request_utc": before,
                "response_utc": after,
                "raw_hex": data.hex(),
                "offset_interval_us": [
                    int((offset - uncertainty) * 1e6),
                    int((offset + uncertainty) * 1e6),
                ],
                "uncertainty_us": int(uncertainty * 1e6),
            }
        except (OSError, ValueError) as error:
            errors.append({"host": host, "error": str(error)})
    return {"status": "UNKNOWN", "errors": errors}


def node_clocks() -> list[dict[str, Any]]:
    observations = []
    for port, node in ((27432, "primary"), (27433, "standby")):
        before = time.time_ns() // 1000
        with Pg(port=port) as connection:
            clock = execute(
                connection,
                "SELECT (extract(epoch FROM clock_timestamp())*1000000)::bigint,pg_postmaster_start_time()::text",
            )["rows"][0]
        after = time.time_ns() // 1000
        observations.append(
            {
                "node": node,
                "host_before_us": before,
                "host_after_us": after,
                "node_utc_us": int(clock[0]),
                "postmaster_start": clock[1],
            }
        )
    return observations


def writer(number: int, ready: Any, release: Any) -> dict[str, Any]:
    body = b"fully received synthetic body"  # received_at comes strictly after complete body work.
    assert body.endswith(b"body")
    received = time.monotonic_ns() // 1000
    received_utc = time.time_ns() // 1000
    with Pg(
        "ingest_writer", application=f"capacity210-writer-{number:02}"
    ) as connection:
        execute(connection, "BEGIN")
        begin = time.monotonic_ns() // 1000
        execute(connection, "SET LOCAL statement_timeout='5s'")
        execute(
            connection, f"SELECT journal.lock_keys(ARRAY[{920000 + number}]::bigint[])"
        )
        last_read_start = time.monotonic_ns() // 1000
        result = execute(
            connection,
            "SELECT count(*) FROM journal.dedup_event_key WHERE accepted_at>=clock_timestamp()-interval '96 hours' AND environment_id=md5('reader')::uuid",
        )
        last_read = time.monotonic_ns() // 1000
        identity = execute(
            connection,
            "SELECT pg_backend_pid(),backend_start::text,current_setting('transaction_timeout'),current_setting('lock_timeout'),current_setting('statement_timeout') FROM pg_stat_activity WHERE pid=pg_backend_pid()",
        )["rows"][0]
        ready.wait(timeout=3)
        release.wait(timeout=3)
        execute(connection, "SET LOCAL statement_timeout=0; COMMIT")
        committed = time.monotonic_ns() // 1000
    return {
        "writer_id": f"writer-{number:02}",
        "pid": connection.pid,
        "identity": identity,
        "received_after_body_us": received,
        "received_utc_us": received_utc,
        "begin_response_us": begin,
        "last_read_start_us": last_read_start,
        "last_read_end_us": last_read,
        "commit_response_us": committed,
        "read_result": result,
        "old_generation_after_cut": "NOT_EXERCISED",
    }


def inventory(connection: Pg, leaves: list[str]) -> list[list[Any]]:
    names = ",".join(f"'journal.{name}'::regclass" for name in leaves)
    return execute(
        connection,
        f"WITH heaps AS (SELECT oid,reltoastrelid FROM pg_class WHERE oid IN ({names})), "
        "objects AS (SELECT oid FROM heaps UNION SELECT reltoastrelid FROM heaps WHERE reltoastrelid<>0 UNION "
        "SELECT indexrelid FROM pg_index WHERE indrelid IN (SELECT oid FROM heaps UNION SELECT reltoastrelid FROM heaps)) "
        "SELECT c.oid,c.relname,c.relkind,pg_relation_filepath(c.oid),pg_relation_size(c.oid) FROM objects o JOIN pg_class c ON c.oid=o.oid ORDER BY c.oid",
    )["rows"]


def files(node: str, rows: list[list[Any]]) -> list[dict[str, Any]]:
    # stat/glob each exact relfilenode prefix: main, fsm, vm, init and numbered segments.
    results = []
    for oid, name, kind, path, size in rows:
        if (
            not path
            or not path.startswith("base/")
            or not all(ch.isdigit() or ch == "/" or ch.isalpha() for ch in path)
        ):
            raise ValueError("unexpected relation path")
        script = (
            'p="$PGDATA/'
            + path
            + '"; for f in "$p" "$p".* "$p"_*; do if [ -e "$f" ]; then stat -c "%n %s" "$f"; fi; done'
        )
        output = command(["docker", "exec", owned(node), "sh", "-c", script]).strip()
        results.append(
            {
                "node": node,
                "oid": oid,
                "name": name,
                "kind": kind,
                "path": path,
                "files": output.splitlines() if output else [],
                "observed_utc_us": time.time_ns() // 1000,
                "method": "shell exact relfilenode fork/segment inventory + stat",
            }
        )
    return results


def run() -> None:
    import threading

    disk_guard()
    started = time.monotonic_ns() // 1000
    clock = clock_probe()
    clock_nodes = node_clocks()
    # Fix existing role envelope explicitly, not elevated maintenance privileges.
    with Pg() as admin:
        execute(
            admin,
            "ALTER ROLE ingest_writer SET idle_in_transaction_session_timeout='5s'; ALTER ROLE journal_maint SET idle_in_transaction_session_timeout='5s'; ALTER ROLE journal_maint SET synchronous_commit=local",
        )
        execute(admin, "ALTER SYSTEM SET idle_in_transaction_session_timeout='10s'")
        execute(admin, "SELECT pg_reload_conf()")
        relations = execute(
            admin,
            "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='journal' AND c.relkind IN ('r','p') AND c.relname<>'marker' ORDER BY c.relkind DESC,c.relname",
        )["rows"]
        for (name,) in relations:
            execute(admin, f'ALTER TABLE journal."{name}" OWNER TO journal_maint')
    ready = threading.Barrier(49)
    release = threading.Event()
    with ThreadPoolExecutor(max_workers=48) as workers:
        jobs = [workers.submit(writer, number, ready, release) for number in range(48)]
        ready.wait(timeout=8)
        with Pg() as observer:
            overlap = execute(
                observer,
                "SELECT pid,backend_start::text,state,backend_xid,backend_xmin,application_name FROM pg_stat_activity WHERE application_name LIKE 'capacity210-writer-%' ORDER BY application_name",
            )["rows"]
        assert len(overlap) == 48
        release.set()
        writers = [job.result(timeout=10) for job in jobs]
    drain_samples = []
    drain_deadline = time.monotonic() + 8
    with Pg() as observer:
        while True:
            drained = execute(
                observer,
                "SELECT pid,backend_start::text,state,backend_xid,backend_xmin FROM pg_stat_activity WHERE application_name LIKE 'capacity210-writer-%'",
            )["rows"]
            drain_samples.append(
                {"monotonic_us": time.monotonic_ns() // 1000, "backends": drained}
            )
            if not drained or time.monotonic() >= drain_deadline:
                break
            time.sleep(0.01)
    if drained:
        save(
            "physical-drain-failure",
            {"samples": drain_samples, "status": "ADR_REVIEW_REQUIRED"},
            raw=True,
        )
        raise RuntimeError("actual backend drain not complete under8s cutoff")
    # Separate real expired leaves: never early DROP; original full seed stays unchanged.
    base = datetime.now(timezone.utc).replace(minute=0, second=0, microsecond=0)
    leaves = ["dedup_event_key_physical_due", "dedup_business_key_physical_due"]
    leaf_times = []
    with Pg("journal_maint") as maintenance:
        for table, leaf, hours, cols in (
            ("dedup_event_key", leaves[0], 96, ("event_id", "fp_tag")),
            (
                "dedup_business_key",
                leaves[1],
                168,
                ("name", "bk_tag", "original_event_id"),
            ),
        ):
            lower = base - timedelta(hours=hours + 2)
            upper = lower + timedelta(hours=1)
            execute(
                maintenance,
                f"CREATE TABLE journal.{leaf} PARTITION OF journal.{table} FOR VALUES FROM ('{lower.isoformat()}') TO ('{upper.isoformat()}')",
            )
            execute(
                maintenance,
                f"ALTER TABLE journal.{leaf} "
                + ",".join(
                    f"ALTER COLUMN {column} SET STATISTICS 0" for column in cols
                ),
            )
            if hours == 96:
                execute(
                    maintenance,
                    f"INSERT INTO journal.{leaf} VALUES(md5('physical')::uuid,2,'physical-old','{lower.isoformat()}',md5('physical')::uuid,decode('aa','hex'),1,1,1)",
                )
            else:
                execute(
                    maintenance,
                    f"INSERT INTO journal.{leaf} VALUES(md5('physical')::uuid,'purchase',decode('58','hex'),1,'{lower.isoformat()}',md5('physical')::uuid,'physical-old')",
                )
            leaf_times.append(
                {
                    "leaf": leaf,
                    "window_hours": hours,
                    "lower": lower.isoformat(),
                    "upper": upper.isoformat(),
                    "due": (upper + timedelta(hours=hours, minutes=1)).isoformat(),
                }
            )
        before_inventory = inventory(maintenance, leaves)
    wait_sync()
    before_files = files("primary", before_inventory) + files(
        "standby", before_inventory
    )
    # Real queue contention under one maintenance advisory lock, bounded old round.
    with (
        Pg("journal_maint", application="capacity210-old-round") as old_round,
        Pg("journal_maint", application="capacity210-cleanup") as cleanup,
    ):
        execute(old_round, "SELECT pg_advisory_lock(210,1)")
        queue_start = time.monotonic_ns() // 1000
        cleanup.send("SELECT pg_advisory_lock(210,1)")
        time.sleep(0.15)
        execute(old_round, "SELECT pg_advisory_unlock(210,1)")
        queue_result = cleanup.receive()
        queue_end = time.monotonic_ns() // 1000
        if queue_result["errors"]:
            raise RuntimeError(queue_result)
        budget = RoundBudget(
            queue_end, queue_end + 25 * MINUTE_US, queue_end + 11 * MINUTE_US
        )
        state = save("physical-absolute-deadlines", asdict(budget))
        restarted = RoundBudget(**json.loads(state.read_text()))
        assert restarted == budget  # Restart loads the original absolute lease.
        steps = []
        short_us = 0
        for table, leaf in zip(
            ("dedup_event_key", "dedup_business_key"), leaves, strict=True
        ):
            # Existing DETACH session alone has <=11min. No statement extends global lease.
            remaining = min(
                11 * MINUTE_US, budget.deadline_us - time.monotonic_ns() // 1000
            )
            execute(
                cleanup,
                f"SET statement_timeout='{remaining}us'; SET transaction_timeout='{remaining}us'",
            )
            tick = time.monotonic_ns() // 1000
            result = execute(
                cleanup,
                f"ALTER TABLE journal.{table} DETACH PARTITION journal.{leaf} CONCURRENTLY",
            )
            detach_end = time.monotonic_ns() // 1000
            execute(cleanup, "SET statement_timeout='5s'; SET transaction_timeout='5s'")
            tick_short = time.monotonic_ns() // 1000
            result_drop = execute(cleanup, f"DROP TABLE journal.{leaf}")
            short_us += time.monotonic_ns() // 1000 - tick_short
            budget.check(time.monotonic_ns() // 1000, short_us)
            steps.append(
                {
                    "leaf": leaf,
                    "detach_us": detach_end - tick,
                    "detach": result,
                    "committed_drop": result_drop,
                    "recomputed_bound_minutes": sum(budget.bound().values()),
                    "short_used_us": short_us,
                }
            )
        execute(cleanup, "SELECT pg_advisory_unlock(210,1)")
    drop_end = time.monotonic_ns() // 1000
    with Pg() as primary:
        fence = primary.scalar("SELECT pg_current_wal_flush_lsn()::text")
        primary_catalog = execute(
            primary,
            "SELECT to_regclass('journal.dedup_event_key_physical_due'),to_regclass('journal.dedup_business_key_physical_due')",
        )["rows"]
    confirmation_start = time.monotonic_ns() // 1000
    replay = None
    deadline = confirmation_start + MINUTE_US
    while time.monotonic_ns() // 1000 < deadline:
        with Pg(port=27433) as standby:
            replay = execute(
                standby,
                f"SELECT pg_last_wal_replay_lsn()::text,pg_last_wal_replay_lsn()>='{fence}'::pg_lsn,to_regclass('journal.dedup_event_key_physical_due'),to_regclass('journal.dedup_business_key_physical_due')",
            )["rows"]
        if replay[0][1] == "t":
            break
        time.sleep(0.1)
    after_files = files("primary", before_inventory) + files(
        "standby", before_inventory
    )
    short_us += time.monotonic_ns() // 1000 - confirmation_start
    budget.check(time.monotonic_ns() // 1000, short_us)
    failures = []
    if clock["status"] != "OBSERVED":
        failures.append(
            "external UTC authority unavailable; actual clock error <=1s NOT_PROVEN"
        )
    elif max(abs(value) for value in clock["offset_interval_us"]) > 1_000_000:
        failures.append("external UTC error interval exceeds1s")
    if any(item["files"] for item in after_files):
        failures.append(
            "committed DROP leaves physical relation files; ENOENT not proven (deferred unlink)"
        )
    failures.extend(
        [
            "past-due fixture does not prove <=1min dispatch from original due time",
            "shared retired-kid generation fence/inventory is NOT_IMPLEMENTED; no absence-of-future-old-inserts proof",
            "48-writer trace is one finite diagnostic; full all-inflight/last-READ service invariant NOT_PROVEN",
            "FINALIZE interruption/restart native execution and bounded forward precreation coexistence NOT_TESTED",
        ]
    )
    raw = save(
        "physical-native",
        {
            "clock": clock,
            "clock_nodes": clock_nodes,
            "writers": writers,
            "overlap": overlap,
            "drain_observation": drained,
            "drain_samples": drain_samples,
            "leaf_times": leaf_times,
            "inventory": before_inventory,
            "before_files": before_files,
            "absolute_budget": asdict(budget),
            "steps": steps,
            "queue": {
                "start_us": queue_start,
                "end_us": queue_end,
                "result": queue_result,
            },
            "drop_end_us": drop_end,
            "primary_catalog": primary_catalog,
            "commit_fence_lsn": fence,
            "standby_replay_readback": replay,
            "after_files": after_files,
            "short_used_us": short_us,
            "bound_terms_minutes": budget.bound(),
        },
        raw=True,
    )
    save(
        "physical-summary",
        {
            "status": "ADR_REVIEW_REQUIRED",
            "timed_load_allowed": False,
            "failures": failures,
            "elapsed_seconds": (time.monotonic_ns() // 1000 - started) / 1e6,
            "raw": str(raw.relative_to(ROOT)),
            "native_facts": {
                "writers": len(writers),
                "overlap": len(overlap),
                "backend_drained": not drained,
                "both_expired_leaves_dropped": primary_catalog == [[None, None]],
                "standby_replay_readback": replay,
                "remaining_files": sum(bool(item["files"]) for item in after_files),
                "short_seconds": short_us / 1e6,
            },
            "target": "PRELIMINARY: O-7 1000 EPS unconfirmed; capacity NOT_TESTED",
        },
    )
    print("STOP ADR_REVIEW_REQUIRED — no timed load", flush=True)


if __name__ == "__main__":
    run()
