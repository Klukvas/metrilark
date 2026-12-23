//! 3-07 S7 and ADR-0006 «Проверка» п. 9: journal records of release N−1
//! against the worker of release N (operations «Выкат, откат и
//! совместимость версий»: the worker reads `payload_format` f and f−1, and
//! `mapping_v` is the same in N−1 and N).
//!
//! [`SNAPSHOT`] freezes, per record shape, up to [`PER_SHAPE`] journal
//! records of the golden cases as the N−1 journal writer wrote them, with
//! the RowBinary row the N−1 worker mapped each to (or its mapping error).
//! - offline (`offline.rs`): worker N maps every frozen record to the same
//!   RowBinary bytes, or to the same error;
//! - per golden case: the journal records N writes equal the frozen ones
//!   (all but the journal position), so a worker N−1 reads them as it read
//!   its own; every raw row in ClickHouse is the product mapping of its
//!   journal record, whole; ClickHouse returns, for one record of each
//!   shape, exactly the RowBinary bytes of the mapping;
//! - at the end: every shape seen live is frozen, and every frozen record
//!   was met again.
//!
//! A run of the worker binary of N−1 against records of N needs a binary
//! archive (NOT_TESTED, `faults_runtime::NOT_TESTED`). Freeze again with
//! `METRILARK_E2E_FREEZE_JOURNAL=<path>` (such a run never passes) when a
//! release label allows a change of the records.
use super::chain::CaseRun;
use super::report::{Outcome, Verdict};
use super::warehouse;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_processing::{
    BillClass, CURRENT_MAPPING_V, CursorPosition, EnvKind, LoadedEvent, RawEvent, RawTarget,
    SourceClass, TimestampState, close_snapshot, fetch_events, map_journal_event, open_snapshot,
    raw_event_rowbinary,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The frozen N−1 journal records (`compat/journal-n1.json`).
pub const SNAPSHOT: &str = include_str!("compat/journal-n1.json");
/// Capture mode: the path to write a new snapshot to.
const FREEZE: &str = "METRILARK_E2E_FREEZE_JOURNAL";
/// Records frozen per shape.
const PER_SHAPE: usize = 2;
/// Journal rows of one case read at most.
const READ_LIMIT: i64 = 100_000;
const RAW_EVENTS: &str = include_str!("sql/raw_events.ch.sql");
const RAW_EVENTS_STAGING: &str = include_str!("sql/raw_events_staging.ch.sql");
const RAW_BYTES: &str = include_str!("sql/raw_event_bytes.ch.sql");
const RAW_BYTES_STAGING: &str = include_str!("sql/raw_event_bytes_staging.ch.sql");

/// One journal record, every column the worker reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub source_class: i8,
    pub event_id: String,
    pub accepted_micros: i64,
    pub analytic_date: String,
    pub batch_index: u16,
    pub journal_epoch: u32,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub payload_format: u16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    pub env_kind: i8,
    pub bill_class: i8,
    pub record_bytes: u32,
    /// The cleaned payload, UTF-8 JSON as stored.
    pub payload: String,
}

/// A frozen record and what the N−1 worker made of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frozen {
    pub case: String,
    pub shape: String,
    pub record: Record,
    /// `events_raw` or `events_raw_staging` and the row's RowBinary hex; or
    /// the mapping error.
    pub mapped: Result<(String, String), String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub mapping_v: u16,
    pub records: Vec<Frozen>,
}

pub fn snapshot() -> Snapshot {
    serde_json::from_str(SNAPSHOT).expect("compat/journal-n1.json")
}

