"""Route every exact acceptance ID to a fact predicate."""

from __future__ import annotations
from typing import Any
import checks_sync
import checks_driver
import checks_ddl
import checks_guard_cache
import checks_replay_lsn
import checks_worker_stats
import checks_benchmark


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier == "GUARD_AUTO_RELOAD":
        return (
            len(data["preconditions"]) == 3
            and all(
                wire["commands"] == ["COMMIT"] and not wire["errors"]
                for wire in data["wire"]
            )
            and any(
                tick.get("transition") == "degraded" for tick in data["guard_ticks"]
            )
            and data["after_flush_axes"][0][0] != data["after_flush_axes"][0][1]
        )
    if identifier == "CLEANUP":
        return (
            data["remaining_owned_containers"] == 0
            and data["scoped_volumes_removed"]
            and len(data["owned_container_ids"]) == 3
        )
    if identifier.startswith("SYNC_") or identifier == "GUARD_RELOAD":
        return checks_sync.evaluate(identifier, data)
    if identifier.startswith(("SQLX_", "PLAN_")):
        return checks_driver.evaluate(identifier, data)
    if identifier.startswith(("DDL_", "DETACH_")):
        return checks_ddl.evaluate(identifier, data)
    if identifier.startswith(("REAPER_", "CACHE_")) or identifier in (
        "GUARD_PRIVILEGES",
        "GUARD_SIGNAL_RISK",
    ):
        return checks_guard_cache.evaluate(identifier, data)
    if identifier.startswith(("PROMOTE_", "LSN_")):
        return checks_replay_lsn.evaluate(identifier, data)
    if identifier.startswith(("WORKER_", "STATS_")) or identifier == "GUARD_STOPPED":
        return checks_worker_stats.evaluate(identifier, data)
    if identifier.startswith("BENCH_"):
        return checks_benchmark.evaluate(identifier, data)
    raise KeyError(f"No registered requirement {identifier}")
