# e2e-golden (3-07)

The golden cases of `docs/contracts/fixtures/golden/` driven through the real chain:
ingestion HTTP → journal on PostgreSQL → `run_once` worker → ClickHouse → day builder → query API.

```
bash scripts/ci.sh --only e2e-golden          # the CI step (deferred, see scripts/ci/lib.sh)
python3 -I tests/e2e-golden/run.py             # the same, by hand
python3 -I tests/e2e-golden/run.py --keep      # leave the containers up and print their env
```

`run.py` owns its containers and removes them, `--keep` aside: a two-node journal (a primary on
`journal-clock.Dockerfile`, whose clock the harness freezes, and a synchronous standby), a
control-plane PostgreSQL and a ClickHouse with the repository's `config/clickhouse` files. The
worker loads the deletion registry and live projects from that control plane, as the worker job
does. Every case
gets fresh journal and control-plane databases; ClickHouse tables are emptied between cases.

With `--keep`, `METRILARK_E2E_ONLY=08,29` runs a subset of the cases (property cases by their
`p<seed>-` names). A subset never passes.

## What is compared

- every report: the whole response with its status, without `generated_at`; an `Error` body without
  `message` and `request_id`;
- every ingest answer, and the raw rows of accepted events (flags, UA classes, visitor aliases);
- `expected.usage` of every part, whole, against two sources by environment and UTC month
  (3-07 S2): the usage ledger (`usage_ledger`, `usage_open`, `late` and `correction` adjustments),
  caught up by the product ledger cycle under `ledger_journal`/`ledger_writer` before every report
  and at the end; and `journal.quota_usage` of the case's budget sampler, read once the sampler has
  counted each month's last input (the sampler later drops hours older than 62 days, which is
  retention). The harness seeds `ledger_cursor` at the journal's bottom: no product step creates it
  before 4-07;
- case 12 (`12-replay.json`, 3-07 S3) on every case: each input is sent again right after itself with
  the same `received_at`, and the second answer must be the procedure's (`accepted` → `duplicate`
  with the original `accepted_at` where the format has one, every other result unchanged); every
  worker cycle first writes a 100-row packet to ClickHouse and stops before the journal CAS
  (`durable_ch_before_cas`), then commits a 7-row packet from the same cursor, so every accepted
  event reaches raw at least twice in two slicings (checked by the physical copies); raw `FINAL`
  holds one row per accepted identity with `ver = INT64_MAX − journal_seq`; in 24, 35 and 52 the
  «wrong MAX» control drops an older raw partition and requires the restart from the MAX of the
  surviving raw positions to miss exactly the lost rows. A full journal replay from the start is
  not run: the worker cannot commit below the processing highwater (3-07 report, S3);
- crash injections (ADR-0006 «Проверка», 3-07 S4) on the product paths that exist, judged by the same
  golden reports: before every commit the worker writes a packet to ClickHouse and stops before the
  journal CAS after raw, after quarantine and dirty days, or after the checkpoint, in turn (п. 2);
  in every catch-up the day builder is armed to crash before, in the middle of or after
  `REPLACE PARTITION` (product hook `metrilark_processing::builder::crash`, compiled only with
  `test-hooks`), leaving its scratch tables, then runs again until it builds nothing (п. 5); every
  report is asked under `SYSTEM STOP MERGES`, then again after `OPTIMIZE … FINAL` of raw and staging,
  and both answers must be equal (п. 7); at the end of a case three days pass without input, the
  worker commits nothing yet reaches `processed_until`, and every raw day is built (п. 13); the
  ledger is armed to crash inside the transaction that writes usage and its cursor, or after its
  commit before the journal mirror (product hook `metrilark_metering::crash`, `test-hooks` only),
  and `expected.usage` judges what it counted. TTL merges stay stopped throughout: the fixtures'
  dates lie behind the server clock. A real SIGKILL of the worker process and a crash between the
  partitions of one INSERT are not injected (3-07 report, S4). Each pre-CAS stop is checked against
  its boundary (no quarantine, dirty day or checkpoint after `Raw`; dirty days but no checkpoint after
  `BeforeCheckpoint`; one checkpoint after `Checkpoint`), the rotations of stops and crashes carry
  over from case to case, and the run fails unless every stop and crash point fired at least once;
- `days[]`: every (environment, analytic date) with `events_raw` rows has a `dirty_days` row, every
  such day closed two days before the case's last moment is built into `agg_day` by a build that
  covered its latest dirty cursor, and no other day is dirty or built. Staging environments and
  diagnostics (`events_raw_staging`) are not built into aggregates; their reports read raw
  (ADR-0006 §6, coordinator decision 2026-12-09);
