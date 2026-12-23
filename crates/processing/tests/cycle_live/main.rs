//! E4/E5 live checks for 3-02 (CH crash-boundary + full run_once journal+CH).
//!
//! - CH-only crash replay: self-applies ClickHouse schema (standalone
//!   `scripts/ci.sh --only integration`).
//! - Full `run_once` journal+CH: driven by `journal_processing.py` with
//!   `METRILARK_S4_JOURNAL_*` (disposable journal fixture) plus compose CH.
//! - Fail-closed: when this ignored test is selected without
//!   `METRILARK_S4_JOURNAL_*`, it panics (no silent SKIP/return).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod journal_pg_fixture;
mod leader;
mod replay;
mod restart;

use chrono::{TimeZone, Utc};
use clickhouse::Client;
use journal_pg_fixture::{
    connect_role, insert_fixture_event, meta_ids, read_pg_state, recent_event_day,
    s4_journal_configured,
};
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::checkpoint::{CheckpointOrigin, IngestCheckpoint};
use metrilark_processing::write::{AnalyticsWriter, RawInsertFault, WriteBatch, WriteStopAfter};
use metrilark_processing::{
    BatchProfile, CycleDeps, ExposureMode, InFlightGate, MAX_IN_FLIGHT, PacketAccumulator,
    RegistrySnapshot, RestartTracker, WATERMARK_LAG, WatermarkRing, durable_ch_before_cas,
    run_once,
};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn env_map() -> HashMap<String, String> {
    std::env::vars().collect()
}

async fn ensure_clickhouse_schema() {
    let settings = Settings::load_from(EnvSource::Map(env_map())).expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");
}

fn worker_client() -> Client {
    let url = std::env::var("METRILARK__CLICKHOUSE__URL").expect("url");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let password = std::env::var("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
        .or_else(|_| std::env::var("METRILARK__CLICKHOUSE__PASSWORD"))
        .expect("worker password");
    let timeout = BatchProfile::default().ch_timeout.as_secs().to_string();
    Client::default()
        .with_url(url)
        .with_user("worker")
        .with_password(password)
        .with_database(database)
        .with_setting("receive_timeout", timeout.clone())
        .with_setting("send_timeout", timeout)
}

fn admin_client() -> Client {
    let url = std::env::var("METRILARK__CLICKHOUSE__URL").expect("url");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let user = std::env::var("METRILARK__CLICKHOUSE__USER").unwrap_or_else(|_| "metrilark".into());
    let password = std::env::var("METRILARK__CLICKHOUSE__PASSWORD").expect("ch password");
    Client::default()
        .with_url(url)
        .with_user(user)
        .with_password(password)
        .with_database(database)
}

/// `ingest_checkpoint` is MergeTree (not Replacing): replay appends rows.
async fn checkpoint_stats(
    reader: &Client,
    origin: CheckpointOrigin,
    stream: &str,
) -> (u64, Option<u64>, Option<i64>) {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
        journal_txid: Option<u64>,
        journal_seq: Option<i64>,
    }
    let row = reader
        .query(
            "SELECT count() AS n, \
                    argMax(journal_txid, written_at) AS journal_txid, \
                    argMax(journal_seq, written_at) AS journal_seq \
             FROM ingest_checkpoint \
             WHERE dataset_id = {dataset:UUID} AND activation_id = {activation:UUID} \
             AND stream = {stream:String}",
        )
        .param("dataset", origin.dataset_id)
        .param("activation", origin.activation_id)
        .param("stream", stream)
        .fetch_one::<Row>()
        .await
        .expect("checkpoint stats");
    (row.n, row.journal_txid, row.journal_seq)
}

async fn raw_final_count(reader: &Client, event_prefix: &str) -> u64 {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    reader
        .query(
            "SELECT count() AS n FROM events_raw FINAL \
             WHERE startsWith(event_id, {prefix:String})",
        )
        .param("prefix", event_prefix)
        .fetch_one::<Row>()
        .await
        .expect("raw FINAL")
        .n
}

/// `dirty_days` rows of the fixture project-day carrying one cursor.
async fn dirty_day_rows(reader: &Client, day: chrono::NaiveDate, txid: u64, seq: i64) -> u64 {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    reader
        .query(
            "SELECT count() AS n FROM dirty_days \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
             AND analytic_date = {day:Date} AND journal_txid = {txid:UInt64} \
             AND journal_seq = {seq:Int64}",
        )
        .param(
            "project",
            Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_0001),
        )
        .param(
            "environment",
            Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0001),
        )
        .param("day", day.to_string())
        .param("txid", txid)
        .param("seq", seq)
        .fetch_one::<Row>()
        .await
        .expect("dirty_days")
        .n
}

