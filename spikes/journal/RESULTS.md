# Journal spike results

Gate: **ADR_REVIEW_REQUIRED**. 55 valid observations; no missing/skip. Runtime contradictions are retained. PROMOTE_REPLAY is corrected offline policy on captured suffix only; actual downstream accepted-identity restore/dedup is **NOT_TESTED**, owner3-07, and remains a separate coverage gap.

| ID | Kind | Result | Evidence |
| --- | --- | --- | --- |
| SYNC_VISIBILITY | postgres_fact | PASS | [first-sync](evidence/first-sync.json) |
| SYNC_XMIN | postgres_fact | PASS | [first-sync](evidence/first-sync.json) |
| SYNC_STATEMENT_TIMEOUT | postgres_fact | CONTRADICTED | [sync-statement_timeout](evidence/sync-statement_timeout.json) |
| SYNC_CANCEL | postgres_fact | PASS | [sync-cancel](evidence/sync-cancel.json) |
| SYNC_TERMINATE | postgres_fact | PASS | [sync-terminate](evidence/sync-terminate.json) |
| SYNC_TRANSACTION_TIMEOUT | postgres_fact | PASS | [sync-transaction_timeout](evidence/sync-transaction_timeout.json) |
| GUARD_RELOAD | postgres_fact | PASS | [sync-reload](evidence/sync-reload.json) |
| GUARD_AUTO_RELOAD | prototype_policy | PASS | [guard-auto-reload](evidence/guard-auto-reload.json) |
| SQLX_DROP_QUERY | driver_fact | PASS | [driver](evidence/driver.json) |
| SQLX_TIMEOUT_QUERY | driver_fact | PASS | [driver](evidence/driver.json) |
| SQLX_DROP_COMMIT | driver_fact | PASS | [driver](evidence/driver.json) |
| SQLX_TIMEOUT_COMMIT | driver_fact | PASS | [driver](evidence/driver.json) |
| SQLX_CANCEL_DETECTOR | driver_fact | PASS | [driver](evidence/driver.json) |
| PLAN_GENERIC | postgres_fact | PASS | [partition-plans](evidence/partition-plans.json) |
| PLAN_CUSTOM | postgres_fact | PASS | [partition-plans](evidence/partition-plans.json) |
| DDL_CREATE | postgres_fact | PASS | [partition-ddl](evidence/partition-ddl.json) |
| DDL_ATTACH | postgres_fact | PASS | [partition-ddl](evidence/partition-ddl.json) |
| DDL_DETACH | postgres_fact | PASS | [partition-ddl](evidence/partition-ddl.json) |
| DDL_ARRIVING_INSERT | postgres_fact | PASS | [partition-arriving-inserts](evidence/partition-arriving-inserts.json) |
| DETACH_PHASE2 | postgres_fact | PASS | [partition-detach](evidence/partition-detach.json) |
| DETACH_FINALIZE | postgres_fact | PASS | [partition-detach](evidence/partition-detach.json) |
| REAPER_MAINT | prototype_policy | PASS | [guard-reaper](evidence/guard-reaper.json) |
| REAPER_INGEST | prototype_policy | PASS | [guard-reaper](evidence/guard-reaper.json) |
| REAPER_NEGATIVES | prototype_policy | PASS | [guard-reaper](evidence/guard-reaper.json) |
| GUARD_PRIVILEGES | postgres_fact | PASS | [guard-permissions](evidence/guard-permissions.json) |
| GUARD_SIGNAL_RISK | postgres_fact | PASS | [guard-permissions](evidence/guard-permissions.json) |
| CACHE_COLD | prototype_policy | PASS | [cache](evidence/cache.json) |
| CACHE_REVOCATION | prototype_policy | PASS | [cache](evidence/cache.json) |
| CACHE_BODY_RECHECK | prototype_policy | PASS | [cache](evidence/cache.json) |
| CACHE_OUTAGE | prototype_policy | PASS | [cache](evidence/cache.json) |
| PROMOTE_FENCE | postgres_fact | PASS | [promote](evidence/promote.json) |
| PROMOTE_SEQUENCE | postgres_fact | PASS | [promote](evidence/promote.json) |
| PROMOTE_REPLAY | prototype_policy | PASS | [promote-replay-policy](evidence/promote-replay-policy.json) |
| PROMOTE_MISSING_CURSOR | prototype_policy | PASS | [promote](evidence/promote.json) |
| LSN_DUPLICATE | prototype_policy | PASS | [lsn-barriers](evidence/lsn-barriers.json) |
| LSN_WORKER | prototype_policy | PASS | [lsn-barriers](evidence/lsn-barriers.json) |
| LSN_PRIVILEGES | postgres_fact | PASS | [privilege-audit](evidence/privilege-audit.json) |
| LSN_NULL | prototype_policy | PASS | [lsn-barriers](evidence/lsn-barriers.json) |
| LSN_DEGRADED | prototype_policy | PASS | [lsn-barriers](evidence/lsn-barriers.json) |
| WORKER_WATERMARK | prototype_policy | PASS | [watermark](evidence/watermark.json) |
| GUARD_STOPPED | prototype_policy | PASS | [guard-stopped](evidence/guard-stopped.json) |
| STATS_INHERITANCE | postgres_fact | PASS | [statistics](evidence/statistics.json) |
| STATS_EXISTING | postgres_fact | PASS | [statistics](evidence/statistics.json) |
| STATS_FRESH | postgres_fact | PASS | [statistics](evidence/statistics.json) |
| BENCH_SEED | postgres_fact | PASS | [seed](evidence/seed.json) |
| BENCH_BATCH1 | prototype_policy | CONTRADICTED | [benchmark-strict-hourly-b1-measured](evidence/benchmark-strict-hourly-b1-measured.json) |
| BENCH_BATCH10 | prototype_policy | CONTRADICTED | [benchmark-strict-hourly-b10-measured](evidence/benchmark-strict-hourly-b10-measured.json) |
| BENCH_BATCH100 | prototype_policy | CONTRADICTED | [benchmark-strict-hourly-b100-measured](evidence/benchmark-strict-hourly-b100-measured.json) |
| BENCH_4H | prototype_policy | PASS | [benchmark-strict-4h-summary](evidence/benchmark-strict-4h-summary.json) |
| BENCH_4H_BATCH1 | prototype_policy | PASS | [benchmark-strict-4h-b1-measured](evidence/benchmark-strict-4h-b1-measured.json) |
| BENCH_4H_BATCH10 | prototype_policy | CONTRADICTED | [benchmark-strict-4h-b10-measured](evidence/benchmark-strict-4h-b10-measured.json) |
| BENCH_4H_BATCH100 | prototype_policy | CONTRADICTED | [benchmark-strict-4h-b100-measured](evidence/benchmark-strict-4h-b100-measured.json) |
| BENCH_SCHEMA | postgres_fact | PASS | [benchmark-diagnosis](evidence/benchmark-diagnosis.json) |
| CLEANUP | prototype_policy | PASS | [cleanup](evidence/cleanup.json) |
| BENCH_LOCK_CAPACITY | postgres_fact | PASS | [lock-capacity](evidence/lock-capacity.json) |

