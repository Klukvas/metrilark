//! Packet → write batch: registry fence, mapping or quarantine per record,
//! byte deltas and the checkpoint the packet's last record sets (ADR-0006 §9).

use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};
use tracing::warn;
use uuid::Uuid;

use crate::checkpoint::{CheckpointOrigin, IngestCheckpoint, PositionKind};
use crate::journal::cas::{self, ExposureMode, OrgBytesDelta};
use crate::journal::covered;
use crate::journal::cycle::CycleError;
use crate::journal::read::{LoadedEvent, SnapshotMeta};
use crate::registry::{OrphanTracker, RegistrySnapshot};
use crate::resilience::{MappedOrQuarantine, ResilienceError};
use crate::write::{DirtyDays, WriteBatch};

pub(super) type NextPos = (Option<u64>, Option<i64>, Option<DateTime<Utc>>);

pub(super) struct BuiltBatch {
    pub(super) batch: WriteBatch,
    /// Parallel to `batch.production` for CH bisect → quarantine.
    pub(super) production_events: Vec<LoadedEvent>,
    /// Parallel to `batch.staging` for CH bisect → quarantine.
    pub(super) staging_events: Vec<LoadedEvent>,
    pub(super) deltas: Vec<OrgBytesDelta>,
    pub(super) next: NextPos,
    pub(super) min_at: Option<DateTime<Utc>>,
    pub(super) mode: ExposureMode,
}

