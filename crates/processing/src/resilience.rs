//! Quarantine retries, bisect, safeguard and restart single-row path (ADR-0006 §9).

use crate::journal::read::LoadedEvent;
use crate::journal::restart_tracker::PositionStarts;
use crate::mapping::{
    CURRENT_MAPPING_V, JournalEvent, MappedRow, MappingError, QuarantineRow, map_journal_event,
    quarantine_row,
};
use crate::write::{AnalyticsWriteError, AnalyticsWriter, WriteBatch};
use metrilark_core::telemetry::catch_unwind_logged;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use thiserror::Error;
use uuid::Uuid;

/// Deterministic mapping attempts before quarantine (ADR-0006 §9).
pub const MAPPING_ATTEMPTS: u32 = 3;

/// Crash restarts at one cursor position that force single-row processing.
pub const SINGLE_ROW_AFTER_RESTARTS: i16 = 3;

/// Crashes on one record in single-row mode before it is quarantined. Two,
/// not one: a single unrelated process death (deploy, SIGKILL, OOM in another
/// job, leader handover) must not quarantine a healthy record.
pub const CRASH_QUARANTINE_AFTER_RESTARTS: i16 = 2;

/// Log code of a mapping panic caught and turned into quarantine: a warning,
/// not the process-wide "panic" alert.
pub const MAPPING_PANIC_CAUGHT_CODE: &str = "mapping_panic_caught";

/// Quarantine code and field path for a record whose mapping panicked.
pub const MAPPING_PANIC_CODE: &str = "mapping_panic";
pub const MAPPING_PANIC_PATH: &str = "mapping";
/// Quarantine code and field path for the record the worker crashed on in
/// single-row mode (OOM, abort: nothing to catch in-process).
pub const WORKER_CRASH_CODE: &str = "worker_crash";
pub const WORKER_CRASH_PATH: &str = "row";

