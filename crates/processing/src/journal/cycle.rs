//! Full processing cycle library (3-02 S4/S5): snapshot → LSN → CH → checkpoint → CAS.
//!
//! S5 adds quarantine/retries/safeguard/registry fence and sources published
//! degradation from `budget_snapshot.mode` (#11). The worker binary registers
//! the job here.

pub use crate::journal::receipt::CycleReceipt;
pub use crate::journal::restart::{
    RestartError, RestartState, bump as bump_restart, load as load_restart,
};
pub use crate::journal::restart_tracker::{PositionStarts, RestartTracker, StartContext};
pub use crate::journal::watermark::WatermarkRing;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::time::Instant;
use thiserror::Error;
use tracing::error;
use uuid::Uuid;

use crate::batch::{BatchProfile, InFlightGate, MAX_ORGS_PER_PACKET, PacketAccumulator};
use crate::journal::barrier::{self, BarrierError};
use crate::journal::build::{BuiltBatch, NextPos, build_batch};
use crate::journal::cas::{self, CasError, CommitArgs, ExposureMode, ExposureV1};
use crate::journal::covered;
use crate::journal::durability::{self, DurabilityError};
use crate::journal::leader::{self, LeaderError};
use crate::journal::read::{self, LoadedEvent, ReadError, SnapshotMeta};
use crate::journal::restart_tracker::row_after_cas;
use crate::registry::{OrphanTracker, RegistryError, RegistrySnapshot};
use crate::resilience::{
    self, ResilienceError, ResilienceWriteError, RestartPlan, SafeguardState, classify_row,
    finish_batch_tail, write_raw_lanes_with_bisect,
};
use crate::write::{AnalyticsWriteError, AnalyticsWriter, WriteBatch, WriteStopAfter};

