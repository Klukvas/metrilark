//! 4-07 S18 (3-07 S9 handoff, matrix rows Г4, C2, C14): replay below the
//! processing highwater after a cursor rollback. The rollback itself is the
//! restore step (journal admin here); the worker commits the replayed
//! packets as `already_covered` and nothing is counted twice or lost.

use super::{
    admin_client, empty_registry, ensure_clickhouse_schema, raw_final_count, raw_final_sum_ver,
    require_s4_journal, worker_client,
};
use crate::journal_pg_fixture::{
    PgCycleState, after_cursor, connect_role, insert_fixture_event, meta_ids, read_pg_state,
    recent_event_day, rewind_cursor_to, rewind_cursor_to_bottom,
};
use chrono::{DateTime, Utc};
use clickhouse::Client;
use metrilark_processing::checkpoint::PositionKind;
use metrilark_processing::write::{AnalyticsWriter, WriteStopAfter};
use metrilark_processing::{
    BatchProfile, CycleDeps, CycleReceipt, ExposureMode, InFlightGate, RegistrySnapshot,
    RestartTracker, StartupError, UncleanRollbackPlan, WatermarkRing, check_or_plan_rollback,
    refuse_unclean, run_once,
};
use sqlx::PgConnection;
use std::time::Instant;
use uuid::Uuid;

/// Cycles before a drain gives up: the fixture journal is small.
const MAX_CYCLES: usize = 64;

struct Harness {
    admin: PgConnection,
    worker: PgConnection,
    writer: AnalyticsWriter,
    reader: Client,
    profile: BatchProfile,
    gate: InFlightGate,
    registry: RegistrySnapshot,
    watermark: WatermarkRing,
    last_checkpoint_at: Option<Instant>,
    stream: String,
}

impl Harness {
    async fn open() -> Self {
        require_s4_journal();
        ensure_clickhouse_schema().await;
        let profile = BatchProfile::default().validated().unwrap();
        Self {
            admin: connect_role("postgres").await,
            worker: connect_role("worker_reader").await,
            writer: AnalyticsWriter::new(worker_client()),
            reader: admin_client(),
            profile,
            gate: InFlightGate::new(profile),
            registry: empty_registry(),
            watermark: WatermarkRing::new(),
            last_checkpoint_at: None,
            stream: format!("s18-replay-{}", Uuid::new_v4()),
        }
    }

    async fn cycle(&mut self) -> CycleReceipt {
        // Every cycle writes its checkpoint, so an empty one ends a drain.
        self.last_checkpoint_at = None;
        run_once(CycleDeps {
            journal: &mut self.worker,
            writer: &self.writer,
            profile: self.profile,
            stream: &self.stream,
            // Disposable journal-schema has no sync standby.
            degraded: Some(true),
            registry: &self.registry,
            orphans: None,
            safeguard: None,
            watermark: &mut self.watermark,
            last_checkpoint_at: &mut self.last_checkpoint_at,
            gate: &self.gate,
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        })
        .await
        .expect("run_once")
    }

    /// Cycles until an empty one; the modes of the non-empty cycles.
    async fn drain(&mut self) -> Vec<ExposureMode> {
        let mut modes = Vec::new();
        for _ in 0..MAX_CYCLES {
            let receipt = self.cycle().await;
            if receipt.mode == ExposureMode::Empty {
                return modes;
            }
            if receipt.mode == ExposureMode::AlreadyCovered {
                assert_eq!(receipt.row_count, 0, "a replay counts no rows");
                assert!(!receipt.advanced);
            }
            modes.push(receipt.mode);
        }
        panic!("journal did not drain in {MAX_CYCLES} cycles");
    }

    /// After whatever earlier tests on this database left the cursor at
    /// (alone on a fresh database: two days ago), so the first drain reads it.
    async fn fresh_accepted_at(&mut self) -> DateTime<Utc> {
        let fallback = recent_event_day(&mut self.admin, 2).await + chrono::Duration::minutes(20);
        after_cursor(&mut self.admin, fallback).await
    }

    async fn state(&mut self) -> PgCycleState {
        read_pg_state(&mut self.admin).await
    }

    /// Restore step: the cursor back to the bottom, the highwater kept.
    async fn rewind_to_bottom(&mut self) {
        rewind_cursor_to_bottom(&mut self.admin).await;
    }

    /// Restore step: the cursor back to a processed record.
    async fn rewind_to(&mut self, txid: u64, seq: i64, at: DateTime<Utc>) {
        rewind_cursor_to(&mut self.admin, txid, seq, at).await;
    }
}

