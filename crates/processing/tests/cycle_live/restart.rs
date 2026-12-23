//! Gate 3-08 M2/m2 (ADR-0006 §9, «Проверки» п. 14): three crash restarts on
//! a packet → one record at a time until the cursor passes the packet's end;
//! the record the worker dies on inside it goes to quarantine after two more
//! crashes on it. Errors a process retries itself (ClickHouse down) never count.
//!
//! A crashed process is simulated as a cycle that bumps the restart counter
//! and dies before CAS: `run_once` with a fresh [`RestartTracker`] against an
//! unreachable ClickHouse.

use clickhouse::Client;
use metrilark_processing::write::{AnalyticsWriter, WriteStopAfter};
use metrilark_processing::{
    BatchProfile, CycleDeps, CycleError, CycleReceipt, InFlightGate, RegistrySnapshot,
    RestartTracker, WatermarkRing, run_once,
};
use sqlx::{PgConnection, Row};
use std::time::Instant;
use uuid::Uuid;

use crate::journal_pg_fixture::{
    connect_role, insert_fixture_event, read_pg_state, recent_event_day,
};
use crate::{
    admin_client, empty_registry, ensure_clickhouse_schema, fixture_event_id, quarantine_count,
    raw_event_count, require_s4_journal, worker_client,
};

/// Nothing listens on the discard port: every INSERT fails as a network error.
const UNREACHABLE_CLICKHOUSE: &str = "http://127.0.0.1:9";

/// Records in the packet the worker keeps crashing on.
const PACKET: i64 = 10;

struct Harness {
    worker: PgConnection,
    profile: BatchProfile,
    gate: InFlightGate,
    registry: RegistrySnapshot,
    watermark: WatermarkRing,
    last_checkpoint_at: Option<Instant>,
    stream: String,
}

impl Harness {
    async fn cycle(
        &mut self,
        writer: &AnalyticsWriter,
        process: &mut RestartTracker,
    ) -> Result<CycleReceipt, CycleError> {
        run_once(CycleDeps {
            journal: &mut self.worker,
            writer,
            profile: self.profile,
            stream: &self.stream,
            degraded: Some(true),
            registry: &self.registry,
            orphans: None,
            safeguard: None,
            watermark: &mut self.watermark,
            last_checkpoint_at: &mut self.last_checkpoint_at,
            gate: &self.gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: process,
        })
        .await
    }

    /// `crashes` processes start at the cursor and die before CAS.
    async fn crash_processes(&mut self, down: &AnalyticsWriter, crashes: usize) {
        for _ in 0..crashes {
            let result = self.cycle(down, &mut RestartTracker::new()).await;
            assert!(
                result.is_err(),
                "unreachable ClickHouse must fail the cycle"
            );
        }
    }
}

/// The `worker_restart` row: its position's `seq` and `restarts`.
async fn restart_row(admin: &mut PgConnection) -> (Option<i64>, i16) {
    let row = sqlx::query(
        "SELECT seq, restarts FROM journal.worker_restart ORDER BY updated_at DESC LIMIT 1",
    )
    .fetch_one(&mut *admin)
    .await
    .expect("worker_restart row");
    (row.get(0), row.get(1))
}

async fn quarantine_code(reader: &Client, event_id: &str) -> String {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        error_code: String,
    }
    reader
        .query("SELECT error_code FROM quarantine WHERE event_id = {event:String} LIMIT 1")
        .param("event", event_id)
        .fetch_one::<Row>()
        .await
        .expect("quarantine error_code")
        .error_code
}

