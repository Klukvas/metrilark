"""Reset only disposable benchmark mutations and freeze the strict matched pair."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import time
from typing import Any
from partitions import execute
from runtime import ROOT, docker, owned, save, sync_ready
from wire import Pg
from machine import info, stats


def reset_future() -> None:
    names = [
        f"journal.{table}_p{hour}"
        for table in ("dedup_event_key", "dedup_business_key", "bench_event")
        for hour in range(73)
    ]
    with Pg() as admin:
        execute(admin, "TRUNCATE " + ",".join(names))
        counts = admin.query(
            "SELECT (SELECT count(*) FROM journal.dedup_event_key)::text,(SELECT count(*) FROM journal.dedup_business_key)::text,(SELECT count(*) FROM journal.bench_event)::text"
        )["rows"][0]
        assert counts == ["13824000", "4838400", "0"], counts
    sync_ready()


def run() -> dict[str, Any]:
    sync_ready()
    with Pg("ingest_writer") as connection:
        previous = connection.query(
            "SELECT current_setting('statement_timeout'),current_setting('transaction_timeout'),current_setting('lock_timeout'),current_setting('plan_cache_mode'),current_setting('synchronous_commit')"
        )["rows"][0]
    reset_future()
    with Pg() as admin:
        execute(
            admin,
            "ALTER ROLE ingest_writer SET statement_timeout=0; ALTER ROLE ingest_writer SET transaction_timeout='8s'; ALTER ROLE ingest_writer SET lock_timeout='2s'; ALTER ROLE ingest_writer SET idle_in_transaction_session_timeout='5s'; ALTER ROLE ingest_writer SET plan_cache_mode=force_custom_plan",
        )
    with Pg("ingest_writer") as connection:
        effective = connection.query(
            "SELECT current_setting('statement_timeout'),current_setting('transaction_timeout'),current_setting('lock_timeout'),current_setting('plan_cache_mode'),current_setting('synchronous_commit')"
        )["rows"][0]
        assert effective == ["0", "8s", "2s", "force_custom_plan", "on"]
        execute(connection, "BEGIN")
        execute(connection, "SET LOCAL statement_timeout='5s'")
        before = connection.scalar("SHOW statement_timeout")
        execute(connection, "SET LOCAL statement_timeout=0")
        after = connection.scalar("SHOW statement_timeout")
        execute(connection, "ROLLBACK")
    binary = ROOT / "target/release/journal-spike"
    resources = {
        service: json.loads(docker("inspect", owned(service)))[0]["HostConfig"][
            "Memory"
        ]
        for service in ("primary", "standby")
    }
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "frozen_at_utc": datetime.now(timezone.utc).isoformat(),
        "frozen_monotonic": time.monotonic(),
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "source_sha256": {
            str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in [
                ROOT / "Cargo.toml",
                ROOT / "Cargo.lock",
                *sorted((ROOT / "src").glob("*.rs")),
            ]
        },
        "previous_unlimited_effective_settings": previous,
        "strict_effective_role_settings": effective,
        "statement_timeout_before_commit_transition": [before, after],
        "resources_mem_limit_bytes": resources,
        "docker_info": info(),
        "docker_stats": stats(),
        "historical_coordination_reference": {
            "status": "reference run on2026-11-12 only; not a current-run observation",
            "not_before_utc": "2026-11-12T17:58:45Z",
            "3-00_cutoff": "2026-11-12T17:57:04.337436Z",
            "3-00_paused_own_containers": 4,
            "1-13_build_test_started": False,
        },
        "current_coordination": {
            "established_by_harness": False,
            "note": "caller must document current coordination; historicalHOLDtimestamps do not apply automatically",
        },
        "council": {
            "strict_matched_pair": "architect+security B, QA dissent A",
            "votes": "2:1",
            "QA_dissent": "negative investigation sufficient; no capacity acceptance",
            "accepted_rationale": "strict deadlines and identical frozen binary/config for both topologies before any capacity conclusion",
        },
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("strict-freeze", result)
    print(
        "strict binary frozen",
        result["binary_sha256"],
        result["strict_effective_role_settings"],
        flush=True,
    )