fn record(event: &LoadedEvent) -> Record {
    Record {
        organization_id: event.organization_id,
        project_id: event.project_id,
        environment_id: event.environment_id,
        generation: event.generation,
        source_class: event.source_class.into(),
        event_id: event.event_id.clone(),
        accepted_micros: event.accepted_at.timestamp_micros(),
        analytic_date: event.analytic_date.to_string(),
        batch_index: event.batch_index,
        journal_epoch: event.journal_epoch,
        journal_txid: event.journal_txid,
        journal_seq: event.journal_seq,
        schema_version: event.schema_version,
        cleaner_version: event.cleaner_version,
        payload_format: event.payload_format,
        late: event.late,
        clock_skew: event.clock_skew,
        has_business_key: event.has_business_key,
        env_kind: event.env_kind.into(),
        bill_class: event.bill_class as i8,
        record_bytes: event.record_bytes,
        payload: String::from_utf8(event.payload.clone()).expect("UTF-8 payload"),
    }
}

/// The record as the worker loads it.
pub fn loaded(record: &Record) -> LoadedEvent {
    let code = |value: i8| i16::from(value);
    LoadedEvent {
        organization_id: record.organization_id,
        project_id: record.project_id,
        environment_id: record.environment_id,
        generation: record.generation,
        source_class: SourceClass::from_code(code(record.source_class)).expect("source_class"),
        event_id: record.event_id.clone(),
        accepted_at: DateTime::<Utc>::from_timestamp_micros(record.accepted_micros)
            .expect("accepted_at"),
        analytic_date: record
            .analytic_date
            .parse::<NaiveDate>()
            .expect("analytic_date"),
        batch_index: record.batch_index,
        journal_epoch: record.journal_epoch,
        journal_txid: record.journal_txid,
        journal_seq: record.journal_seq,
        schema_version: record.schema_version,
        cleaner_version: record.cleaner_version,
        payload_format: record.payload_format,
        late: record.late,
        clock_skew: record.clock_skew,
        has_business_key: record.has_business_key,
        env_kind: EnvKind::from_code(code(record.env_kind)).expect("env_kind"),
        bill_class: BillClass::from_code(code(record.bill_class)).expect("bill_class"),
        record_bytes: record.record_bytes,
        payload: record.payload.clone().into_bytes(),
    }
}

fn to_hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn table(target: RawTarget) -> &'static str {
    match target {
        RawTarget::Production => "events_raw",
        RawTarget::Staging => "events_raw_staging",
    }
}

/// What worker N makes of a record: the target table and RowBinary hex of
/// the raw row, or the mapping error. The registry has no deleted keys in
/// the golden cases.
pub fn map(event: &LoadedEvent) -> Result<(String, String), String> {
    let mapped = map_journal_event(
        &event.as_journal_event(),
        CURRENT_MAPPING_V,
        &BTreeSet::new(),
    )
    .map_err(|error| error.to_string())?;
    let bytes = raw_event_rowbinary(&mapped.row)?;
    Ok((table(mapped.target).to_owned(), to_hex(bytes)))
}

fn shape(record: &Record, mapped: &Result<(String, String), String>) -> String {
    format!(
        "class{} env{} bill{} late={} skew={} business_key={} schema{} payload{} cleaner{} {}",
        record.source_class,
        record.env_kind,
        record.bill_class,
        record.late,
        record.clock_skew,
        record.has_business_key,
        record.schema_version,
        record.payload_format,
        record.cleaner_version,
        match mapped {
            Ok((table, _)) => table.as_str(),
            Err(_) => "quarantine",
        }
    )
}

/// The record without its journal position, which differs run to run.
fn unplaced(record: &Record) -> Record {
    Record {
        journal_epoch: 0,
        journal_txid: 0,
        journal_seq: 0,
        ..record.clone()
    }
}

/// Offline: worker N maps every frozen record as worker N−1 did.
pub fn frozen_failures() -> Vec<String> {
    let snapshot = snapshot();
    let mut failures = Vec::new();
    if snapshot.mapping_v != CURRENT_MAPPING_V {
        failures.push(format!(
            "frozen at mapping_v {}, worker maps {CURRENT_MAPPING_V}: a new mapping_v needs a release label and a frozen snapshot of its own",
            snapshot.mapping_v
        ));
    }
    if snapshot.records.is_empty() {
        failures.push("no frozen record".to_owned());
    }
    for frozen in &snapshot.records {
        let mapped = map(&loaded(&frozen.record));
        if mapped != frozen.mapped {
            failures.push(format!(
                "{} {} ({}): N−1 {:?}, N {mapped:?}",
                frozen.case, frozen.record.event_id, frozen.shape, frozen.mapped
            ));
        }
    }
    failures
}