## Strict matched profile counters

| Topology | Batch | Requests | Offered EPS | Success events | Rejected | Unresolved | Success EPS window | Success EPS with drain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| hourly | 1 | 60000 | 1000 | 25687 | 34313 | 0 | 415.316667 | 414.310030 |
| hourly | 10 | 6000 | 1000 | 60000 | 0 | 0 | 999.000000 | 999.474509 |
| hourly | 100 | 3000 | 1000 | 300000 | 0 | 0 | 1000.000000 | 1000.129183 |
| 4h | 1 | 60000 | 1000 | 60000 | 0 | 0 | 999.866667 | 999.907821 |
| 4h | 10 | 6000 | 1000 | 60000 | 0 | 0 | 991.833333 | 993.008148 |
| 4h | 100 | 3000 | 1000 | 300000 | 0 | 0 | 1000.000000 | 1000.211876 |

## Latency milliseconds

Stage quantiles exclude unexecuted lookup stages. All-outcome latency includes rejects; ACK latency includes only successful ACKs. Full queue/pool/advisory/insert/COMMIT metrics and sampled raw traces remain in linked JSON.

| Topology | Batch | Metric | Sample count | p50 | p95 | p99 | max |
| --- | --- | --- | --- | --- | --- | --- | --- |
| hourly | 1 | lookup | 25687 | 37.367625 | 135.806292 | 230.259666 | 657.932125 |
| hourly | 1 | all scheduled→result | 60000 | 2000.383334 | 2081.907667 | 2159.656750 | 2543.865959 |
| hourly | 1 | successful ACK | 25687 | 2017.359834 | 2123.458834 | 2207.385875 | 2543.865959 |
| hourly | 10 | lookup | 6000 | 42.969833 | 98.024083 | 189.557416 | 352.072125 |
| hourly | 10 | all scheduled→result | 6000 | 49.427583 | 107.478458 | 201.461916 | 418.959750 |
| hourly | 10 | successful ACK | 6000 | 49.427583 | 107.478458 | 201.461916 | 418.959750 |
| hourly | 100 | lookup | 3000 | 40.555875 | 54.467042 | 63.239292 | 78.893750 |
| hourly | 100 | all scheduled→result | 3000 | 49.236584 | 64.119667 | 73.847959 | 91.158875 |
| hourly | 100 | successful ACK | 3000 | 49.236584 | 64.119667 | 73.847959 | 91.158875 |
| 4h | 1 | lookup | 60000 | 1.623250 | 6.029666 | 14.173458 | 120.374417 |
| 4h | 1 | all scheduled→result | 60000 | 6.426542 | 16.616500 | 36.931958 | 163.886750 |
| 4h | 1 | successful ACK | 60000 | 6.426542 | 16.616500 | 36.931958 | 163.886750 |
| 4h | 10 | lookup | 6000 | 5.580542 | 212.211250 | 435.356125 | 732.460166 |
| 4h | 10 | all scheduled→result | 6000 | 10.104792 | 339.972208 | 583.049458 | 844.041000 |
| 4h | 10 | successful ACK | 6000 | 10.104792 | 339.972208 | 583.049458 | 844.041000 |
| 4h | 100 | lookup | 3000 | 25.150791 | 32.563917 | 41.484916 | 65.047459 |
| 4h | 100 | all scheduled→result | 3000 | 33.318625 | 43.185875 | 53.738042 | 79.909458 |
| 4h | 100 | successful ACK | 3000 | 33.318625 | 43.185875 | 53.738042 | 79.909458 |