/// Safeguard: quarantine share of the packet.
pub const SAFEGUARD_SHARE: f64 = 0.01;
/// Safeguard: absolute quarantine count in one packet (with share).
pub const SAFEGUARD_PACKET_MIN: usize = 100;
/// Safeguard: quarantine rows in a rolling hour.
pub const SAFEGUARD_HOUR_MAX: usize = 1000;
/// Single-tenant exception: ≥90 % of quarantined rows from one project → page only.
pub const SAFEGUARD_SINGLE_TENANT_SHARE: f64 = 0.90;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResilienceError {
    #[error("safeguard tripped: quarantined {quarantined} of {packet} (hour {hour_total})")]
    Safeguard {
        quarantined: usize,
        packet: usize,
        hour_total: usize,
    },
    /// Deterministic CH code could not be pinned to a row (ADR-0006 §9 leaf).
    /// Stops the job with an alert — never soft-continue without progress.
    #[error("clickhouse bisect could not localize row")]
    BisectUnlocalized,
    #[error("system invariant: {0}")]
    SystemInvariant(&'static str),
}

/// Rolling hour counter for the safeguard.
#[derive(Debug, Default, Clone)]
pub struct SafeguardState {
    /// (unix_hour, count) buckets.
    buckets: VecDeque<(i64, usize)>,
}

impl SafeguardState {
    pub fn record(&mut self, now: chrono::DateTime<chrono::Utc>, n: usize) {
        let hour = now.timestamp().div_euclid(3600);
        if let Some(back) = self.buckets.back_mut() {
            if back.0 == hour {
                back.1 = back.1.saturating_add(n);
            } else {
                self.buckets.push_back((hour, n));
            }
        } else {
            self.buckets.push_back((hour, n));
        }
        while let Some(front) = self.buckets.front() {
            if hour - front.0 > 1 {
                self.buckets.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn hour_total(&self) -> usize {
        self.buckets.iter().map(|(_, n)| *n).sum()
    }
}

/// Quarantine rows a cycle committed (`quarantine_rate_high`).
pub const QUARANTINED_ROWS_COUNTER: &str = "processing_quarantined_rows_total";
/// Packets over a safeguard limit that went on because one project made up at
/// least 90 % of the rows (`quarantine_breaker_one_project`).
pub const BREAKER_SINGLE_PROJECT_COUNTER: &str =
    "processing_quarantine_breaker_single_project_total";

/// Counted once the checkpoint of the cycle is in: a packet retried before
/// that re-inserts its quarantine rows and would count them twice.
pub fn count_quarantined_rows(rows: usize) {
    if rows > 0 {
        metrics::counter!(QUARANTINED_ROWS_COUNTER).increment(rows as u64);
    }
}

/// Acts on a safeguard verdict: a trip is the stop error, the single-project
/// case is counted and logged, a clean packet passes.
pub fn enforce_safeguard(
    verdict: SafeguardVerdict,
    quarantined: usize,
    packet: usize,
    hour_total: usize,
) -> Result<(), ResilienceError> {
    match verdict {
        SafeguardVerdict::Continue => Ok(()),
        SafeguardVerdict::Trip => Err(ResilienceError::Safeguard {
            quarantined,
            packet,
            hour_total,
        }),
        SafeguardVerdict::SingleProject => {
            metrics::counter!(BREAKER_SINGLE_PROJECT_COUNTER).increment(1);
            tracing::warn!(
                target: "metrilark_processing::resilience",
                code = "quarantine_breaker_one_project",
                quarantined,
                packet,
                hour_total,
                "quarantine over the safeguard limit from one project; worker goes on"
            );
            Ok(())
        }
    }
}

/// What the quarantine safeguard makes of one packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeguardVerdict {
    /// Under the share and hour limits.
    Continue,
    /// A limit is over and the rows come from many projects: stop.
    Trip,
    /// A limit is over but at least 90 % of the rows come from one project:
    /// page only, the worker goes on (ADR-0006 п. 9).
    SingleProject,
}

impl SafeguardVerdict {
    /// Only [`SafeguardVerdict::Trip`] stops the worker, as `true` did before
    /// the single-project case was told apart.
    pub fn stops(self) -> bool {
        self == Self::Trip
    }
}

/// Decide whether the safeguard must stop the worker without advancing the cursor.
///
/// Kept as the public bool of the library (`tests/e5_unit.rs`); the cycle reads
/// [`safeguard_verdict`] to tell a single-project page from a clean packet.
pub fn safeguard_should_stop(
    packet_len: usize,
    quarantined: &[QuarantineRow],
    hour_total_after: usize,
) -> bool {
    safeguard_verdict(packet_len, quarantined, hour_total_after).stops()
}

/// The three-way outcome behind [`safeguard_should_stop`].
pub fn safeguard_verdict(
    packet_len: usize,
    quarantined: &[QuarantineRow],
    hour_total_after: usize,
) -> SafeguardVerdict {
    let n = quarantined.len();
    if n == 0 {
        return SafeguardVerdict::Continue;
    }
    let share_trip = packet_len > 0
        && (n as f64) / (packet_len as f64) > SAFEGUARD_SHARE
        && n > SAFEGUARD_PACKET_MIN;
    let hour_trip = hour_total_after > SAFEGUARD_HOUR_MAX;
    if !share_trip && !hour_trip {
        return SafeguardVerdict::Continue;
    }
    // ≥90 % one project → page only, do not stop.
    let mut by_project: BTreeMap<Uuid, usize> = BTreeMap::new();
    for row in quarantined {
        *by_project.entry(row.project_id).or_default() += 1;
    }
    if let Some((_, max)) = by_project.iter().max_by_key(|(_, c)| *c)
        && (*max as f64) / (n as f64) >= SAFEGUARD_SINGLE_TENANT_SHARE
    {
        return SafeguardVerdict::SingleProject;
    }
    SafeguardVerdict::Trip
}

/// Map one event with up to three in-memory attempts; quarantine on failure.
pub fn map_or_quarantine(
    event: &LoadedEvent,
    deleted_keys: &BTreeSet<&str>,
) -> Result<MappedOrQuarantine, ResilienceError> {
    map_or_quarantine_with(event, deleted_keys, map_journal_event)
}

/// [`map_or_quarantine`] with the mapping function injected (tests use a
/// panicking one).
///
/// g is pure, so a panic inside it is a deterministic failure of this record,
/// like a mapping error: it is caught, retried in memory and quarantined. An
/// uncaught panic would kill the worker on every restart at this position and
/// stop processing for every tenant (gate 3-08 M2).
pub fn map_or_quarantine_with<F>(
    event: &LoadedEvent,
    deleted_keys: &BTreeSet<&str>,
    map: F,
) -> Result<MappedOrQuarantine, ResilienceError>
where
    F: Fn(&JournalEvent<'_>, u16, &BTreeSet<&str>) -> Result<MappedRow, MappingError>,
{
    if !supported_format(event.payload_format) {
        return Err(ResilienceError::SystemInvariant(
            "unsupported payload_format",
        ));
    }
    let journal = event.as_journal_event();
    let mut failure = None;
    for _ in 0..MAPPING_ATTEMPTS {
        // The panic payload is dropped unread: it may carry property values.
        // Logged as a `mapping_panic_caught` warning, not the "panic" alert:
        // the record is quarantined and processing goes on.
        let attempt = catch_unwind_logged(
            MAPPING_PANIC_CAUGHT_CODE,
            AssertUnwindSafe(|| map(&journal, CURRENT_MAPPING_V, deleted_keys)),
        );
        match attempt {
            Ok(Ok(mapped)) => return Ok(MappedOrQuarantine::Mapped(Box::new(mapped))),
            Ok(Err(MappingError::UnsupportedPayloadFormat(_))) => {
                return Err(ResilienceError::SystemInvariant(
                    "unsupported payload_format",
                ));
            }
            Ok(Err(error)) => failure = Some(mapping_error_code(&error)),
            Err(_) => failure = Some((MAPPING_PANIC_CODE, MAPPING_PANIC_PATH)),
        }
    }
    let (code, path) = failure.expect("at least one attempt");
    let row = quarantine_caught(&journal, code, path, deleted_keys)?;
    Ok(MappedOrQuarantine::Quarantined(Box::new(row)))
}

/// Quarantine the record the worker crashed on in single-row mode, without
/// mapping it again (ADR-0006 §9, «Аварийный перезапуск на одной позиции»).
pub fn crash_quarantine(
    event: &LoadedEvent,
    deleted_keys: &BTreeSet<&str>,
) -> Result<QuarantineRow, ResilienceError> {
    quarantine_caught(
        &event.as_journal_event(),
        WORKER_CRASH_CODE,
        WORKER_CRASH_PATH,
        deleted_keys,
    )
}

/// Build the quarantine row. It re-decodes the payload, so a panic there is
/// caught too: the worker stops on an invariant instead of crash-looping.
fn quarantine_caught(
    journal: &JournalEvent<'_>,
    code: &str,
    path: &str,
    deleted_keys: &BTreeSet<&str>,
) -> Result<QuarantineRow, ResilienceError> {
    let built = catch_unwind(AssertUnwindSafe(|| {
        quarantine_row(journal, CURRENT_MAPPING_V, code, path, deleted_keys)
    }));
    match built {
        Ok(Ok(row)) => Ok(row),
        Ok(Err(MappingError::UnsupportedPayloadFormat(_))) => Err(
            ResilienceError::SystemInvariant("unsupported payload_format"),
        ),
        Ok(Err(_)) | Err(_) => Err(ResilienceError::SystemInvariant(
            "quarantine row requires decodable payload",
        )),
    }
}

/// Map or quarantine one record of the packet under the restart plan.
pub fn classify_row(
    plan: RestartPlan,
    event: &LoadedEvent,
    deleted_keys: &BTreeSet<&str>,
) -> Result<MappedOrQuarantine, ResilienceError> {
    match plan {
        RestartPlan::QuarantineFirst => Ok(MappedOrQuarantine::Quarantined(Box::new(
            crash_quarantine(event, deleted_keys)?,
        ))),
        RestartPlan::Packet | RestartPlan::SingleRow => map_or_quarantine(event, deleted_keys),
    }
}

#[derive(Debug)]
pub enum MappedOrQuarantine {
    Mapped(Box<crate::mapping::MappedRow>),
    Quarantined(Box<QuarantineRow>),
}

fn supported_format(format: u16) -> bool {
    format == crate::mapping::PAYLOAD_FORMAT_CURRENT
        || format == crate::mapping::PAYLOAD_FORMAT_PREVIOUS
}

fn mapping_error_code(error: &MappingError) -> (&'static str, &'static str) {
    match error {
        MappingError::Payload(_) => ("payload_decode", "payload"),
        MappingError::ConfigVersionRange => ("config_version", "config_version"),
        MappingError::MappingVersion { .. } => ("mapping_v", "mapping_v"),
        MappingError::UnsupportedPayloadFormat(_) => ("payload_format", "payload_format"),
    }
}

/// Bisect a packet on a deterministic ClickHouse code until bad rows are isolated.
///
/// If a singleton passes after a multi-row failure, the error is not localizable
/// (`temporary = true`). The cycle maps that to [`ResilienceError::BisectUnlocalized`]
/// (stop + alert) so the job does not soft-spin without progress.
pub async fn insert_raw_with_bisect(
    writer: &AnalyticsWriter,
    table: &str,
    rows: &[crate::mapping::RawEvent],
    events: &[LoadedEvent],
    registry: &crate::registry::RegistrySnapshot,
) -> Result<BisectOutcome, ResilienceWriteError> {
    if rows.len() != events.len() {
        return Err(ResilienceError::SystemInvariant("raw rows/events length mismatch").into());
    }
    if rows.is_empty() {
        return Ok(BisectOutcome {
            written: Vec::new(),
            quarantined: Vec::new(),
            temporary: false,
        });
    }
    match writer.insert_raw(table, rows).await {
        Ok(()) => Ok(BisectOutcome {
            written: rows.to_vec(),
            quarantined: Vec::new(),
            temporary: false,
        }),
        Err(error) if error.is_deterministic() => {
            if rows.len() == 1 {
                let event = &events[0];
                let code = error
                    .deterministic_code()
                    .unwrap_or("clickhouse_deterministic");
                let deleted = registry.keys_for(event.project_id);
                let q = quarantine_row(
                    &event.as_journal_event(),
                    CURRENT_MAPPING_V,
                    code,
                    "row",
                    &deleted,
                )
                .map_err(|e| AnalyticsWriteError::Mapping(e.to_string()))
                .map_err(ResilienceWriteError::Write)?;
                Ok(BisectOutcome {
                    written: Vec::new(),
                    quarantined: vec![q],
                    temporary: false,
                })
            } else {
                let mid = rows.len() / 2;
                let left = Box::pin(insert_raw_with_bisect(
                    writer,
                    table,
                    &rows[..mid],
                    &events[..mid],
                    registry,
                ))
                .await?;
                if left.temporary {
                    return Ok(BisectOutcome {
                        written: Vec::new(),
                        quarantined: Vec::new(),
                        temporary: true,
                    });
                }
                let right = Box::pin(insert_raw_with_bisect(
                    writer,
                    table,
                    &rows[mid..],
                    &events[mid..],
                    registry,
                ))
                .await?;
                if right.temporary {
                    return Ok(BisectOutcome {
                        written: Vec::new(),
                        quarantined: Vec::new(),
                        temporary: true,
                    });
                }
                // Parent failed but both halves wrote every row with no quarantine:
                // the deterministic code did not pin to a row.
                let temporary = left.quarantined.is_empty()
                    && right.quarantined.is_empty()
                    && left.written.len() == mid
                    && right.written.len() == rows.len() - mid;
                if temporary {
                    return Ok(BisectOutcome {
                        written: Vec::new(),
                        quarantined: Vec::new(),
                        temporary: true,
                    });
                }
                Ok(BisectOutcome {
                    written: left.written.into_iter().chain(right.written).collect(),
                    quarantined: left
                        .quarantined
                        .into_iter()
                        .chain(right.quarantined)
                        .collect(),
                    temporary: false,
                })
            }
        }
        Err(error) => {
            // Temporary (or unknown): whole packet retries; never quarantine here.
            Err(ResilienceWriteError::Write(error))
        }
    }
}

#[derive(Debug, Clone)]
pub struct BisectOutcome {
    pub written: Vec<crate::mapping::RawEvent>,
    pub quarantined: Vec<QuarantineRow>,
    /// True when a singleton passed but a larger packet failed → unlocalized.
    pub temporary: bool,
}

/// Insert production/staging with bisect. Quarantined rows append to
/// `batch.quarantine`; raw vectors are cleared after a successful lane write.
///
/// Does **not** write quarantine or checkpoint — caller runs the safeguard,
/// then [`finish_batch_tail`].
pub async fn write_raw_lanes_with_bisect(
    writer: &AnalyticsWriter,
    batch: &mut WriteBatch,
    production_events: &[LoadedEvent],
    staging_events: &[LoadedEvent],
    registry: &crate::registry::RegistrySnapshot,
) -> Result<(), ResilienceWriteError> {
    if batch.production.len() != production_events.len() {
        return Err(ResilienceError::SystemInvariant("production lane length mismatch").into());
    }
    if batch.staging.len() != staging_events.len() {
        return Err(ResilienceError::SystemInvariant("staging lane length mismatch").into());
    }

    if !batch.production.is_empty() {
        let outcome = insert_raw_with_bisect(
            writer,
            crate::mapping::RawTarget::Production.table(),
            &batch.production,
            production_events,
            registry,
        )
        .await?;
        if outcome.temporary {
            return Err(ResilienceWriteError::Resilience(
                ResilienceError::BisectUnlocalized,
            ));
        }
        batch.quarantine.extend(outcome.quarantined);
        batch.production.clear();
    }
    if !batch.staging.is_empty() {
        let outcome = insert_raw_with_bisect(
            writer,
            crate::mapping::RawTarget::Staging.table(),
            &batch.staging,
            staging_events,
            registry,
        )
        .await?;
        if outcome.temporary {
            return Err(ResilienceWriteError::Resilience(
                ResilienceError::BisectUnlocalized,
            ));
        }
        batch.quarantine.extend(outcome.quarantined);
        batch.staging.clear();
    }
    Ok(())
}

/// Insert quarantine and `dirty_days` (if any), then the checkpoint, honouring
/// crash-boundary stops (ADR-0006 «Запись» п. 2–4).
pub async fn finish_batch_tail(
    writer: &AnalyticsWriter,
    batch: &WriteBatch,
    stop: crate::write::WriteStopAfter,
) -> Result<(), AnalyticsWriteError> {
    if stop == crate::write::WriteStopAfter::Raw {
        return Ok(());
    }
    if !batch.quarantine.is_empty() {
        writer.insert_quarantine(&batch.quarantine).await?;
    }
    if !batch.dirty_days.is_empty() {
        writer.insert_dirty_days(&batch.dirty_days).await?;
    }
    if stop == crate::write::WriteStopAfter::BeforeCheckpoint {
        return Ok(());
    }
    if let Some(checkpoint) = &batch.checkpoint {
        writer.insert_checkpoint(checkpoint).await?;
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ResilienceWriteError {
    #[error(transparent)]
    Write(#[from] AnalyticsWriteError),
    #[error(transparent)]
    Resilience(#[from] ResilienceError),
}

/// What the worker does at a cursor position, from the crash restarts there
/// (ADR-0006 §9: after 3 restarts in a row — one record at a time, and the
/// record the worker crashes on goes to quarantine).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartPlan {
    /// Outside a single-row range: the whole packet, mapped as usual.
    Packet,
    /// Inside the range of a packet that crashed 3 times: one record, mapped.
    SingleRow,
    /// Single-row attempts at this record crashed twice: it is the one the
    /// worker dies on, so it is quarantined unmapped and the cursor moves on.
    QuarantineFirst,
}

impl RestartPlan {
    pub fn for_start(start: PositionStarts) -> Self {
        match start.single_row_until {
            None => Self::Packet,
            Some(_) if start.restarts() < CRASH_QUARANTINE_AFTER_RESTARTS => Self::SingleRow,
            Some(_) => Self::QuarantineFirst,
        }
    }

    /// Cap the packet to its first record outside [`RestartPlan::Packet`].
    pub fn trim(self, events: &[LoadedEvent]) -> &[LoadedEvent] {
        match self {
            Self::Packet => events,
            Self::SingleRow | Self::QuarantineFirst => &events[..events.len().min(1)],
        }
    }
}

/// Build a write batch from mapped / quarantined rows (shared by cycle + tests).
pub fn push_mapped(batch: &mut WriteBatch, mapped: crate::mapping::MappedRow) {
    batch.push_raw(mapped.target, mapped.row);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::read::LoadedEvent;
    use crate::mapping::{BillClass, EnvKind, RawEvent, SourceClass};
    use crate::write::RawInsertFault;
    use chrono::{TimeZone, Utc};
    use clickhouse::Client;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn loaded(event_id: &str, seq: i64) -> LoadedEvent {
        LoadedEvent {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: event_id.into(),
            accepted_at: Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 1,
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
            payload: br#"{"name":"pageview","occurred_at":1893456000000,"project_tz":"UTC","day_start":"2030-01-01T00:00:00Z","config_version":1,"redacted_rules":{},"redacted_keys":{},"removed_keys":[],"device_type":"desktop","properties":{}}"#.to_vec(),
        }
    }

    fn raw_from(event: &LoadedEvent) -> RawEvent {
        RawEvent {
            organization_id: event.organization_id,
            project_id: event.project_id,
            environment_id: event.environment_id,
            generation: event.generation,
            source_class: event.source_class,
            event_id: event.event_id.clone(),
            accepted_at: event.accepted_at,
            analytic_date: event.analytic_date,
            project_tz: "UTC".into(),
            batch_index: event.batch_index,
            journal_txid: event.journal_txid,
            journal_seq: event.journal_seq,
            ver: 1,
            mapping_v: CURRENT_MAPPING_V,
            schema_version: event.schema_version,
            cleaner_version: event.cleaner_version,
            config_version: 1,
            visitor_id: None,
            name: "pageview".into(),
            occurred_at: event.accepted_at,
            t_raw: event.accepted_at,
            late: false,
            clock_skew: false,
            host: String::new(),
            path: String::new(),
            referrer_host: String::new(),
            referrer_source: String::new(),
            utm_source: String::new(),
            utm_medium: String::new(),
            utm_campaign: String::new(),
            utm_term: String::new(),
            utm_content: String::new(),
            r#ref: String::new(),
            browser: String::new(),
            os: String::new(),
            browser_major: 0,
            os_major: 0,
            device_type: crate::mapping::DeviceType::Desktop,
            properties: Default::default(),
            redacted_rules: Default::default(),
            redacted_keys: Default::default(),
            removed_keys: Vec::new(),
            has_business_key: false,
            bill_class: event.bill_class,
            pageview_id: String::new(),
            engaged_ms: 0,
        }
    }

    #[tokio::test]
    async fn bisect_quarantines_each_faulted_row() {
        let ids = ["bad-aaaaaaaaaaaa", "bad-bbbbbbbbbbbb", "bad-cccccccccccc"];
        let events: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| loaded(id, i as i64 + 1))
            .collect();
        let rows: Vec<_> = events.iter().map(raw_from).collect();
        let writer = AnalyticsWriter::new(Client::default()).with_raw_fault(RawInsertFault {
            event_ids: ids.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>(),
            code: "TYPE_MISMATCH".into(),
        });
        let outcome = insert_raw_with_bisect(
            &writer,
            "events_raw",
            &rows,
            &events,
            &crate::registry::RegistrySnapshot::default(),
        )
        .await
        .expect("bisect");
        assert!(!outcome.temporary);
        assert!(outcome.written.is_empty());
        assert_eq!(outcome.quarantined.len(), 3);
        assert!(
            outcome
                .quarantined
                .iter()
                .all(|q| q.error_code == "TYPE_MISMATCH")
        );
    }

    fn q(project: u128) -> QuarantineRow {
        QuarantineRow {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(project),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: crate::mapping::SourceClass::PublicBrowser,
            event_id: "e".into(),
            accepted_at: Utc::now(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap(),
            journal_epoch: 1,
            journal_txid: 1,
            journal_seq: 1,
            ver: 1,
            mapping_v: 1,
            error_code: "payload_decode".into(),
            bill_class: crate::mapping::BillClass::Billable,
            field_path: "payload".into(),
            payload: "{}".into(),
            batch_index: 0,
            schema_version: 1,
            cleaner_version: 1,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: crate::mapping::EnvKind::Production,
        }
    }

    #[test]
    fn safeguard_trips_on_share_and_count() {
        // Spread across projects so single-tenant exception does not apply.
        let rows: Vec<_> = (0..101).map(|i| q(1 + (i % 5) as u128)).collect();
        assert_eq!(safeguard_verdict(10_000, &rows, 0), SafeguardVerdict::Trip);
    }

    #[test]
    fn safeguard_skips_single_tenant() {
        let rows: Vec<_> = (0..200).map(|_| q(42)).collect();
        let verdict = safeguard_verdict(10_000, &rows, 0);
        assert_eq!(verdict, SafeguardVerdict::SingleProject);
        assert!(!verdict.stops());
        assert!(!safeguard_should_stop(10_000, &rows, 0));
    }

    #[test]
    fn safeguard_trips_on_hour_cap() {
        let rows = vec![q(1), q(2)];
        let verdict = safeguard_verdict(10, &rows, SAFEGUARD_HOUR_MAX + 1);
        assert_eq!(verdict, SafeguardVerdict::Trip);
        assert!(verdict.stops());
        assert!(safeguard_should_stop(10, &rows, SAFEGUARD_HOUR_MAX + 1));
    }

    #[test]
    fn safeguard_hour_cap_with_one_project_is_single_project() {
        let rows = vec![q(7), q(7)];
        assert_eq!(
            safeguard_verdict(10, &rows, SAFEGUARD_HOUR_MAX + 1),
            SafeguardVerdict::SingleProject
        );
    }

    #[test]
    fn safeguard_under_limits_and_empty_continue() {
        assert_eq!(safeguard_verdict(10, &[], 5000), SafeguardVerdict::Continue);
        let rows = vec![q(1), q(2)];
        assert_eq!(
            safeguard_verdict(10_000, &rows, 2),
            SafeguardVerdict::Continue
        );
    }

    #[test]
    fn single_project_verdict_counts_and_goes_on_while_a_trip_stops_uncounted() {
        use crate::job::metric_capture::Captured;
        let captured = Captured::run(|| {
            assert_eq!(
                enforce_safeguard(SafeguardVerdict::Continue, 1, 10, 1),
                Ok(())
            );
            assert_eq!(
                enforce_safeguard(SafeguardVerdict::SingleProject, 200, 10_000, 200),
                Ok(())
            );
            assert_eq!(
                enforce_safeguard(SafeguardVerdict::Trip, 200, 10_000, 200),
                Err(ResilienceError::Safeguard {
                    quarantined: 200,
                    packet: 10_000,
                    hour_total: 200,
                })
            );
        });
        assert_eq!(captured.counter(BREAKER_SINGLE_PROJECT_COUNTER), 1.0);
    }

    #[test]
    fn quarantined_rows_counter_adds_rows_and_skips_zero() {
        use crate::job::metric_capture::Captured;
        let captured = Captured::run(|| {
            count_quarantined_rows(0);
            count_quarantined_rows(3);
            count_quarantined_rows(2);
        });
        assert_eq!(captured.counter(QUARANTINED_ROWS_COUNTER), 5.0);
        let captured = Captured::run(|| count_quarantined_rows(0));
        assert_eq!(captured.gauge(QUARANTINED_ROWS_COUNTER), None);
    }

    #[test]
    fn only_a_trip_stops() {
        assert!(SafeguardVerdict::Trip.stops());
        assert!(!SafeguardVerdict::SingleProject.stops());
        assert!(!SafeguardVerdict::Continue.stops());
    }

    #[test]
    fn single_row_range_then_crash_quarantine() {
        let start = |starts, single_row_until| PositionStarts {
            starts,
            single_row_until,
            bumped: true,
        };
        assert_eq!(RestartPlan::for_start(start(9, None)), RestartPlan::Packet);
        let range = Some((5, 20));
        // One crash on the record may be an unrelated process death: retry it.
        for starts in [1, 2] {
            assert_eq!(
                RestartPlan::for_start(start(starts, range)),
                RestartPlan::SingleRow
            );
        }
        // Two crashes on the same record: it is the one the worker dies on.
        assert_eq!(
            RestartPlan::for_start(start(3, range)),
            RestartPlan::QuarantineFirst
        );

        let events: Vec<_> = (1..=3)
            .map(|seq| loaded(&format!("evt-{seq:012}"), seq))
            .collect();
        assert_eq!(RestartPlan::Packet.trim(&events).len(), 3);
        for plan in [RestartPlan::SingleRow, RestartPlan::QuarantineFirst] {
            let kept = plan.trim(&events);
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].journal_seq, 1);
            assert!(plan.trim(&[]).is_empty());
        }
    }

    fn panicking_map(
        _: &JournalEvent<'_>,
        _: u16,
        _: &BTreeSet<&str>,
    ) -> Result<MappedRow, MappingError> {
        panic!("mapping failpoint")
    }

    #[test]
    fn mapping_panic_is_caught_retried_and_quarantined() {
        let event = loaded("panic-aaaaaaaaaaa", 7);
        let calls = AtomicU32::new(0);
        let outcome = map_or_quarantine_with(&event, &BTreeSet::new(), |journal, v, keys| {
            calls.fetch_add(1, Ordering::SeqCst);
            panicking_map(journal, v, keys)
        })
        .expect("panic must not escape mapping");
        assert_eq!(calls.load(Ordering::SeqCst), MAPPING_ATTEMPTS);
        let MappedOrQuarantine::Quarantined(row) = outcome else {
            panic!("panicking mapping must quarantine");
        };
        assert_eq!(row.error_code, MAPPING_PANIC_CODE);
        assert_eq!(row.field_path, MAPPING_PANIC_PATH);
        assert_eq!(row.event_id, event.event_id);
        assert_eq!(row.journal_seq, 7);
    }

    #[test]
    fn mapping_that_panics_once_then_maps_is_not_quarantined() {
        let event = loaded("flaky-aaaaaaaaaaa", 1);
        let calls = AtomicU32::new(0);
        let outcome = map_or_quarantine_with(&event, &BTreeSet::new(), |journal, v, keys| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                panicking_map(journal, v, keys)
            } else {
                map_journal_event(journal, v, keys)
            }
        })
        .expect("map");
        assert!(matches!(outcome, MappedOrQuarantine::Mapped(_)));
    }

    #[test]
    fn crash_plan_quarantines_first_record_unmapped() {
        let event = loaded("crash-aaaaaaaaaaa", 4);
        let MappedOrQuarantine::Quarantined(row) =
            classify_row(RestartPlan::QuarantineFirst, &event, &BTreeSet::new())
                .expect("crash quarantine")
        else {
            panic!("crash plan must quarantine");
        };
        assert_eq!(row.error_code, WORKER_CRASH_CODE);
        assert_eq!(row.field_path, WORKER_CRASH_PATH);
        assert_eq!(row.journal_seq, 4);
        // The same healthy record maps normally in single-row mode.
        assert!(matches!(
            classify_row(RestartPlan::SingleRow, &event, &BTreeSet::new()).expect("map"),
            MappedOrQuarantine::Mapped(_)
        ));
    }

    #[test]
    fn crash_quarantine_redacts_deleted_keys() {
        let mut event = loaded("crash-bbbbbbbbbbb", 5);
        event.payload = br#"{"name":"pageview","occurred_at":1893456000000,"project_tz":"UTC","day_start":"2030-01-01T00:00:00Z","config_version":1,"redacted_rules":{},"redacted_keys":{},"removed_keys":[],"device_type":"desktop","properties":{"secret_key":"v","plan":"pro"}}"#.to_vec();
        let deleted: BTreeSet<&str> = ["secret_key"].into_iter().collect();
        let row = crash_quarantine(&event, &deleted).expect("crash quarantine");
        assert!(!row.payload.contains("secret_key"));
        assert!(row.payload.contains("plan"));
    }
}