/// What the live checks of the whole run met.
#[derive(Debug, Default)]
pub struct CompatTally {
    cases: usize,
    live_shapes: BTreeSet<String>,
    met: usize,
    /// Capture mode: the records to freeze, by shape.
    capture: BTreeMap<String, Vec<Frozen>>,
}

impl CompatTally {
    /// Every live shape is frozen, every frozen record was met again; in
    /// capture mode, writes the snapshot and fails.
    pub fn outcome(&self) -> Outcome {
        let what = "journal records N−1 and N".to_owned();
        if let Ok(path) = std::env::var(FREEZE) {
            let records: Vec<Frozen> = self.capture.values().flatten().cloned().collect();
            let snapshot = Snapshot {
                mapping_v: CURRENT_MAPPING_V,
                records,
            };
            let text = serde_json::to_string_pretty(&snapshot).expect("snapshot JSON");
            std::fs::write(&path, text + "\n").unwrap_or_else(|error| panic!("{path}: {error}"));
            return Outcome::new(
                "compat",
                what,
                Verdict::Failed(format!(
                    "{FREEZE}={path}: froze {} records, which is not a pass",
                    snapshot.records.len()
                )),
            );
        }
        let snapshot = snapshot();
        let frozen: BTreeSet<&str> = snapshot.records.iter().map(|f| f.shape.as_str()).collect();
        let mut failures = Vec::new();
        let unfrozen: Vec<&String> = self
            .live_shapes
            .iter()
            .filter(|shape| !frozen.contains(shape.as_str()))
            .collect();
        if !unfrozen.is_empty() {
            failures.push(format!(
                "shapes written by N but not frozen from N−1: {unfrozen:?}"
            ));
        }
        if self.met != snapshot.records.len() || self.cases == 0 {
            failures.push(format!(
                "{} of {} frozen records met again in {} cases",
                self.met,
                snapshot.records.len(),
                self.cases
            ));
        }
        let verdict = if failures.is_empty() {
            Verdict::Passed
        } else {
            Verdict::Failed(failures.join("\n"))
        };
        Outcome::new(
            "compat",
            format!(
                "{what}: {} frozen records met again in {} cases, {} live shapes all frozen",
                self.met,
                self.cases,
                self.live_shapes.len()
            ),
            verdict,
        )
    }
}