#[derive(Debug, Error)]
pub enum CycleError {
    #[error(transparent)]
    Leader(#[from] LeaderError),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Barrier(#[from] BarrierError),
    #[error(transparent)]
    Restart(#[from] crate::journal::restart::RestartError),
    #[error(transparent)]
    Write(#[from] AnalyticsWriteError),
    #[error(transparent)]
    Cas(#[from] CasError),
    #[error(transparent)]
    Durability(#[from] DurabilityError),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Resilience(#[from] ResilienceError),
    #[error("checkpoint build failed: {0}")]
    Checkpoint(String),
    #[error("mapping failed: {0}")]
    Mapping(String),
    #[error("in-flight capacity exhausted")]
    Backpressure,
    #[error("temporary clickhouse failure; retry packet")]
    TemporaryRetry,
}

/// Dependencies for one cycle. Journal connection must be `worker_reader`.
pub struct CycleDeps<'a> {
    pub journal: &'a mut PgConnection,
    pub writer: &'a AnalyticsWriter,
    pub profile: BatchProfile,
    pub stream: &'a str,
    /// `None` → read published degradation from `budget_snapshot` (#11).
    /// `Some` overrides for harnesses that seed the fixture themselves.
    pub degraded: Option<bool>,
    pub registry: &'a RegistrySnapshot,
    pub orphans: Option<&'a mut OrphanTracker>,
    pub safeguard: Option<&'a mut SafeguardState>,
    pub watermark: &'a mut WatermarkRing,
    pub last_checkpoint_at: &'a mut Option<Instant>,
    pub gate: &'a InFlightGate,
    /// Process-test crash boundary (E5). Production always uses `Checkpoint`.
    pub stop_after: WriteStopAfter,
    /// One per process: a fresh tracker counts as a restart at the cursor.
    pub restarts: &'a mut RestartTracker,
}

impl std::fmt::Debug for CycleDeps<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CycleDeps")
            .field("profile", &self.profile)
            .field("stream", &self.stream)
            .field("degraded", &self.degraded)
            .field("registry_seq", &self.registry.registry_seq)
            .field("stop_after", &self.stop_after)
            .field("last_checkpoint_at", &self.last_checkpoint_at)
            .finish_non_exhaustive()
    }
}

/// Run one processing cycle. Does not loop; the job owns pacing.
pub async fn run_once(mut deps: CycleDeps<'_>) -> Result<CycleReceipt, CycleError> {
    let _permit = deps.gate.try_acquire().ok_or(CycleError::Backpressure)?;

    leader::processing_leader_try(deps.journal).await?;

    let snap = read::open_snapshot(deps.journal).await?;
    deps.registry.check_regress(snap.cursor.registry_seq)?;

    let limit = i64::from(deps.profile.max_rows);
    let fetched = read::fetch_events(
        deps.journal,
        &snap.cursor,
        snap.horizon,
        snap.meta.epoch as u32,
        limit,
    )
    .await?;
    read::close_snapshot(deps.journal).await?;

    let cycle_started = Instant::now();
    let events = covered::split_at_cut(&snap, trim_packet(&fetched, deps.profile));
    let degraded = match deps.degraded {
        Some(v) => v,
        None => durability::published_degraded(deps.journal).await?,
    };
    barrier::wait_for_flush(deps.journal, &snap.flush_lsn, degraded).await?;

    let empty = events.is_empty();
    let need_empty_checkpoint = empty
        && deps
            .last_checkpoint_at
            .map(|t| cycle_started.saturating_duration_since(t) >= deps.profile.empty_checkpoint)
            .unwrap_or(true);

    if empty && !need_empty_checkpoint {
        let processed_until = deps.watermark.observe(
            snap.t_k,
            snap.xmax,
            snap.horizon,
            snap.cursor.processed_until,
        );
        return Ok(idle_receipt(&snap, processed_until));
    }

    let starts = count_start(deps.journal, deps.restarts, &snap, &fetched, events).await?;
    let plan = RestartPlan::for_start(starts);
    let events = plan.trim(events);

    let processed_until = deps.watermark.observe(
        snap.t_k,
        snap.xmax,
        snap.horizon,
        snap.cursor.processed_until,
    );
    let registry_seq = deps.registry.registry_seq;
    let cycle_id = Uuid::new_v4();

    let built = build_batch(
        &snap,
        events,
        deps.stream,
        processed_until,
        deps.registry,
        deps.orphans,
        |event, keys| classify_row(plan, event, keys),
    )?;
    if let Some(sg) = deps.safeguard.as_deref_mut() {
        let n = built.batch.quarantine.len();
        if n > 0 {
            sg.record(Utc::now(), n);
            resilience::enforce_safeguard(
                resilience::safeguard_verdict(
                    events.len(),
                    &built.batch.quarantine,
                    sg.hour_total(),
                ),
                n,
                events.len(),
                sg.hour_total(),
            )?;
        }
    }
    let mode = built.mode;
    let next_pos = built.next;
    let min_at = built.min_at;
    // `already_covered` commits zero rows: they were counted when exposed.
    let row_count = match mode {
        ExposureMode::AlreadyCovered => 0,
        _ => events.len() as i64,
    };
    let mapping_quarantine = built.batch.quarantine.len();

    // #6 choice: always re-INSERT on retry (ReplacingMergeTree FINAL); no CAS-only shortcut.
    // Deterministic CH codes bisect to a row → quarantine; temporary → packet retry;
    // unlocalized deterministic → stop (BisectUnlocalized), not soft-continue.
    let mut built = built;
    match write_raw_lanes_with_bisect(
        deps.writer,
        &mut built.batch,
        &built.production_events,
        &built.staging_events,
        deps.registry,
    )
    .await
    {
        Ok(()) => {}
        Err(ResilienceWriteError::Resilience(error)) => return Err(error.into()),
        Err(ResilienceWriteError::Write(error)) if error.is_temporary() => {
            return Err(CycleError::TemporaryRetry);
        }
        Err(ResilienceWriteError::Write(error)) => return Err(error.into()),
    }
    if let Some(sg) = deps.safeguard.as_deref_mut() {
        // Bisect may add quarantine after the pre-write mapping check — before
        // quarantine/checkpoint INSERT so a trip leaves the PG cursor still.
        let bisect_added = built
            .batch
            .quarantine
            .len()
            .saturating_sub(mapping_quarantine);
        if bisect_added > 0 {
            sg.record(Utc::now(), bisect_added);
            resilience::enforce_safeguard(
                resilience::safeguard_verdict(
                    events.len(),
                    &built.batch.quarantine,
                    sg.hour_total(),
                ),
                built.batch.quarantine.len(),
                events.len(),
                sg.hour_total(),
            )?;
        }
    }
    match finish_batch_tail(deps.writer, &built.batch, WriteStopAfter::Checkpoint).await {
        Ok(()) => {}
        Err(error) if error.is_temporary() => return Err(CycleError::TemporaryRetry),
        Err(error) => return Err(error.into()),
    }
    resilience::count_quarantined_rows(built.batch.quarantine.len());
    *deps.last_checkpoint_at = Some(Instant::now());

    finish_cas(
        deps.journal,
        &snap,
        &built,
        processed_until,
        registry_seq,
        cycle_id,
        row_count,
        mode,
        next_pos,
        min_at,
        starts.single_row_until,
    )
    .await
}

/// Harness: durable CH (+ checkpoint) then stop before PG CAS (crash-boundary).
///
/// #6 choice: a following [`run_once`] re-INSERTs the same rows. Under
/// `ReplacingMergeTree(ver)` + `FINAL`, sums stay unchanged (proven in cycle_live).
pub async fn durable_ch_before_cas(deps: CycleDeps<'_>) -> Result<(), CycleError> {
    let _permit = deps.gate.try_acquire().ok_or(CycleError::Backpressure)?;

    leader::processing_leader_try(deps.journal).await?;

    let snap = read::open_snapshot(deps.journal).await?;
    deps.registry.check_regress(snap.cursor.registry_seq)?;
    let limit = i64::from(deps.profile.max_rows);
    let fetched = read::fetch_events(
        deps.journal,
        &snap.cursor,
        snap.horizon,
        snap.meta.epoch as u32,
        limit,
    )
    .await?;
    read::close_snapshot(deps.journal).await?;

    let events = covered::split_at_cut(&snap, trim_packet(&fetched, deps.profile));
    let degraded = match deps.degraded {
        Some(v) => v,
        None => durability::published_degraded(deps.journal).await?,
    };
    barrier::wait_for_flush(deps.journal, &snap.flush_lsn, degraded).await?;

    if events.is_empty() {
        return Ok(());
    }

    let starts = count_start(deps.journal, deps.restarts, &snap, &fetched, events).await?;
    let plan = RestartPlan::for_start(starts);
    let events = plan.trim(events);
    let processed_until = deps.watermark.observe(
        snap.t_k,
        snap.xmax,
        snap.horizon,
        snap.cursor.processed_until,
    );
    let mut built = build_batch(
        &snap,
        events,
        deps.stream,
        processed_until,
        deps.registry,
        deps.orphans,
        |event, keys| classify_row(plan, event, keys),
    )?;
    match write_raw_lanes_with_bisect(
        deps.writer,
        &mut built.batch,
        &built.production_events,
        &built.staging_events,
        deps.registry,
    )
    .await
    {
        Ok(()) => {}
        Err(ResilienceWriteError::Resilience(error)) => return Err(error.into()),
        Err(ResilienceWriteError::Write(error)) if error.is_temporary() => {
            return Err(CycleError::TemporaryRetry);
        }
        Err(ResilienceWriteError::Write(error)) => return Err(error.into()),
    }
    match finish_batch_tail(deps.writer, &built.batch, deps.stop_after).await {
        Ok(()) => {}
        Err(error) if error.is_temporary() => return Err(CycleError::TemporaryRetry),
        Err(error) => return Err(error.into()),
    }
    *deps.last_checkpoint_at = Some(Instant::now());
    Ok(())
}

/// Count this process's start at the cursor (ADR-0006 §9 restart accounting).
/// Entering single-row mode pages from the tracker; a crash quarantine here.
async fn count_start(
    journal: &mut PgConnection,
    tracker: &mut RestartTracker,
    snap: &SnapshotMeta,
    fetched: &[LoadedEvent],
    packet: &[LoadedEvent],
) -> Result<PositionStarts, CycleError> {
    let context = StartContext {
        cursor: (snap.cursor.txid, snap.cursor.seq),
        fetched,
        packet,
    };
    let starts = tracker.starts_at(journal, &snap.meta, context).await?;
    starts.publish_single_row_mode(packet.len());
    if starts.bumped && RestartPlan::for_start(starts) == RestartPlan::QuarantineFirst {
        error!(
            target: "metrilark_processing::journal",
            code = "worker_crash_quarantine",
            "worker crashed on one journal record; record goes to quarantine"
        );
    }
    Ok(starts)
}

fn idle_receipt(snap: &SnapshotMeta, processed_until: DateTime<Utc>) -> CycleReceipt {
    CycleReceipt {
        single_row: false,
        cycle_id: Uuid::nil(),
        mode: ExposureMode::Empty,
        advanced: false,
        origin: snap.meta.clone(),
        closed_h: snap.horizon,
        from_txid: snap.highwater.exposure_txid,
        from_seq: snap.highwater.exposure_seq,
        to_txid: snap.cursor.txid,
        to_seq: snap.cursor.seq,
        row_count: 0,
        min_accepted_at: None,
        previous_floor_p: snap.highwater.qualified_floor_p,
        processed_until,
        registry_seq: snap.cursor.registry_seq,
        bytes_by_lane: 0,
        checkpoint_written: false,
        t_k: snap.t_k,
    }
}

/// Keep a prefix of `events` that fits rows / bytes / soft|hard time and ≤100 orgs.
///
/// Wall clock is sampled per row so soft (2s) / hard (≤5s) flush can fire while
/// the packet is built. The last included event becomes the CAS cursor.
pub fn trim_packet(events: &[LoadedEvent], profile: BatchProfile) -> &[LoadedEvent] {
    trim_packet_with_clock(events, profile, Instant::now)
}

/// Testable variant of [`trim_packet`] with an injectable clock.
pub fn trim_packet_with_clock<F>(
    events: &[LoadedEvent],
    profile: BatchProfile,
    mut now: F,
) -> &[LoadedEvent]
where
    F: FnMut() -> Instant,
{
    if events.is_empty() {
        return events;
    }
    let mut acc = PacketAccumulator::new(profile);
    let mut orgs = BTreeSet::new();
    let mut end = 0;
    for (index, event) in events.iter().enumerate() {
        let is_new_org = !orgs.contains(&event.organization_id);
        if is_new_org && orgs.len() >= MAX_ORGS_PER_PACKET {
            break;
        }
        orgs.insert(event.organization_id);
        let flush = acc.push(event.record_bytes, now());
        end = index + 1;
        if flush {
            break;
        }
    }
    &events[..end]
}

#[allow(clippy::too_many_arguments)]
async fn finish_cas(
    journal: &mut PgConnection,
    snap: &SnapshotMeta,
    built: &BuiltBatch,
    processed_until: DateTime<Utc>,
    registry_seq: i64,
    cycle_id: Uuid,
    row_count: i64,
    mode: ExposureMode,
    next_pos: NextPos,
    min_at: Option<DateTime<Utc>>,
    single_row_until: Option<(u64, i64)>,
) -> Result<CycleReceipt, CycleError> {
    let (exp_to_txid, exp_to_seq) = match mode {
        ExposureMode::Advancing | ExposureMode::AlreadyCovered => (next_pos.0, next_pos.1),
        ExposureMode::Empty | ExposureMode::Unavailable => {
            (snap.highwater.exposure_txid, snap.highwater.exposure_seq)
        }
    };
    let exposure = ExposureV1 {
        mode,
        reason: None,
        cycle_id,
        from_txid: snap.highwater.exposure_txid,
        from_seq: snap.highwater.exposure_seq,
        to_txid: exp_to_txid,
        to_seq: exp_to_seq,
        observed_h: snap.horizon,
        min_accepted_at: min_at,
        previous_floor_p: snap.highwater.qualified_floor_p,
        row_count,
        source: snap.meta.clone(),
    };

    let args = CommitArgs {
        expected: snap.meta.clone(),
        expected_txid: snap.cursor.txid,
        expected_seq: snap.cursor.seq,
        next_txid: next_pos.0,
        next_seq: next_pos.1,
        next_accepted_at: next_pos.2,
        next_processed_until: processed_until,
        next_registry_seq: registry_seq.max(snap.cursor.registry_seq),
        closed_h: snap.horizon,
        cycle_id,
        exposure,
    };

    cas::begin_cas_txn(journal).await?;
    let applied = match cas::commit_processing(journal, &args).await {
        Ok(v) => v,
        Err(e) => {
            let _ = cas::rollback_txn(journal).await;
            return Err(e.into());
        }
    };

    if applied {
        if let Err(e) = cas::apply_org_bytes(journal, &built.deltas).await {
            let _ = cas::rollback_txn(journal).await;
            return Err(e.into());
        }
        // Inside a single-row range the row keeps the range end, so the next
        // crash still lands on one record (gate 3-08 M2).
        let (reset_txid, reset_seq) = row_after_cas((next_pos.0, next_pos.1), single_row_until);
        if let Err(e) = cas::reset_worker_restart(journal, &snap.meta, reset_txid, reset_seq).await
        {
            let _ = cas::rollback_txn(journal).await;
            return Err(e.into());
        }
        cas::commit_txn(journal).await?;
    } else {
        cas::commit_txn(journal).await?;
    }

    Ok(CycleReceipt {
        single_row: single_row_until.is_some(),
        cycle_id,
        mode,
        advanced: applied && mode == ExposureMode::Advancing,
        origin: snap.meta.clone(),
        closed_h: snap.horizon,
        from_txid: snap.highwater.exposure_txid,
        from_seq: snap.highwater.exposure_seq,
        to_txid: next_pos.0,
        to_seq: next_pos.1,
        row_count,
        min_accepted_at: min_at,
        previous_floor_p: snap.highwater.qualified_floor_p,
        processed_until,
        registry_seq: args.next_registry_seq,
        bytes_by_lane: built.deltas.iter().map(|d| d.bytes).sum(),
        checkpoint_written: true,
        t_k: snap.t_k,
    })
}

/// Harness helper: write CH then stop before CAS (crash-boundary tests).
pub async fn write_checkpoint_only(
    writer: &AnalyticsWriter,
    batch: &WriteBatch,
) -> Result<(), CycleError> {
    writer.write_batch(batch).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::{BillClass, EnvKind, SourceClass};
    use chrono::TimeZone;
    use std::time::Duration;

    fn event(org: u128, bytes: u32, txid: u64, seq: i64) -> LoadedEvent {
        LoadedEvent {
            organization_id: Uuid::from_u128(org),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: format!("e-{seq}"),
            accepted_at: Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: txid,
            journal_seq: seq,
            schema_version: 1,
            cleaner_version: 1,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            record_bytes: bytes,
            payload: br"{}".to_vec(),
        }
    }

    #[test]
    fn trim_stops_on_row_cap() {
        let profile = BatchProfile {
            max_rows: 3,
            ..BatchProfile::default()
        };
        let events: Vec<_> = (1..=5).map(|i| event(1, 10, i as u64, i as i64)).collect();
        let kept = trim_packet_with_clock(&events, profile, Instant::now);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept.last().unwrap().journal_seq, 3);
    }

    #[test]
    fn trim_stops_on_byte_cap() {
        let profile = BatchProfile {
            max_bytes: 100,
            ..BatchProfile::default()
        };
        let events = vec![event(1, 60, 1, 1), event(1, 60, 2, 2), event(1, 10, 3, 3)];
        let kept = trim_packet_with_clock(&events, profile, Instant::now);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept.last().unwrap().journal_seq, 2);
    }