- runtime injections (ADR-0006 «Проверка», 3-07 S5, `faults_runtime*.rs`): in `16-populations` the
  first catch-up writes its packet to ClickHouse again and again while the server is restarted with
  `docker restart -t 0`; the write must fail as a temporary error (packet retry, nothing
  quarantined), the cursor must not move and the startup gate must find ClickHouse clean (п. 3). In
  `24-dst-comparison`, right after the catch-up of its last report, every raw part holding rows after
  the overlap checkpoint (the newest checkpoint 10 min before the newest one) is torn on disk and the
  server restarted: ClickHouse detaches them as broken, the product startup gate refuses to start with
  exactly that checkpoint as its plan, and the journal read from the plan returns every lost row
  (пп. 3, 6). The harness writes those rows again with the product mapping and writer (the restore
  replay is 4-07), and the case's golden reports judge the result. Every case with one project and no
  timezone history gets a twin project in the same organization: before each report it receives the
  case's raw rows and dirty days with only the project and environment ids replaced (same `event_id`,
  `visitor_id`, `accepted_at`), and is built by the product day builder; the case's own reports must
  still equal golden, the twin must answer each of them exactly as the case's project did, ids
  replaced, and hold the same raw rows at the end (п. 10). In `51` and `53` every compared report is
  asked again with every `agg_day` marker aged to `metrics_v` 0: the answer must equal the first one
  plus `legacy_metrics_v_days` of the frozen days with a marker; after the day builder every day
  within raw is at the current version again (п. 12). The ADR items that need a runtime of 4-06, 4-07
  or 5-03 are `NOT_TESTED` rows with their reason and owner (`faults_runtime::NOT_TESTED`). The stand
  keeps TTL merges off across restarts (`clickhouse-ttl.xml`, mounted by `run.py` only);
- random streams against the reference model (3-07 S6, `property.py`, `property.rs`): `run.py` runs
  `property.py` with a fixed seed and count (printed), which writes golden-format cases over DST days,
  :30/:45 zones, local midnight, a timezone switch, late events and clock skew, with `expected` from
  `refingest`/`refmodel`/`refreport`. Each goes through the same chain and is compared whole; none may
  be skipped. Realtime is not generated (known divergence S6-2);
- journal records of N−1 and N (3-07 S7, ADR-0006 «Проверка» п. 9, `compat.rs`):
  `compat/journal-n1.json` freezes up to two journal records per record shape with the RowBinary row
  (or mapping error) the worker made of each. Offline, the worker maps every frozen record to the same
  bytes; per golden case the journal records written now equal the frozen ones but for their journal
  position, every raw row is the mapping of its record, and ClickHouse returns the mapping's exact
  RowBinary bytes for one record of each shape; every shape met live must be frozen. Freeze again with
  `METRILARK_E2E_FREEZE_JOURNAL=<path>` (never a pass) only with a release label.

- 3-10 operations without a golden case of their own (3-07 S8): every golden report of a kind
  `getRangeEstimate` covers (overview, timeseries, breakdown, goals, funnel) is asked again as an
  estimate with the same query at the same moment (`estimate.rs`); a report answered 200 needs
  `allowed: true`, a report refused by a limit needs `allowed: false` with its code as
  `limit_reason` and its `allowed_period`, any other refusal the same `Error`. No golden case pins
  `ingest_outcome_flushed_at`, so every portfolio report is asked again with the outcome flush exactly
  180 s before M (golden answer) and 1 µs earlier (golden answer, every project
  `check_unavailable`), then the flush returns to M (`collection.rs`). The run fails unless an allowed
  and a limited estimate and a stale-flush portfolio were compared.

Every golden report is compared (3-10 S9 served the last pending ones, the filtered reports); the
run prints the passed and failed totals, then the number of `NOT_TESTED` rows. Offline,
`offline::every_filter_echo_is_the_servers` parses each filtered report's query as the server does
and checks the canonical `data.filters` it echoes.

## Settings (coordinator, 2026-12-09)

These keep the harness from failing on its own load. They do not change what is compared.

| Setting | Why |
|---|---|
| Inputs paced under 600 events/s, burst 0.9 s (`GLOBAL_EVENTS_PER_SEC`) | The per-instance ingestion ceiling (ADR-0004) is 600 events/s. Golden inputs model no rate limits, so the harness never sends faster than one instance admits. |
| 429 retried after its `Retry-After`, up to 120 waits per input (`RATE_RETRIES`) | A case with many inputs for one project hits a local rate limit (429 `rate_limited`); the retry is what a client does. The run log prints the waits per case. |
| No retry of 503 | A 503 is a defect of the chain or of the pacing, never waited out. |
| Journal primary `wal_sender_timeout=0` | A frozen clock that jumps forward would end every walsender; the standby then misses the worker's LSN barrier. |
| Journal primary `jit=off` | JIT compilation under libfaketime spun at 100 % CPU. |
| Journal primary preloads `realwait.so` ahead of libfaketime | libfaketime reads the real clock in a signal handler that interrupts one of its wrapped waits. A backend idle in a transaction waits for its client in `epoll_wait`, so PostgreSQL's SIGALRM handler saw a deadline set on the frozen past clock as days overdue and ended the session on `idle_in_transaction_session_timeout` (10 s, unchanged) after milliseconds. `run.py` checks at start that 3 s idle under a 1 s timeout survives a frozen clock and that an hour's jump of that clock still ends the transaction. |
| Day builder rerun until it builds nothing, at most 20 runs (`BUILDER_RUNS`) | One run builds at most 64 days. A run that builds nothing but reports closed dirty days left for later (`days_deferred`, lock, pause) fails the case. |