## Exact measured run boundaries

| Topology | Batch | Start UTC | End UTC | Artifact |
| --- | --- | --- | --- | --- |
| hourly | 1 | 2026-11-12T18:07:25.462517+00:00 | 2026-11-12T18:08:28.576736+00:00 | [benchmark-strict-hourly-b1-measured](evidence/benchmark-strict-hourly-b1-measured.json) |
| hourly | 10 | 2026-11-12T18:09:30.276687+00:00 | 2026-11-12T18:10:30.523186+00:00 | [benchmark-strict-hourly-b10-measured](evidence/benchmark-strict-hourly-b10-measured.json) |
| hourly | 100 | 2026-11-12T18:11:31.304034+00:00 | 2026-11-12T18:16:32.133415+00:00 | [benchmark-strict-hourly-b100-measured](evidence/benchmark-strict-hourly-b100-measured.json) |
| 4h | 1 | 2026-11-12T18:20:33.886055+00:00 | 2026-11-12T18:21:34.957127+00:00 | [benchmark-strict-4h-b1-measured](evidence/benchmark-strict-4h-b1-measured.json) |
| 4h | 10 | 2026-11-12T18:22:35.691921+00:00 | 2026-11-12T18:23:36.834926+00:00 | [benchmark-strict-4h-b10-measured](evidence/benchmark-strict-4h-b10-measured.json) |
| 4h | 100 | 2026-11-12T18:24:39.929119+00:00 | 2026-11-12T18:29:40.845257+00:00 | [benchmark-strict-4h-b100-measured](evidence/benchmark-strict-4h-b100-measured.json) |