async fn raw_final_sum_ver(reader: &Client, event_prefix: &str) -> u64 {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        s: u64,
    }
    reader
        .query(
            "SELECT coalesce(sum(ver), 0) AS s FROM events_raw FINAL \
             WHERE startsWith(event_id, {prefix:String})",
        )
        .param("prefix", event_prefix)
        .fetch_one::<Row>()
        .await
        .expect("raw FINAL sum(ver)")
        .s
}

fn require_s4_journal() {
    assert!(
        s4_journal_configured(),
        "cycle_live: METRILARK_S4_JOURNAL_* required when this ignored test runs (fail-closed; no silent skip)"
    );
}

fn empty_registry() -> RegistrySnapshot {
    RegistrySnapshot::default()
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn crash_between_checkpoint_and_cas_replay_keeps_sums() {
    ensure_clickhouse_schema().await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let origin = CheckpointOrigin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
    };
    let stream = format!("e4-crash-{}", origin.dataset_id);
    let written = Utc.with_ymd_and_hms(2030, 6, 1, 12, 0, 0).unwrap();
    let processed = written - chrono::Duration::from_std(WATERMARK_LAG).unwrap();
    let checkpoint =
        IngestCheckpoint::bootstrap_bottom(origin, stream.clone(), 1, processed, written).unwrap();

    let batch = WriteBatch {
        checkpoint: Some(checkpoint.clone()),
        ..WriteBatch::default()
    };
    writer.write_batch(&batch).await.expect("ch write 1");
    let (n1, tx1, seq1) = checkpoint_stats(&reader, origin, &stream).await;
    assert_eq!(n1, 1, "exactly one checkpoint row after first write");
    assert_eq!(tx1, None);
    assert_eq!(seq1, None);

    writer.write_batch(&batch).await.expect("ch write 2");
    let (n2, tx2, seq2) = checkpoint_stats(&reader, origin, &stream).await;
    assert_eq!(n2, 2, "exact two physical appends after crash replay");
    assert_eq!(
        (tx2, seq2),
        (None, None),
        "latest logical position unchanged"
    );
    assert_eq!(checkpoint.journal_txid, None);
    assert_eq!(checkpoint.journal_seq, None);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn batch_profile_and_backpressure_match_adr() {
    let profile = BatchProfile::default().validated().unwrap();
    assert_eq!(profile.max_in_flight, MAX_IN_FLIGHT);
    let gate = InFlightGate::new(profile);
    let a = gate.try_acquire().unwrap();
    let b = gate.try_acquire().unwrap();
    assert!(gate.try_acquire().is_none());
    drop(a);
    drop(b);

    let mut acc = PacketAccumulator::new(profile);
    let t0 = Instant::now();
    assert!(!acc.push(1, t0));
    assert!(acc.should_flush(t0 + Duration::from_secs(2)));
    assert!(acc.should_flush(t0 + Duration::from_secs(5)));

    let mut ring = WatermarkRing::new();
    let t = Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 31).unwrap();
    let until = ring.observe(t, 10, 10, None);
    assert_eq!(until, t - chrono::Duration::seconds(31));
}