fn prefix() -> String {
    format!("rp{}", &Uuid::new_v4().simple().to_string()[..10])
}

fn only_covered(modes: &[ExposureMode]) -> bool {
    !modes.is_empty()
        && modes
            .iter()
            .all(|mode| *mode == ExposureMode::AlreadyCovered)
}

#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn full_replay_from_start_matches_reference() {
    let mut harness = Harness::open().await;
    let label = prefix();
    let org = Uuid::new_v4();
    let accepted = harness.fresh_accepted_at().await;
    for index in 0..3 {
        let at = accepted + chrono::Duration::seconds(index);
        insert_fixture_event(&mut harness.admin, org, &format!("{label}-{index}"), at).await;
    }
    harness.drain().await;
    let event_prefix = format!("s4-{label}-");
    let reference = harness.state().await;
    let reference_rows = raw_final_count(&harness.reader, &event_prefix).await;
    let reference_ver = raw_final_sum_ver(&harness.reader, &event_prefix).await;
    assert_eq!(reference_rows, 3);

    // Two full replays from the start change nothing (Г4, C2, C14).
    for replay in 0..2 {
        harness.rewind_to_bottom().await;
        let modes = harness.drain().await;
        assert!(only_covered(&modes), "replay {replay}: {modes:?}");
        assert_eq!(harness.state().await, reference, "replay {replay}");
        assert_eq!(
            raw_final_count(&harness.reader, &event_prefix).await,
            reference_rows
        );
        assert_eq!(
            raw_final_sum_ver(&harness.reader, &event_prefix).await,
            reference_ver
        );
    }

    // The first record after the cut advances as usual.
    let (txid, seq, bytes) =
        insert_fixture_event(&mut harness.admin, org, &format!("{label}-9"), accepted).await;
    assert_eq!(harness.drain().await, [ExposureMode::Advancing]);
    let after = harness.state().await;
    assert_eq!(
        (after.high_txid, after.high_seq),
        (Some(txid.to_string()), Some(seq))
    );
    assert_eq!(after.org_bytes, reference.org_bytes + i64::from(bytes));
}

#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_* + ClickHouse; journal-schema or integration"]
async fn unclean_clickhouse_refuses_start_rollback_replay_no_loss() {
    let mut harness = Harness::open().await;
    let label = prefix();
    let org = Uuid::new_v4();
    let accepted = harness.fresh_accepted_at().await;
    let (txid1, seq1, _) =
        insert_fixture_event(&mut harness.admin, org, &format!("{label}-1"), accepted).await;
    let second = accepted + chrono::Duration::seconds(1);
    insert_fixture_event(&mut harness.admin, org, &format!("{label}-2"), second).await;
    harness.drain().await;
    let event_prefix = format!("s4-{label}-");
    let reference = harness.state().await;
    assert_eq!(raw_final_count(&harness.reader, &event_prefix).await, 2);

    // The compose ClickHouse is clean: start is allowed.
    let clean = check_or_plan_rollback(&worker_client(), &harness.stream).await;
    assert!(matches!(clean, Ok(None)), "{clean:?}");
    // Unclean: start is refused with the plan back to the first record.
    let (dataset_id, activation_id) = meta_ids(&mut harness.admin).await;
    let plan = UncleanRollbackPlan {
        dataset_id,
        activation_id,
        stream: harness.stream.clone(),
        journal_epoch: 1,
        position_kind: PositionKind::Known,
        journal_txid: Some(txid1),
        journal_seq: Some(seq1),
        accepted_at: Some(accepted),
        processed_until: Utc::now(),
        written_at: Utc::now(),
    };
    let refused = refuse_unclean(true, Some(plan.clone()));
    assert!(
        matches!(refused, Err(StartupError::Unclean { .. })),
        "{refused:?}"
    );
    assert!(refuse_unclean(true, None).is_err(), "no plan, no start");

    // The broken parts lost the second row; restore rolls the cursor back.
    harness
        .reader
        .clone()
        .with_setting("mutations_sync", "2")
        .query("ALTER TABLE events_raw DELETE WHERE event_id = {id:String}")
        .param("id", format!("s4-{label}-2"))
        .execute()
        .await
        .expect("lose the second row");
    assert_eq!(raw_final_count(&harness.reader, &event_prefix).await, 1);
    harness.rewind_to(txid1, seq1, accepted).await;

    // The replay restores the row and counts nothing twice.
    let modes = harness.drain().await;
    assert!(only_covered(&modes), "{modes:?}");
    assert_eq!(raw_final_count(&harness.reader, &event_prefix).await, 2);
    assert_eq!(harness.state().await, reference);
}