impl CaseRun<'_> {
    /// Every journal record of the case, read as the worker reads them.
    async fn journal_records(&self) -> Vec<LoadedEvent> {
        let mut connection = self.worker_journal.acquire().await.expect("worker_reader");
        let snapshot = open_snapshot(&mut connection)
            .await
            .expect("journal snapshot");
        let bottom = CursorPosition {
            origin: snapshot.cursor.origin.clone(),
            timestamp_state: TimestampState::Bottom,
            txid: None,
            seq: None,
            accepted_at: None,
            processed_until: None,
            registry_seq: snapshot.cursor.registry_seq,
        };
        let events = fetch_events(
            &mut connection,
            &bottom,
            snapshot.horizon,
            u32::try_from(snapshot.meta.epoch).expect("epoch"),
            READ_LIMIT,
        )
        .await
        .expect("journal records");
        close_snapshot(&mut connection)
            .await
            .expect("close the journal snapshot");
        events
    }

    async fn stored_rows(&self) -> BTreeMap<String, Vec<RawEvent>> {
        let projects = self.projects();
        let admin = warehouse::admin();
        let production: Vec<RawEvent> = admin
            .query(RAW_EVENTS)
            .param("projects", &projects)
            .fetch_all()
            .await
            .expect("raw rows");
        let staging: Vec<RawEvent> = admin
            .query(RAW_EVENTS_STAGING)
            .param("projects", &projects)
            .fetch_all()
            .await
            .expect("staging rows");
        BTreeMap::from([
            ("events_raw".to_owned(), production),
            ("events_raw_staging".to_owned(), staging),
        ])
    }

    /// The RowBinary bytes ClickHouse returns for the stored row of `event`.
    async fn stored_bytes(&self, table: &str, event: &LoadedEvent) -> String {
        let admin = warehouse::admin();
        let query = if table == "events_raw" {
            admin.query(RAW_BYTES)
        } else {
            admin.query(RAW_BYTES_STAGING)
        };
        let bytes = query
            .param("project", event.project_id)
            .param("environment", event.environment_id)
            .param("event_id", &event.event_id)
            .param("accepted_micros", event.accepted_at.timestamp_micros())
            .fetch_bytes("RowBinary")
            .expect("RowBinary query")
            .collect()
            .await
            .expect("RowBinary bytes");
        to_hex(bytes)
    }

    /// S7 for one golden case, at its end.
    pub(super) async fn compat(&self, tally: &mut CompatTally) -> Outcome {
        let events = self.journal_records().await;
        let stored = self.stored_rows().await;
        let frozen = snapshot();
        let mut failures = Vec::new();
        let mut expected: BTreeMap<String, Vec<RawEvent>> = BTreeMap::new();
        let mut sampled = BTreeSet::new();
        let mut met = 0;
        for event in &events {
            let live = record(event);
            let mapped = map(event);
            let shape = shape(&live, &mapped);
            tally.live_shapes.insert(shape.clone());
            if let Ok(mapped) = map_journal_event(
                &event.as_journal_event(),
                CURRENT_MAPPING_V,
                &BTreeSet::new(),
            ) {
                expected
                    .entry(table(mapped.target).to_owned())
                    .or_default()
                    .push(mapped.row);
            }
            if let Ok((table, bytes)) = &mapped
                && sampled.insert(shape.clone())
            {
                let actual = self.stored_bytes(table, event).await;
                if &actual != bytes {
                    failures.push(format!(
                        "{}: ClickHouse RowBinary {actual}, mapping {bytes}",
                        live.event_id
                    ));
                }
            }
            for old in frozen.records.iter().filter(|f| f.case == self.name) {
                let same_event = old.record.environment_id == live.environment_id
                    && old.record.source_class == live.source_class
                    && old.record.event_id == live.event_id
                    && old.record.accepted_micros == live.accepted_micros;
                if same_event {
                    met += 1;
                    if unplaced(&old.record) != unplaced(&live) || old.shape != shape {
                        failures.push(format!(
                            "{}: N−1 {:?}\nN {:?}",
                            live.event_id, old.record, live
                        ));
                    }
                }
            }
            let slot = tally.capture.entry(shape.clone()).or_default();
            if slot.len() < PER_SHAPE {
                slot.push(Frozen {
                    case: self.name.clone(),
                    shape,
                    record: live,
                    mapped,
                });
            }
        }
        let wanted = frozen
            .records
            .iter()
            .filter(|f| f.case == self.name)
            .count();
        if met != wanted {
            failures.push(format!("{met} of {wanted} frozen records met again"));
        }
        tally.met += met;
        tally.cases += 1;
        for (table, mut rows) in expected {
            let mut actual = stored.get(&table).cloned().unwrap_or_default();
            let key = |row: &RawEvent| (row.journal_txid, row.journal_seq);
            rows.sort_by_key(key);
            actual.sort_by_key(key);
            if rows != actual {
                failures.push(format!(
                    "{table}: {} stored rows differ from the mapping of {} journal records",
                    actual.len(),
                    rows.len()
                ));
            }
        }
        let verdict = if failures.is_empty() {
            Verdict::Passed
        } else {
            Verdict::Failed(failures.join("\n"))
        };
        Outcome::new(
            &self.name,
            format!(
                "journal records N−1 and N: {} records, {met} frozen met again, raw rows are their mapping",
                events.len()
            ),
            verdict,
        )
    }
}