#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn run_once_journal_ch_bottom_empty_advance_and_crash_replay() {
    require_s4_journal();
    ensure_clickhouse_schema().await;

    let mut admin = connect_role("postgres").await;
    let mut worker = connect_role("worker_reader").await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let profile = BatchProfile::default().validated().unwrap();
    let gate = InFlightGate::new(profile);
    let registry = empty_registry();
    let mut watermark = WatermarkRing::new();
    let mut last_checkpoint_at: Option<Instant> = None;
    let stream = format!("s4-cycle-{}", Uuid::new_v4());
    // Disposable journal-schema has no sync standby → publish degradation.
    let degraded = Some(true);

    {
        let receipt = run_once(CycleDeps {
            journal: &mut worker,
            writer: &writer,
            profile,
            stream: &stream,
            degraded,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut watermark,
            last_checkpoint_at: &mut last_checkpoint_at,
            gate: &gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("empty run_once");
        assert_eq!(receipt.mode, ExposureMode::Empty);
        assert!(receipt.checkpoint_written);
        assert_eq!(receipt.row_count, 0);
        let (dataset_id, activation_id) = meta_ids(&mut admin).await;
        let origin = CheckpointOrigin {
            dataset_id,
            activation_id,
        };
        let (n, tx, seq) = checkpoint_stats(&reader, origin, &stream).await;
        assert_eq!(n, 1);
        assert_eq!(tx, None);
        assert_eq!(seq, None);
    }

    let org = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_000a);
    // Two days ago, not a pinned date: the raw rows read below must outlive
    // the events_raw TTL (13 months) whenever this runs.
    let accepted = recent_event_day(&mut admin, 2).await + chrono::Duration::minutes(10);
    let (txid1, seq1, bytes1) = insert_fixture_event(&mut admin, org, "adv-1", accepted).await;
    let (txid2, seq2, bytes2) = insert_fixture_event(
        &mut admin,
        org,
        "adv-2",
        accepted + chrono::Duration::seconds(1),
    )
    .await;
    let expected_org_bytes = i64::from(bytes1) + i64::from(bytes2);
    let event_prefix = "s4-adv-";
    let day = accepted.date_naive();
    let dirty_before = dirty_day_rows(&reader, day, txid2, seq2).await;

    {
        let before = read_pg_state(&mut admin).await;
        durable_ch_before_cas(CycleDeps {
            journal: &mut worker,
            writer: &writer,
            profile,
            stream: &stream,
            degraded,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut watermark,
            last_checkpoint_at: &mut last_checkpoint_at,
            gate: &gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("durable CH before CAS");
        let mid = read_pg_state(&mut admin).await;
        assert_eq!(mid, before, "PG must be unchanged across crash boundary");
    }

    let after_crash = {
        let receipt = run_once(CycleDeps {
            journal: &mut worker,
            writer: &writer,
            profile,
            stream: &stream,
            degraded,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut watermark,
            last_checkpoint_at: &mut last_checkpoint_at,
            gate: &gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("run_once after crash");
        assert!(receipt.advanced);
        assert_eq!(receipt.mode, ExposureMode::Advancing);
        assert_eq!(receipt.row_count, 2);
        assert_eq!(receipt.to_txid, Some(txid2));
        assert_eq!(receipt.to_seq, Some(seq2));
        let pg = read_pg_state(&mut admin).await;
        assert_eq!(pg.cursor_txid, Some(txid2.to_string()));
        assert_eq!(pg.cursor_seq, Some(seq2));
        assert_eq!(pg.high_txid, Some(txid2.to_string()));
        assert_eq!(pg.high_seq, Some(seq2));
        assert_eq!(pg.org_bytes, expected_org_bytes);
        let (dataset_id, activation_id) = meta_ids(&mut admin).await;
        let origin = CheckpointOrigin {
            dataset_id,
            activation_id,
        };
        let (cp_n, cp_tx, cp_seq) = checkpoint_stats(&reader, origin, &stream).await;
        assert_eq!(
            cp_n, 3,
            "exact physical checkpoint appends after crash replay"
        );
        assert_eq!(cp_tx, Some(txid2));
        assert_eq!(cp_seq, Some(seq2));
        let raw_n = raw_final_count(&reader, event_prefix).await;
        assert_eq!(raw_n, 2, "exactly two FINAL raw rows after crash replay");
        // ADR-0006 «Запись» п. 3 (3-02 defect, fixed in 3-07): both writes of
        // the batch, before the crash and the replay, mark its day with the
        // batch's last cursor.
        assert_eq!(
            dirty_day_rows(&reader, day, txid2, seq2).await - dirty_before,
            2,
            "one dirty_days row per write of the touched day"
        );
        let ver_sum = raw_final_sum_ver(&reader, event_prefix).await;
        (pg, cp_n, cp_tx, cp_seq, raw_n, ver_sum)
    };

    {
        let receipt = run_once(CycleDeps {
            journal: &mut worker,
            writer: &writer,
            profile,
            stream: &stream,
            degraded,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut watermark,
            last_checkpoint_at: &mut None,
            gate: &gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("empty after advance");
        assert_eq!(receipt.mode, ExposureMode::Empty);
        assert_eq!(receipt.row_count, 0);
        let pg = read_pg_state(&mut admin).await;
        assert_eq!(pg, after_crash.0);
        let (dataset_id, activation_id) = meta_ids(&mut admin).await;
        let origin = CheckpointOrigin {
            dataset_id,
            activation_id,
        };
        let (cp_n, cp_tx, cp_seq) = checkpoint_stats(&reader, origin, &stream).await;
        assert_eq!(
            cp_n,
            after_crash.1 + 1,
            "empty cycle appends one more checkpoint"
        );
        assert_eq!(cp_tx, after_crash.2);
        assert_eq!(cp_seq, after_crash.3);
        let raw_n = raw_final_count(&reader, event_prefix).await;
        assert_eq!(raw_n, after_crash.4);
        let ver_sum = raw_final_sum_ver(&reader, event_prefix).await;
        assert_eq!(
            ver_sum, after_crash.5,
            "#6: FINAL sum(ver) unchanged after re-INSERT replay"
        );
    }

    assert_ne!((txid1, seq1), (txid2, seq2));
}

/// E5 process-test: stop between INSERT raw / checkpoint / CAS; FINAL sums stable.
#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn stop_between_raw_checkpoint_cas_keeps_final_sums() {
    require_s4_journal();
    ensure_clickhouse_schema().await;

    let mut admin = connect_role("postgres").await;
    let mut worker = connect_role("worker_reader").await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let profile = BatchProfile::default().validated().unwrap();
    let gate = InFlightGate::new(profile);
    let registry = empty_registry();
    let mut watermark = WatermarkRing::new();
    let mut last_checkpoint_at: Option<Instant> = None;
    let stream = format!("s5-stop-{}", Uuid::new_v4());
    let degraded = Some(true);
    // insert_fixture_event prefixes labels with `s4-`.
    let event_prefix = "s4-stop-";

    let org = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_00b5);
    // Two days ago, after run_once's events: the raw rows must outlive the
    // events_raw TTL (13 months).
    let accepted = recent_event_day(&mut admin, 2).await + chrono::Duration::minutes(20);
    let _ = insert_fixture_event(&mut admin, org, "stop-1", accepted).await;
    let _ = insert_fixture_event(
        &mut admin,
        org,
        "stop-2",
        accepted + chrono::Duration::seconds(1),
    )
    .await;

    // Boundary 1: stop after raw INSERT (before checkpoint).
    durable_ch_before_cas(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::Raw,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("stop after raw");
    let after_raw = raw_final_count(&reader, event_prefix).await;
    assert_eq!(after_raw, 2, "raw visible after raw-only stop");
    let ver_after_raw = raw_final_sum_ver(&reader, event_prefix).await;

    // Boundary 2: stop after quarantine/before checkpoint (same packet re-INSERT).
    durable_ch_before_cas(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::BeforeCheckpoint,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("stop before checkpoint");
    assert_eq!(
        raw_final_sum_ver(&reader, event_prefix).await,
        ver_after_raw,
        "FINAL sum(ver) unchanged across raw→before-checkpoint re-INSERT"
    );

    // Boundary 3: full durable CH then stop before CAS.
    durable_ch_before_cas(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::Checkpoint,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("stop after checkpoint before CAS");
    let ver_before_cas = raw_final_sum_ver(&reader, event_prefix).await;
    assert_eq!(ver_before_cas, ver_after_raw);

    // Complete with run_once (re-INSERT + CAS).
    let receipt = run_once(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::Checkpoint,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("complete after stops");
    assert!(receipt.advanced);
    assert_eq!(
        raw_final_sum_ver(&reader, event_prefix).await,
        ver_before_cas,
        "#6: FINAL sum(ver) unchanged after CAS completion re-INSERT"
    );
    assert_eq!(raw_final_count(&reader, event_prefix).await, 2);
}

fn fixture_event_id(label: &str) -> String {
    let mut event_id = format!("s4-{label}");
    while event_id.len() < 16 {
        event_id.push('0');
    }
    event_id.chars().take(64).collect()
}

async fn quarantine_count(reader: &Client, event_id: &str) -> u64 {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    // Prefer plain count(): FINAL can lag a fresh insert under MergeTree.
    let plain = reader
        .query("SELECT count() AS n FROM quarantine WHERE event_id = {event:String}")
        .param("event", event_id)
        .fetch_one::<Row>()
        .await
        .expect("quarantine count")
        .n;
    if plain > 0 {
        return plain;
    }
    reader
        .query("SELECT count() AS n FROM quarantine FINAL WHERE event_id = {event:String}")
        .param("event", event_id)
        .fetch_one::<Row>()
        .await
        .expect("quarantine FINAL count")
        .n
}

async fn raw_event_count(reader: &Client, event_id: &str) -> u64 {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    reader
        .query("SELECT count() AS n FROM events_raw WHERE event_id = {event:String}")
        .param("event", event_id)
        .fetch_one::<Row>()
        .await
        .expect("raw count")
        .n
}

/// E5: deterministic CH fault on one row → bisect → that row quarantined, others raw, CAS advances.
///
/// Quarantine TTL is `accepted_at + 14 days`, so the events are from yesterday
/// in that day's partition, not the seeded 2026-01-01 leaf nor any other
/// pinned date: CH quarantine rows stay queryable whenever this runs.
#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn bisect_quarantines_bad_row_advances_cursor() {
    require_s4_journal();
    ensure_clickhouse_schema().await;

    let mut admin = connect_role("postgres").await;
    let mut worker = connect_role("worker_reader").await;
    // Parent fixture may leave worker_restart ≥ 3 (single-row mode). Clear it
    // and drain any seed rows before installing the CH fault.
    sqlx::query("UPDATE journal.worker_restart SET restarts = 0")
        .execute(&mut admin)
        .await
        .expect("reset worker_restart");
    let profile = BatchProfile::default().validated().unwrap();
    let gate = InFlightGate::new(profile);
    let registry = empty_registry();
    let mut watermark = WatermarkRing::new();
    let mut last_checkpoint_at: Option<Instant> = None;
    let stream = format!("s5-bisect-{}", Uuid::new_v4());
    let degraded = Some(true);
    let event_prefix = "s4-bisect-";
    let clean_writer = AnalyticsWriter::new(worker_client());
    loop {
        let receipt = run_once(CycleDeps {
            journal: &mut worker,
            writer: &clean_writer,
            profile,
            stream: &stream,
            degraded,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut watermark,
            last_checkpoint_at: &mut last_checkpoint_at,
            gate: &gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("drain seed");
        if receipt.row_count == 0 {
            break;
        }
    }

    let ok1 = fixture_event_id("bisect-ok1");
    let bad_id = fixture_event_id("bisect-bad");
    let ok2 = fixture_event_id("bisect-ok2");
    let writer = AnalyticsWriter::new(worker_client()).with_raw_fault(RawInsertFault {
        event_ids: BTreeSet::from([bad_id.clone()]),
        code: "TYPE_MISMATCH".into(),
    });
    let reader = admin_client();

    let org = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_00c1);
    let accepted = recent_event_day(&mut admin, 1).await + chrono::Duration::hours(12);
    let (_t1, _s1, _) = insert_fixture_event(&mut admin, org, "bisect-ok1", accepted).await;
    let (_t2, _seq_bad, _) = insert_fixture_event(
        &mut admin,
        org,
        "bisect-bad",
        accepted + chrono::Duration::seconds(1),
    )
    .await;
    let (txid3, seq3, _) = insert_fixture_event(
        &mut admin,
        org,
        "bisect-ok2",
        accepted + chrono::Duration::seconds(2),
    )
    .await;

    let receipt = run_once(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::Checkpoint,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("bisect cycle");
    assert!(receipt.advanced);
    assert_eq!(receipt.row_count, 3);
    assert_eq!(receipt.to_txid, Some(txid3));
    assert_eq!(receipt.to_seq, Some(seq3));
    assert_eq!(raw_event_count(&reader, &ok1).await, 1, "ok1 in raw");
    assert_eq!(raw_event_count(&reader, &ok2).await, 1, "ok2 in raw");
    assert_eq!(raw_event_count(&reader, &bad_id).await, 0, "bad not in raw");
    assert_eq!(quarantine_count(&reader, &bad_id).await, 1);
    let ver_after = raw_final_sum_ver(&reader, event_prefix).await;

    // Replay: idempotent re-INSERT must keep FINAL sums and quarantine cardinality.
    let receipt2 = run_once(CycleDeps {
        journal: &mut worker,
        writer: &writer,
        profile,
        stream: &stream,
        degraded,
        registry: &registry,
        orphans: None,
        safeguard: None,
        watermark: &mut watermark,
        last_checkpoint_at: &mut last_checkpoint_at,
        gate: &gate,
        stop_after: WriteStopAfter::Checkpoint,
        restarts: &mut RestartTracker::new(),
    })
    .await
    .expect("replay empty");
    assert!(!receipt2.advanced);
    assert_eq!(receipt2.row_count, 0);
    assert_eq!(raw_final_sum_ver(&reader, event_prefix).await, ver_after);
    assert_eq!(quarantine_count(&reader, &bad_id).await, 1);

    let pg = read_pg_state(&mut admin).await;
    assert_eq!(pg.cursor_txid, Some(txid3.to_string()));
    assert_eq!(pg.cursor_seq, Some(seq3));
}