/// Build the write batch of a packet. `classify` maps or quarantines one
/// record ([`crate::resilience::classify_row`] in the cycle); a quarantined
/// record still counts as processed, so the cursor passes it (ADR-0006 §3).
pub(super) fn build_batch<C>(
    snap: &SnapshotMeta,
    events: &[LoadedEvent],
    stream: &str,
    processed_until: DateTime<Utc>,
    registry: &RegistrySnapshot,
    mut orphans: Option<&mut OrphanTracker>,
    classify: C,
) -> Result<BuiltBatch, CycleError>
where
    C: Fn(&LoadedEvent, &BTreeSet<&str>) -> Result<MappedOrQuarantine, ResilienceError>,
{
    let origin = CheckpointOrigin {
        dataset_id: snap.meta.dataset_id,
        activation_id: snap.meta.activation_id,
    };
    let written_at = crate::clock::now();
    let mut batch = WriteBatch::default();
    let mut production_events = Vec::new();
    let mut staging_events = Vec::new();
    let mut bytes: BTreeMap<(Uuid, i16), i64> = BTreeMap::new();
    let mut min_at: Option<DateTime<Utc>> = None;

    for event in events {
        // Generation fence / org delete BEFORE quarantine (ADR-0006 §9).
        if registry.drops_event(event.organization_id, event.project_id, event.generation) {
            continue;
        }
        if !registry.known_projects.is_empty()
            && !registry.known_projects.contains(&event.project_id)
        {
            if let Some(tracker) = orphans.as_deref_mut() {
                let _ = tracker.note_unknown(event.project_id, Utc::now());
            } else {
                warn!(
                    target: "metrilark_processing::registry",
                    code = "unknown_project_id",
                    project_id = %event.project_id,
                    "unknown project_id written; alerting"
                );
            }
        }
        let keys = registry.keys_for(event.project_id);
        match classify(event, &keys)? {
            MappedOrQuarantine::Mapped(mapped) => {
                match mapped.target {
                    crate::mapping::RawTarget::Production => production_events.push(event.clone()),
                    crate::mapping::RawTarget::Staging => staging_events.push(event.clone()),
                }
                batch.push_raw(mapped.target, mapped.row);
            }
            MappedOrQuarantine::Quarantined(row) => batch.quarantine.push(*row),
        }
        let lane = OrgBytesDelta::lane_for(event.env_kind, event.bill_class);
        *bytes.entry((event.organization_id, lane)).or_default() += i64::from(event.record_bytes);
        min_at = Some(match min_at {
            None => event.accepted_at,
            Some(m) => m.min(event.accepted_at),
        });
    }

    // A replay below the covered cut was counted when it was first exposed.
    let covered = events
        .last()
        .is_some_and(|last| covered::is_covered(snap, last));
    if covered {
        bytes.clear();
        min_at = None;
    }
    let deltas: Vec<_> = bytes
        .into_iter()
        .map(|((organization_id, lane), bytes)| OrgBytesDelta {
            organization_id,
            lane,
            bytes,
        })
        .collect();
    cas::require_org_limit(&deltas)?;

    let (next, mode, checkpoint) = if let Some(last) = events.last() {
        // ADR-0006 «Запись» п. 3: every day the batch writes to `events_raw`
        // carries the batch's last cursor, the one its checkpoint records.
        batch.dirty_days = DirtyDays::of_production(
            &batch.production,
            (snap.meta.epoch as u32, last.journal_txid, last.journal_seq),
        )
        .into_rows(written_at);
        let cp = IngestCheckpoint::known(
            origin,
            stream,
            snap.meta.epoch as u32,
            (last.journal_txid, last.journal_seq),
            last.accepted_at,
            (processed_until, written_at),
        )
        .map_err(|e| CycleError::Checkpoint(e.to_string()))?;
        (
            (
                Some(last.journal_txid),
                Some(last.journal_seq),
                Some(last.accepted_at),
            ),
            if covered {
                ExposureMode::AlreadyCovered
            } else {
                ExposureMode::Advancing
            },
            cp,
        )
    } else {
        let cp = match snap.cursor.timestamp_state {
            crate::journal::read::TimestampState::Bottom => IngestCheckpoint::bootstrap_bottom(
                origin,
                stream,
                snap.meta.epoch as u32,
                processed_until,
                written_at,
            ),
            crate::journal::read::TimestampState::RestoredMissing => {
                IngestCheckpoint::restored_missing(
                    origin,
                    stream,
                    snap.meta.epoch as u32,
                    (
                        snap.cursor.txid.expect("validated"),
                        snap.cursor.seq.expect("validated"),
                    ),
                    (processed_until, written_at),
                )
            }
            crate::journal::read::TimestampState::Known => IngestCheckpoint::known(
                origin,
                stream,
                snap.meta.epoch as u32,
                (
                    snap.cursor.txid.expect("validated"),
                    snap.cursor.seq.expect("validated"),
                ),
                snap.cursor.accepted_at.expect("known"),
                (processed_until, written_at),
            ),
        }
        .map_err(|e| CycleError::Checkpoint(e.to_string()))?;
        (
            (snap.cursor.txid, snap.cursor.seq, snap.cursor.accepted_at),
            ExposureMode::Empty,
            cp,
        )
    };
    debug_assert_eq!(
        checkpoint.position_kind == PositionKind::BootstrapBottom,
        next.0.is_none()
    );
    batch.checkpoint = Some(checkpoint);

    Ok(BuiltBatch {
        batch,
        production_events,
        staging_events,
        deltas,
        next,
        min_at,
        mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::read::{CursorPosition, HighwaterView, Origin, TimestampState};
    use crate::journal::restart_tracker::fake::FakeRestartRow;
    use crate::journal::restart_tracker::{
        RestartStore, RestartTracker, StartContext, row_after_cas,
    };
    use crate::mapping::{
        BillClass, EnvKind, JournalEvent, MappedRow, MappingError, SourceClass, map_journal_event,
    };
    use crate::resilience::{
        MAPPING_PANIC_CODE, RestartPlan, WORKER_CRASH_CODE, classify_row, map_or_quarantine_with,
    };
    use chrono::TimeZone;

    const PAYLOAD: &[u8] = br#"{"name":"pageview","occurred_at":1893456000000,"project_tz":"UTC","day_start":"2030-01-01T00:00:00Z","config_version":1,"redacted_rules":{},"redacted_keys":{},"removed_keys":[],"device_type":"desktop","properties":{}}"#;

    fn origin() -> Origin {
        Origin {
            dataset_id: Uuid::from_u128(10),
            activation_id: Uuid::from_u128(11),
            epoch: 1,
        }
    }

    fn snapshot_at(txid: u64, seq: i64) -> SnapshotMeta {
        let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        SnapshotMeta {
            t_k: at,
            horizon: 1_000,
            xmax: 1_000,
            flush_lsn: "0/0".into(),
            meta: origin(),
            cursor: CursorPosition {
                origin: origin(),
                timestamp_state: TimestampState::Known,
                txid: Some(txid),
                seq: Some(seq),
                accepted_at: Some(at),
                processed_until: None,
                registry_seq: 0,
            },
            highwater: HighwaterView {
                origin: origin(),
                txid: Some(txid),
                seq: Some(seq),
                exposure_txid: Some(txid),
                exposure_seq: Some(seq),
                qualified_floor_p: None,
                exposure_state: "known".into(),
            },
        }
    }

    fn event(label: &str, seq: i64) -> LoadedEvent {
        LoadedEvent {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: format!("{label}-{seq:012}"),
            accepted_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 5,
            journal_seq: seq,
            schema_version: 1,
            cleaner_version: 1,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            record_bytes: 200,
            payload: PAYLOAD.to_vec(),
        }
    }

    fn build<C>(snap: &SnapshotMeta, events: &[LoadedEvent], classify: C) -> BuiltBatch
    where
        C: Fn(&LoadedEvent, &BTreeSet<&str>) -> Result<MappedOrQuarantine, ResilienceError>,
    {
        let processed_until = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        build_batch(
            snap,
            events,
            "test-stream",
            processed_until,
            &RegistrySnapshot::default(),
            None,
            classify,
        )
        .expect("batch")
    }

    /// Failpoint: mapping panics on one event id and maps every other record.
    fn panics_on(
        poison: &str,
    ) -> impl Fn(&JournalEvent<'_>, u16, &BTreeSet<&str>) -> Result<MappedRow, MappingError> + '_
    {
        move |journal, mapping_v, keys| {
            assert_ne!(journal.event_id, poison, "mapping failpoint");
            map_journal_event(journal, mapping_v, keys)
        }
    }

    #[test]
    fn a_replay_below_the_highwater_is_already_covered_without_counts() {
        // Cursor rolled back to (5, 10); the highwater stays at (5, 13).
        let mut snap = snapshot_at(5, 10);
        snap.highwater.txid = Some(5);
        snap.highwater.seq = Some(13);
        snap.highwater.exposure_seq = Some(13);
        let events = [event("ok", 11), event("ok", 12), event("ok", 13)];
        let built = build(&snap, &events, classify_row_default);
        assert_eq!(built.mode, ExposureMode::AlreadyCovered);
        assert_eq!(built.next.1, Some(13));
        assert!(built.deltas.is_empty(), "bytes were counted when exposed");
        assert_eq!(built.min_at, None);
        // The rows are still written: the replay restores lost ClickHouse rows.
        assert_eq!(built.batch.production.len(), 3);
        // One record past the cut is an ordinary advancing packet.
        let past = [event("ok", 14)];
        let advancing = build(&snap, &past, classify_row_default);
        assert_eq!(advancing.mode, ExposureMode::Advancing);
        assert_eq!(advancing.deltas.iter().map(|d| d.bytes).sum::<i64>(), 200);
    }

    fn classify_row_default(
        event: &LoadedEvent,
        keys: &BTreeSet<&str>,
    ) -> Result<MappedOrQuarantine, ResilienceError> {
        map_or_quarantine_with(event, keys, map_journal_event)
    }

    #[test]
    fn mapping_panic_quarantines_the_row_and_the_cursor_passes_it() {
        let snap = snapshot_at(5, 10);
        let events = [event("ok", 11), event("poison", 12), event("ok", 13)];
        let poison = events[1].event_id.clone();
        let mapper = panics_on(&poison);
        let built = build(&snap, &events, |event, keys| {
            map_or_quarantine_with(event, keys, &mapper)
        });

        assert_eq!(built.batch.quarantine.len(), 1);
        let row = &built.batch.quarantine[0];
        assert_eq!(row.event_id, poison);
        assert_eq!(row.error_code, MAPPING_PANIC_CODE);
        let raw: Vec<_> = built
            .batch
            .production
            .iter()
            .map(|r| r.journal_seq)
            .collect();
        assert_eq!(raw, vec![11, 13], "the other rows of the packet are mapped");
        assert_eq!(built.production_events.len(), 2);
        assert_eq!(built.mode, ExposureMode::Advancing);
        assert_eq!(
            built.next.1,
            Some(13),
            "cursor moves past the panicking row"
        );
        let checkpoint = built.batch.checkpoint.as_ref().expect("checkpoint");
        assert_eq!(checkpoint.journal_seq, Some(13));
        assert_eq!(built.deltas.iter().map(|d| d.bytes).sum::<i64>(), 600);
    }

    /// One simulated worker cycle and what came of it.
    #[derive(Debug, PartialEq, Eq)]
    enum Turn {
        /// The process died mapping the packet (the failpoint): no CAS.
        Crash(RestartPlan, i64, usize),
        /// The cycle committed: plan, first record, records.
        Commit(RestartPlan, i64, usize),
    }

    struct Journal {
        events: Vec<LoadedEvent>,
        poison: String,
        profile: crate::batch::BatchProfile,
        row: FakeRestartRow,
        cursor: i64,
        quarantined: Vec<(String, String)>,
        mapped: Vec<i64>,
        turns: Vec<Turn>,
        /// An unrelated process death (deploy, OOM elsewhere) on this record,
        /// once.
        kill_once: Option<i64>,
    }

    impl Journal {
        fn new(seqs: std::ops::RangeInclusive<i64>, poison_seq: i64, max_rows: u32) -> Self {
            let events: Vec<_> = seqs
                .map(|seq| event(if seq == poison_seq { "poison" } else { "ok" }, seq))
                .collect();
            let poison = events
                .iter()
                .find(|e| e.journal_seq == poison_seq)
                .expect("poison in range")
                .event_id
                .clone();
            Self {
                cursor: events[0].journal_seq - 1,
                events,
                poison,
                profile: crate::batch::BatchProfile {
                    max_rows,
                    ..crate::batch::BatchProfile::default()
                },
                row: FakeRestartRow::default(),
                quarantined: Vec::new(),
                mapped: Vec::new(),
                turns: Vec::new(),
                kill_once: None,
            }
        }

        /// Run one process until it crashes or the journal is drained.
        /// Returns false once nothing is left to read.
        async fn run_process(&mut self) -> bool {
            let mut tracker = RestartTracker::new();
            loop {
                let fetched: Vec<_> = self
                    .events
                    .iter()
                    .filter(|e| e.journal_seq > self.cursor)
                    .cloned()
                    .collect();
                if fetched.is_empty() {
                    return false;
                }
                let packet = crate::journal::cycle::trim_packet_with_clock(
                    &fetched,
                    self.profile,
                    std::time::Instant::now,
                );
                let context = StartContext {
                    cursor: (Some(5), Some(self.cursor)),
                    fetched: &fetched,
                    packet,
                };
                let starts = tracker
                    .starts_with(&mut self.row, &origin(), context)
                    .await
                    .expect("count start");
                let plan = RestartPlan::for_start(starts);
                let packet = plan.trim(packet);
                let first = packet[0].journal_seq;
                let maps_poison = plan != RestartPlan::QuarantineFirst
                    && packet.iter().any(|e| e.event_id == self.poison);
                let killed = self.kill_once == Some(first);
                if killed {
                    self.kill_once = None;
                }
                if maps_poison || killed {
                    self.turns.push(Turn::Crash(plan, first, packet.len()));
                    return true;
                }
                let built = build(&snapshot_at(5, self.cursor), packet, |event, keys| {
                    classify_row(plan, event, keys)
                });
                self.turns.push(Turn::Commit(plan, first, packet.len()));
                self.quarantined.extend(
                    built
                        .batch
                        .quarantine
                        .iter()
                        .map(|q| (q.event_id.clone(), q.error_code.clone())),
                );
                self.mapped
                    .extend(built.batch.production.iter().map(|r| r.journal_seq));
                let next = (built.next.0, built.next.1);
                self.row
                    .reset(row_after_cas(next, starts.single_row_until))
                    .await
                    .expect("cas reset");
                self.cursor = next.1.expect("advanced");
            }
        }
    }

    /// Gate 3-08 M2 follow-up (ADR-0006 «Проверки» п. 14): the poison is the
    /// 5th record of a 10-record packet. Three crashes on the packet → one
    /// record at a time; the 4 healthy records before it pass with no new
    /// crash, two more crashes on the poison quarantine it (one could be an
    /// unrelated process death), the rest of the packet goes one by one, and
    /// full packets resume after the packet's end.
    #[tokio::test]
    async fn poison_deep_in_a_packet_costs_five_crashes() {
        let mut journal = Journal::new(11..=23, 15, 10);
        let mut processes = 0;
        while journal.run_process().await {
            processes += 1;
            assert!(processes < 20, "crash loop: {:?}", journal.turns);
        }

        use RestartPlan::{Packet, QuarantineFirst, SingleRow};
        let mut expected = vec![
            Turn::Crash(Packet, 11, 10),
            Turn::Crash(Packet, 11, 10),
            Turn::Crash(Packet, 11, 10),
        ];
        expected.extend((11..=14).map(|seq| Turn::Commit(SingleRow, seq, 1)));
        expected.push(Turn::Crash(SingleRow, 15, 1));
        expected.push(Turn::Crash(SingleRow, 15, 1));
        expected.push(Turn::Commit(QuarantineFirst, 15, 1));
        expected.extend((16..=20).map(|seq| Turn::Commit(SingleRow, seq, 1)));
        expected.push(Turn::Commit(Packet, 21, 3));
        assert_eq!(journal.turns, expected);

        let crashes = journal
            .turns
            .iter()
            .filter(|t| matches!(t, Turn::Crash(..)))
            .count();
        assert_eq!(crashes, 5);
        assert_eq!(
            journal.quarantined,
            vec![(journal.poison.clone(), WORKER_CRASH_CODE.to_owned())]
        );
        let healthy: Vec<_> = (11..=23).filter(|seq| *seq != 15).collect();
        assert_eq!(journal.mapped, healthy);
        assert_eq!(journal.row.row, Some(((Some(5), Some(23)), 0)));
    }

    /// Gate 3-08 review: one unrelated process death on a healthy record
    /// inside the range retries it; only the poison is quarantined.
    #[tokio::test]
    async fn one_unrelated_death_in_the_range_quarantines_nothing_healthy() {
        let mut journal = Journal::new(11..=23, 15, 10);
        journal.kill_once = Some(13);
        let mut processes = 0;
        while journal.run_process().await {
            processes += 1;
            assert!(processes < 20, "crash loop: {:?}", journal.turns);
        }
        assert!(
            journal.turns.windows(2).any(|pair| pair
                == [
                    Turn::Crash(RestartPlan::SingleRow, 13, 1),
                    Turn::Commit(RestartPlan::SingleRow, 13, 1),
                ]),
            "{:?}",
            journal.turns
        );
        assert_eq!(
            journal.quarantined,
            vec![(journal.poison.clone(), WORKER_CRASH_CODE.to_owned())]
        );
        let healthy: Vec<_> = (11..=23).filter(|seq| *seq != 15).collect();
        assert_eq!(journal.mapped, healthy);
    }

    /// Gate 3-08 m2: failed cycles that return an error (ClickHouse down) are
    /// retried by the same process and must not count as restarts.
    #[tokio::test]
    async fn retries_in_one_process_do_not_count_as_restarts() {
        let events: Vec<_> = (11..=13).map(|seq| event("ok", seq)).collect();
        let mut row = FakeRestartRow::default();
        let mut tracker = RestartTracker::new();
        for _ in 0..10 {
            let context = StartContext {
                cursor: (Some(5), Some(10)),
                fetched: &events,
                packet: &events,
            };
            let starts = tracker
                .starts_with(&mut row, &origin(), context)
                .await
                .expect("count start");
            assert_eq!(RestartPlan::for_start(starts), RestartPlan::Packet);
        }
        assert_eq!(row.bumps, 1, "one bump per process and position");
        assert_eq!(row.row, Some(((Some(5), Some(10)), 1)));
    }
}