#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn crash_restarts_go_single_row_then_quarantine_the_record() {
    require_s4_journal();
    ensure_clickhouse_schema().await;

    let mut admin = connect_role("postgres").await;
    sqlx::query("UPDATE journal.worker_restart SET restarts = 0")
        .execute(&mut admin)
        .await
        .expect("reset worker_restart");
    let profile = BatchProfile::default().validated().unwrap();
    let mut h = Harness {
        worker: connect_role("worker_reader").await,
        profile,
        gate: InFlightGate::new(profile),
        registry: empty_registry(),
        watermark: WatermarkRing::new(),
        last_checkpoint_at: None,
        stream: format!("m2-restart-{}", Uuid::new_v4()),
    };
    let clean = AnalyticsWriter::new(worker_client());
    let down = AnalyticsWriter::new(Client::default().with_url(UNREACHABLE_CLICKHOUSE));
    let reader = admin_client();
    loop {
        let receipt = h
            .cycle(&clean, &mut RestartTracker::new())
            .await
            .expect("drain seed");
        if receipt.row_count == 0 {
            break;
        }
    }

    // One packet of 10 records; the 5th is the one the worker dies on.
    let org = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_00d2);
    // Yesterday 18:00, after the bisect test's events: inside the quarantine
    // TTL (14 days) whenever this runs.
    let accepted = recent_event_day(&mut admin, 1).await + chrono::Duration::hours(18);
    let mut records = Vec::new();
    for n in 1..=PACKET {
        let label = format!("restart-{n:02}");
        let at = accepted + chrono::Duration::seconds(n);
        let (_, seq, _) = insert_fixture_event(&mut admin, org, &label, at).await;
        records.push((fixture_event_id(&label), seq));
    }
    let before = read_pg_state(&mut admin).await;

    // m2: one process retrying through a ClickHouse outage is one start.
    let mut process = RestartTracker::new();
    for _ in 0..5 {
        assert!(h.cycle(&down, &mut process).await.is_err());
    }
    assert_eq!(restart_row(&mut admin).await.1, 1);
    assert_eq!(read_pg_state(&mut admin).await, before, "cursor stays");
    for (id, _) in &records {
        assert_eq!(quarantine_count(&reader, id).await, 0, "no quarantine");
    }

    // Two more crashed processes → 3 restarts → single-row over the packet.
    h.crash_processes(&down, 2).await;
    let range_end = records[records.len() - 1].1;
    let mut first = RestartTracker::new();
    for (id, seq) in &records[..4] {
        let receipt = h.cycle(&clean, &mut first).await.expect("single-row cycle");
        assert!(receipt.advanced && receipt.single_row);
        assert_eq!((receipt.row_count, receipt.to_seq), (1, Some(*seq)));
        assert_eq!(raw_event_count(&reader, id).await, 1);
        assert_eq!(
            restart_row(&mut admin).await,
            (Some(range_end), 0),
            "the row keeps the packet's end while the cursor is inside it"
        );
    }

    // That process dies on the 5th record (`first` is not used again). One
    // death could be unrelated, so the next start retries the record; after a
    // second death on it the third start quarantines it.
    assert!(h.cycle(&down, &mut first).await.is_err());
    assert_eq!(restart_row(&mut admin).await, (Some(range_end), 1));
    h.crash_processes(&down, 1).await;
    assert_eq!(restart_row(&mut admin).await, (Some(range_end), 2));
    assert_eq!(quarantine_count(&reader, &records[4].0).await, 0);
    let mut second = RestartTracker::new();
    let (poison, poison_seq) = &records[4];
    let quarantined = h
        .cycle(&clean, &mut second)
        .await
        .expect("crash-quarantine cycle");
    assert!(quarantined.advanced && quarantined.single_row);
    assert_eq!(
        (quarantined.row_count, quarantined.to_seq),
        (1, Some(*poison_seq))
    );
    assert_eq!(quarantine_count(&reader, poison).await, 1);
    assert_eq!(quarantine_code(&reader, poison).await, "worker_crash");
    assert_eq!(
        raw_event_count(&reader, poison).await,
        0,
        "poison not in raw"
    );

    // The rest of the packet one by one, no new crash.
    for (id, seq) in &records[5..] {
        let receipt = h
            .cycle(&clean, &mut second)
            .await
            .expect("single-row cycle");
        assert!(receipt.advanced && receipt.single_row);
        assert_eq!((receipt.row_count, receipt.to_seq), (1, Some(*seq)));
        assert_eq!(raw_event_count(&reader, id).await, 1);
        assert_eq!(quarantine_count(&reader, id).await, 0);
    }
    assert_eq!(restart_row(&mut admin).await, (Some(range_end), 0));

    // Past the packet's end: full packets again.
    let mut tail = Vec::new();
    for n in PACKET + 1..=PACKET + 2 {
        let label = format!("restart-{n:02}");
        let at = accepted + chrono::Duration::seconds(n);
        let (txid, seq, _) = insert_fixture_event(&mut admin, org, &label, at).await;
        tail.push((fixture_event_id(&label), txid, seq));
    }
    let packet = h
        .cycle(&clean, &mut second)
        .await
        .expect("packet after the range");
    assert!(packet.advanced && !packet.single_row);
    assert_eq!(packet.row_count, 2);
    assert_eq!(packet.to_txid, Some(tail[1].1));
    assert_eq!(packet.to_seq, Some(tail[1].2));
    for (id, _, _) in &tail {
        assert_eq!(raw_event_count(&reader, id).await, 1);
    }
}