    #[test]
    fn trim_stops_on_soft_flush_time() {
        let profile = BatchProfile {
            soft_flush: Duration::from_secs(2),
            hard_flush: Duration::from_secs(5),
            ..BatchProfile::default()
        };
        let events = vec![event(1, 1, 1, 1), event(1, 1, 2, 2), event(1, 1, 3, 3)];
        let t0 = Instant::now();
        let mut step = 0u32;
        let kept = trim_packet_with_clock(&events, profile, || {
            let tick = step;
            step += 1;
            // Row 0 at t0; row 1 observed at t0+2s → soft flush after including it.
            if tick == 0 {
                t0
            } else {
                t0 + Duration::from_secs(2)
            }
        });
        assert_eq!(kept.len(), 2);
        assert_eq!(kept.last().unwrap().journal_seq, 2);
    }

    #[test]
    fn trim_stops_on_hard_flush_time() {
        let profile = BatchProfile {
            soft_flush: Duration::from_secs(2),
            hard_flush: Duration::from_secs(5),
            ..BatchProfile::default()
        };
        let events = vec![event(1, 1, 1, 1), event(1, 1, 2, 2)];
        let t0 = Instant::now();
        let mut step = 0u32;
        let kept = trim_packet_with_clock(&events, profile, || {
            let tick = step;
            step += 1;
            if tick == 0 {
                t0
            } else {
                t0 + Duration::from_secs(5)
            }
        });
        assert_eq!(kept.len(), 2);
        assert_eq!(kept.last().unwrap().journal_seq, 2);
    }

    #[test]
    fn trim_stops_before_101st_org() {
        let profile = BatchProfile::default();
        let events: Vec<_> = (1..=105)
            .map(|i| event(i as u128, 1, i as u64, i as i64))
            .collect();
        let kept = trim_packet_with_clock(&events, profile, Instant::now);
        assert_eq!(kept.len(), MAX_ORGS_PER_PACKET);
        let orgs: BTreeSet<_> = kept.iter().map(|e| e.organization_id).collect();
        assert_eq!(orgs.len(), MAX_ORGS_PER_PACKET);
    }
}
