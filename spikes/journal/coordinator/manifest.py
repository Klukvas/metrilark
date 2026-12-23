"""Single strict acceptance inventory: missing evidence never becomes a skip/pass."""

from __future__ import annotations

from dataclasses import dataclass
import json


@dataclass(frozen=True)
class Requirement:
    identifier: str
    artifact: str
    fact_kind: str
    expectation: str


REQUIREMENTS = (
    Requirement(
        "SYNC_VISIBILITY",
        "first-sync",
        "postgres_fact",
        "SyncRep marker invisible in independent fresh snapshot",
    ),
    Requirement(
        "SYNC_XMIN",
        "first-sync",
        "postgres_fact",
        "xmin held by writer xid while later xid commits, advances on release",
    ),
    Requirement(
        "SYNC_STATEMENT_TIMEOUT",
        "sync-statement_timeout",
        "postgres_fact",
        "500ms statement_timeout produces successful COMMIT plus WARNING",
    ),
    Requirement(
        "SYNC_CANCEL",
        "sync-cancel",
        "postgres_fact",
        "cancel produces successful COMMIT plus WARNING",
    ),
    Requirement(
        "SYNC_TERMINATE",
        "sync-terminate",
        "postgres_fact",
        "terminate closes connection without ACK",
    ),
    Requirement(
        "SYNC_TRANSACTION_TIMEOUT",
        "sync-transaction_timeout",
        "postgres_fact",
        "wait remains or FATAL without false ACK",
    ),
    Requirement(
        "GUARD_RELOAD",
        "sync-reload",
        "postgres_fact",
        "real guard releases multiple waiters with standby behind",
    ),
    Requirement(
        "GUARD_AUTO_RELOAD",
        "guard-auto-reload",
        "prototype_policy",
        "running real guard10s rule releases3 confirmedSyncRepwaiters whileflushbehind",
    ),
    Requirement(
        "SQLX_DROP_QUERY",
        "driver",
        "driver_fact",
        "polled query dropped and connection discarded, no CancelRequest",
    ),
    Requirement(
        "SQLX_TIMEOUT_QUERY",
        "driver",
        "driver_fact",
        "Tokio query timeout and connection discard, no CancelRequest",
    ),
    Requirement(
        "SQLX_DROP_COMMIT",
        "driver",
        "driver_fact",
        "SyncRep COMMIT future drop no CancelRequest",
    ),
    Requirement(
        "SQLX_TIMEOUT_COMMIT",
        "driver",
        "driver_fact",
        "Tokio COMMIT timeout no CancelRequest",
    ),
    Requirement(
        "SQLX_CANCEL_DETECTOR",
        "driver",
        "driver_fact",
        "deliberate wire cancel is detected positive control",
    ),
    Requirement(
        "PLAN_GENERIC",
        "partition-plans",
        "postgres_fact",
        "actual relation/index OIDs establish generic pruned-leaf locking",
    ),
    Requirement(
        "PLAN_CUSTOM",
        "partition-plans",
        "postgres_fact",
        "actual relation/index OIDs establish force_custom pruning",
    ),
    Requirement(
        "DDL_CREATE",
        "partition-ddl",
        "postgres_fact",
        "partition creation conflict bounded by lock_timeout then retry",
    ),
    Requirement(
        "DDL_ATTACH",
        "partition-ddl",
        "postgres_fact",
        "standalone creation and attach timings under active insert",
    ),
    Requirement(
        "DDL_DETACH",
        "partition-ddl",
        "postgres_fact",
        "ordinary and concurrent detach bounded failure/retry",
    ),
    Requirement(
        "DDL_ARRIVING_INSERT",
        "partition-arriving-inserts",
        "postgres_fact",
        "actual INSERT arriving during held/queued DDL completes bounded",
    ),
    Requirement(
        "DETACH_PHASE2",
        "partition-detach",
        "postgres_fact",
        "phase2 pending/wait observed without xid, independent xids generated",
    ),
    Requirement(
        "DETACH_FINALIZE",
        "partition-detach",
        "postgres_fact",
        "interrupt after pending commit persists; FINALIZE retains data",
    ),
    Requirement(
        "REAPER_MAINT",
        "guard-reaper",
        "prototype_policy",
        "real target maintenance xid >20s terminated by 1s poll, rollback and retry",
    ),
    Requirement(
        "REAPER_INGEST",
        "guard-reaper",
        "prototype_policy",
        "real ingest SyncRep waiter terminated >20s",
    ),
    Requirement(
        "REAPER_NEGATIVES",
        "guard-reaper",
        "prototype_policy",
        "young, unrelated and no-xid negative controls survive",
    ),
    Requirement(
        "GUARD_PRIVILEGES",
        "guard-permissions",
        "postgres_fact",
        "non-superuser monitor/signal/scoped ALTER SYSTEM and negative grants",
    ),
    Requirement(
        "GUARD_SIGNAL_RISK",
        "guard-permissions",
        "postgres_fact",
        "broad signaling unrelated non-superuser accepted risk measured",
    ),
    Requirement(
        "CACHE_COLD",
        "cache",
        "prototype_policy",
        "real unknown401, error/timeout cold miss503",
    ),
    Requirement(
        "CACHE_REVOCATION",
        "cache",
        "prototype_policy",
        "real60s boundary from query SEND with actual revoke COMMIT",
    ),
    Requirement(
        "CACHE_BODY_RECHECK",
        "cache",
        "prototype_policy",
        "preflight before expiry and received_at after expiry ->401",
    ),
    Requirement(
        "CACHE_OUTAGE",
        "cache",
        "prototype_policy",
        "separate CP stopped, expired backend and cold miss503, journal healthy",
    ),
    Requirement(
        "PROMOTE_FENCE",
        "promote",
        "postgres_fact",
        "own old primary fenced before real promote and resource restart",
    ),
    Requirement(
        "PROMOTE_SEQUENCE",
        "promote",
        "postgres_fact",
        "epoch and literal last_value+1e9 before new write, actual new timeline",
    ),
    Requirement(
        "PROMOTE_REPLAY",
        "promote-replay-policy",
        "prototype_policy",
        "offline replay on recordedPGsuffix with independentCH/ledger acceptedidentity maps; actual downstream NOT_TESTED owner3-07",
    ),
    Requirement(
        "PROMOTE_MISSING_CURSOR",
        "promote",
        "prototype_policy",
        "missing exact cursor row -> no first-cycle partition cutoff",
    ),
    Requirement(
        "LSN_DUPLICATE",
        "lsn-barriers",
        "prototype_policy",
        "actual flush<L ->2s503, release ->success",
    ),
    Requirement(
        "LSN_WORKER",
        "lsn-barriers",
        "prototype_policy",
        "no fake sink write before actual flush catches L",
    ),
    Requirement(
        "LSN_PRIVILEGES",
        "privilege-audit",
        "postgres_fact",
        "real LOGIN helper calls, restricted stats, DEFINER owner and TEMP",
    ),
    Requirement(
        "LSN_NULL",
        "lsn-barriers",
        "prototype_policy",
        "NULL standby does not satisfy barrier",
    ),
    Requirement(
        "LSN_DEGRADED",
        "lsn-barriers",
        "prototype_policy",
        "executed explicit degraded branch bypasses lagged flush",
    ),
    Requirement(
        "WORKER_WATERMARK",
        "watermark",
        "prototype_policy",
        "unrelated early xid stalls h/watermark, release processes all before advance",
    ),
    Requirement(
        "GUARD_STOPPED",
        "guard-stopped",
        "prototype_policy",
        "actual stopped guard, healthy success, full pool deadlines503, no downgrade, recovery",
    ),
    Requirement(
        "STATS_INHERITANCE",
        "statistics",
        "postgres_fact",
        "inspect CREATE PARTITION OF and ATTACH attstattarget",
    ),
    Requirement(
        "STATS_EXISTING",
        "statistics",
        "postgres_fact",
        "real pg_statistic canary before zero and after ANALYZE all stainherit variants",
    ),
    Requirement(
        "STATS_FRESH",
        "statistics",
        "postgres_fact",
        "zero from creation leaf and parent recursive ANALYZE",
    ),
    Requirement(
        "BENCH_SEED",
        "seed",
        "postgres_fact",
        "13.824M event+4.8384M business keys, real bytes<6GiB",
    ),
    Requirement(
        "BENCH_BATCH1",
        "benchmark-strict-hourly-b1-measured",
        "prototype_policy",
        "1000 offeredEPS batch1 warm60+measured60, no loss/error, lookup20ms/path200ms",
    ),
    Requirement(
        "BENCH_BATCH10",
        "benchmark-strict-hourly-b10-measured",
        "prototype_policy",
        "1000 offeredEPS batch10 warm60+measured60, no loss/error, lookup20ms/path200ms",
    ),
    Requirement(
        "BENCH_BATCH100",
        "benchmark-strict-hourly-b100-measured",
        "prototype_policy",
        "1000 offeredEPS batch100 warm60+measured300, no loss/error, lookup20ms/path200ms",
    ),
    Requirement(
        "BENCH_4H",
        "benchmark-strict-4h-summary",
        "prototype_policy",
        "comparable4h after hourly lookup failure, hourly failure preserved",
    ),
    Requirement(
        "BENCH_4H_BATCH1",
        "benchmark-strict-4h-b1-measured",
        "prototype_policy",
        "same frozen strict binary/config batch1 comparison",
    ),
    Requirement(
        "BENCH_4H_BATCH10",
        "benchmark-strict-4h-b10-measured",
        "prototype_policy",
        "same frozen strict binary/config batch10 comparison",
    ),
    Requirement(
        "BENCH_4H_BATCH100",
        "benchmark-strict-4h-b100-measured",
        "prototype_policy",
        "same frozen strict binary/config batch100 comparison",
    ),
    Requirement(
        "BENCH_SCHEMA",
        "benchmark-diagnosis",
        "postgres_fact",
        "all4h leafindexes valid andready, stats0, bounded exactshapeplans/IO audit",
    ),
    Requirement(
        "CLEANUP",
        "cleanup",
        "prototype_policy",
        "onlyowncontainers/network/volumes removed andnone remaining",
    ),
    Requirement(
        "BENCH_LOCK_CAPACITY",
        "lock-capacity",
        "postgres_fact",
        "48 overlapping real writers each100event+100businessx2kids and actual shared locks",
    ),
)


def manifest() -> list[dict[str, str]]:
    return [vars(requirement) for requirement in REQUIREMENTS]


if __name__ == "__main__":
    print(json.dumps(manifest(), indent=2))
