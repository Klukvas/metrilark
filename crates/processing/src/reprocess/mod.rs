//! Quarantine reprocess library (ticket 3-13 / ADR-0006 §9).
//!
//! Reads cleaned quarantine rows (including journal fields stored for g(j)),
//! applies the deletion-registry filter and generation fence **before** insert,
//! maps g(j) with the current `mapping_v`, writes raw/staging + `dirty_days`,
//! then `ALTER DELETE`s quarantine by `event_id` only after a successful insert.
//!
//! Pre-migration quarantine rows (`payload_format = 0` after `ADD COLUMN` defaults)
//! and rows whose `mapping_v` ≠ current are refused with an explicit code — they stay
//! in quarantine and are never rewritten with silent defaults.

use crate::mapping::{
    CURRENT_MAPPING_V, JournalEvent, MappingError, QuarantineRow, RawTarget, map_journal_event,
};
use crate::registry::RegistrySnapshot;
use crate::write::{AnalyticsWriteError, AnalyticsWriter, DirtyDays, WriteBatch};
use chrono::{DateTime, Utc};
use clickhouse::Client;
use std::collections::HashSet;
use thiserror::Error;
use uuid::Uuid;

/// Quarantine row predates journal-field columns (CH DEFAULT after ADD COLUMN).
pub const REFUSE_LEGACY_JOURNAL_FIELDS: &str = "legacy_journal_fields";
/// Quarantine row was written under a different `mapping_v` than this binary.
pub const REFUSE_MAPPING_V_MISMATCH: &str = "mapping_v_mismatch";

/// One quarantine row ready for reprocess (fields for g(j) live on the row).
#[derive(Debug, Clone, PartialEq)]
pub struct ReprocessCandidate {
    pub row: QuarantineRow,
}

impl From<QuarantineRow> for ReprocessCandidate {
    fn from(row: QuarantineRow) -> Self {
        Self { row }
    }
}

/// Active `registry_hold` rows that must not be resurrected (project / org).
///
/// Property-key holds do **not** drop rows on write (ADR-0007 §4); deleted keys
/// still come from [`RegistrySnapshot::keys_for`].
#[derive(Debug, Clone, Default)]
pub struct ReprocessHoldFilter {
    pub organizations: HashSet<Uuid>,
    pub projects: HashSet<Uuid>,
}

impl ReprocessHoldFilter {
    pub fn drops(&self, organization_id: Uuid, project_id: Uuid) -> bool {
        self.organizations.contains(&organization_id) || self.projects.contains(&project_id)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReprocessError {
    #[error(transparent)]
    Mapping(#[from] MappingError),
    #[error("reprocess write: {0}")]
    Write(String),
    #[error("reprocess clickhouse: {0}")]
    ClickHouse(String),
}

impl From<AnalyticsWriteError> for ReprocessError {
    fn from(error: AnalyticsWriteError) -> Self {
        // Closed class only — never driver text with payload (privacy.md).
        let class = if error.is_deterministic() {
            error
                .deterministic_code()
                .unwrap_or("deterministic")
                .to_owned()
        } else if error.is_temporary() {
            "temporary".to_owned()
        } else {
            "write_error".to_owned()
        };
        Self::Write(class)
    }
}

/// Crash-boundary for process tests: stop after durable INSERT, before DELETE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReprocessStopAfter {
    /// INSERT raw/staging + dirty_days, then DELETE quarantine (default).
    DeleteQuarantine,
    /// Stop after INSERT; leave quarantine rows in place (crash harness).
    AfterInsert,
}

/// Planned work for one reprocess pass (pure; no I/O).
#[derive(Debug, Clone, Default)]
pub struct ReprocessPlan {
    pub batch: WriteBatch,
    /// `event_id`s to remove from quarantine after a successful insert
    /// (mapped + discarded-by-filter). Refused rows are never listed.
    pub delete_event_ids: Vec<String>,
    pub mapped: usize,
    pub discarded: usize,
    pub failed_mapping: usize,
    pub refused_legacy: usize,
    pub refused_mapping_v: usize,
}

/// Outcome counters for audit / CLI report (no payload, no event ids).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReprocessCounts {
    pub mapped: usize,
    pub discarded: usize,
    pub failed_mapping: usize,
    pub deleted_from_quarantine: usize,
    pub refused_legacy: usize,
    pub refused_mapping_v: usize,
}

impl ReprocessCounts {
    pub fn accumulate(&mut self, other: &ReprocessCounts) {
        self.mapped += other.mapped;
        self.discarded += other.discarded;
        self.failed_mapping += other.failed_mapping;
        self.deleted_from_quarantine += other.deleted_from_quarantine;
        self.refused_legacy += other.refused_legacy;
        self.refused_mapping_v += other.refused_mapping_v;
    }
}

/// True when journal fields look like CH DEFAULT after 0003 ADD COLUMN
/// (no trustworthy g(j) identity).
pub fn is_legacy_quarantine_row(row: &QuarantineRow) -> bool {
    row.payload_format == 0
}

/// Build a plan: registry/hold filter → g(j) → dirty_days; collect delete ids.
pub fn plan_reprocess(
    candidates: &[ReprocessCandidate],
    registry: &RegistrySnapshot,
    holds: &ReprocessHoldFilter,
    now: DateTime<Utc>,
) -> Result<ReprocessPlan, ReprocessError> {
    let mut plan = ReprocessPlan::default();
    // One dirty_days row per production (project, environment, analytic_date)
    // with max cursor; staging-table rows feed no aggregate (ADR-0006 §6).
    let mut dirty = DirtyDays::default();

    for candidate in candidates {
        let row = &candidate.row;

        // Explicit refuse — leave in quarantine; never invent defaults for g(j).
        if is_legacy_quarantine_row(row) {
            plan.refused_legacy += 1;
            continue;
        }
        if row.mapping_v != CURRENT_MAPPING_V {
            plan.refused_mapping_v += 1;
            continue;
        }

        plan.delete_event_ids.push(row.event_id.clone());

        // Live-project snapshot: when non-empty, drop project_ids absent from it
        // (soft-deleted / never known) the same way as registry/hold discards.
        if (!registry.known_projects.is_empty()
            && !registry.known_projects.contains(&row.project_id))
            || holds.drops(row.organization_id, row.project_id)
            || registry.drops_event(row.organization_id, row.project_id, row.generation)
        {
            plan.discarded += 1;
            continue;
        }

        let payload_bytes = row.payload.as_bytes();
        let journal = journal_from_row(row, payload_bytes);
        let keys = registry.keys_for(row.project_id);
        match map_journal_event(&journal, CURRENT_MAPPING_V, &keys) {
            Ok(mapped) => {
                dirty.note(
                    mapped.target,
                    &mapped.row,
                    (
                        candidate.row.journal_epoch,
                        candidate.row.journal_txid,
                        candidate.row.journal_seq,
                    ),
                );
                plan.batch.push_raw(mapped.target, mapped.row);
                plan.mapped += 1;
            }
            Err(MappingError::UnsupportedPayloadFormat(_)) => {
                // Still a system-level problem for this row; keep in quarantine
                // by removing from delete list.
                plan.delete_event_ids.pop();
                plan.failed_mapping += 1;
            }
            Err(error) => {
                // Mapping still fails after the worker fix: leave in quarantine.
                let _ = error;
                plan.delete_event_ids.pop();
                plan.failed_mapping += 1;
            }
        }
    }

    plan.batch.dirty_days = dirty.into_rows(now);

    Ok(plan)
}

fn journal_from_row<'a>(row: &'a QuarantineRow, payload: &'a [u8]) -> JournalEvent<'a> {
    JournalEvent {
        organization_id: row.organization_id,
        project_id: row.project_id,
        environment_id: row.environment_id,
        generation: row.generation,
        source_class: row.source_class,
        event_id: row.event_id.as_str(),
        accepted_at: row.accepted_at,
        analytic_date: row.analytic_date,
        batch_index: row.batch_index,
        journal_epoch: row.journal_epoch,
        journal_txid: row.journal_txid,
        journal_seq: row.journal_seq,
        schema_version: row.schema_version,
        cleaner_version: row.cleaner_version,
        payload_format: row.payload_format,
        late: row.late,
        clock_skew: row.clock_skew,
        has_business_key: row.has_business_key,
        env_kind: row.env_kind,
        bill_class: row.bill_class,
        payload,
    }
}

/// Apply a plan under the ClickHouse `reprocess` user.
pub async fn apply_reprocess(
    writer: &AnalyticsWriter,
    client: &Client,
    plan: &ReprocessPlan,
    stop: ReprocessStopAfter,
) -> Result<ReprocessCounts, ReprocessError> {
    let mut insert_batch = WriteBatch {
        production: plan.batch.production.clone(),
        staging: plan.batch.staging.clone(),
        quarantine: Vec::new(),
        dirty_days: plan.batch.dirty_days.clone(),
        checkpoint: None,
    };
    // INSERT order: raw → staging → dirty_days (no quarantine / checkpoint).
    if !insert_batch.production.is_empty() {
        writer
            .insert_raw(RawTarget::Production.table(), &insert_batch.production)
            .await?;
    }
    if !insert_batch.staging.is_empty() {
        writer
            .insert_raw(RawTarget::Staging.table(), &insert_batch.staging)
            .await?;
    }
    if !insert_batch.dirty_days.is_empty() {
        writer.insert_dirty_days(&insert_batch.dirty_days).await?;
    }
    // Silence unused mut warning if clones stay empty in some paths.
    let _ = &mut insert_batch;

    if stop == ReprocessStopAfter::AfterInsert {
        return Ok(ReprocessCounts {
            mapped: plan.mapped,
            discarded: plan.discarded,
            failed_mapping: plan.failed_mapping,
            deleted_from_quarantine: 0,
            refused_legacy: plan.refused_legacy,
            refused_mapping_v: plan.refused_mapping_v,
        });
    }

    let deleted = delete_quarantine_event_ids(client, &plan.delete_event_ids).await?;
    Ok(ReprocessCounts {
        mapped: plan.mapped,
        discarded: plan.discarded,
        failed_mapping: plan.failed_mapping,
        deleted_from_quarantine: deleted,
        refused_legacy: plan.refused_legacy,
        refused_mapping_v: plan.refused_mapping_v,
    })
}

/// `ALTER TABLE quarantine DELETE` by `event_id` list (no payload in the SQL text).
pub async fn delete_quarantine_event_ids(
    client: &Client,
    event_ids: &[String],
) -> Result<usize, ReprocessError> {
    if event_ids.is_empty() {
        return Ok(0);
    }
    // One mutation per id keeps the statement free of concatenated payloads and
    // matches the ADR-0006 §9 pattern «мутация по списку event_id».
    for event_id in event_ids {
        client
            .query("ALTER TABLE quarantine DELETE WHERE event_id = {id:String}")
            .param("id", event_id.as_str())
            .execute()
            .await
            .map_err(|error| ReprocessError::ClickHouse(clickhouse_error_class(&error)))?;
    }
    Ok(event_ids.len())
}

/// Keyset cursor for quarantine `ORDER BY accepted_at ASC, event_id ASC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineKeyset {
    pub accepted_at: DateTime<Utc>,
    pub event_id: String,
}

impl QuarantineKeyset {
    pub fn from_row(row: &QuarantineRow) -> Self {
        Self {
            accepted_at: row.accepted_at,
            event_id: row.event_id.clone(),
        }
    }
}

/// True when a planned page has nothing to INSERT/DELETE (only refuses / failed mapping).
pub fn is_refuse_only_page(plan: &ReprocessPlan) -> bool {
    plan.mapped == 0 && plan.discarded == 0 && plan.delete_event_ids.is_empty()
}

const FETCH_QUARANTINE: &str = "SELECT organization_id, project_id, environment_id, generation, source_class, \
             event_id, accepted_at, analytic_date, journal_epoch, journal_txid, journal_seq, \
             ver, mapping_v, error_code, bill_class, field_path, payload, \
             batch_index, schema_version, cleaner_version, payload_format, late, clock_skew, \
             has_business_key, env_kind \
             FROM quarantine FINAL \
             ORDER BY accepted_at ASC, event_id ASC \
             LIMIT {limit:UInt64}";

const FETCH_QUARANTINE_AFTER: &str = "SELECT organization_id, project_id, environment_id, generation, source_class, \
             event_id, accepted_at, analytic_date, journal_epoch, journal_txid, journal_seq, \
             ver, mapping_v, error_code, bill_class, field_path, payload, \
             batch_index, schema_version, cleaner_version, payload_format, late, clock_skew, \
             has_business_key, env_kind \
             FROM quarantine FINAL \
             WHERE (accepted_at, event_id) > \
               (toDateTime64({after_at:String}, 6, 'UTC'), {after_id:String}) \
             ORDER BY accepted_at ASC, event_id ASC \
             LIMIT {limit:UInt64}";

/// Fetch quarantine rows (including `payload` and journal fields) under `reprocess`.
///
/// When `after` is set, uses a keyset filter past `(accepted_at, event_id)` so
/// refuse-only pages can advance without OFFSET and without spinning forever.
pub async fn fetch_quarantine(
    client: &Client,
    limit: u64,
    after: Option<&QuarantineKeyset>,
) -> Result<Vec<QuarantineRow>, ReprocessError> {
    let rows = if let Some(cursor) = after {
        // DateTime64(6) needs fractional seconds via toDateTime64(String) — see builder_live.
        let after_at = cursor
            .accepted_at
            .format("%Y-%m-%d %H:%M:%S%.6f")
            .to_string();
        client
            .query(FETCH_QUARANTINE_AFTER)
            .param("after_at", after_at.as_str())
            .param("after_id", cursor.event_id.as_str())
            .param("limit", limit)
            .fetch_all::<QuarantineRow>()
            .await
            .map_err(|error| ReprocessError::ClickHouse(clickhouse_error_class(&error)))?
    } else {
        client
            .query(FETCH_QUARANTINE)
            .param("limit", limit)
            .fetch_all::<QuarantineRow>()
            .await
            .map_err(|error| ReprocessError::ClickHouse(clickhouse_error_class(&error)))?
    };
    Ok(rows)
}

fn clickhouse_error_class(error: &clickhouse::error::Error) -> String {
    // Mirror write classification: closed token, no query text / payload.
    match crate::errors::classify_clickhouse_error(error) {
        crate::errors::WriteClass::Temporary => "temporary".to_owned(),
        crate::errors::WriteClass::Deterministic { code } => code,
    }
}

/// Remaining quarantine rows after a pass (for audit `remaining`).
/// Uses `FINAL` so post-DELETE counts are not briefly inflated.
pub async fn count_quarantine(client: &Client) -> Result<u64, ReprocessError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct One {
        n: u64,
    }
    let row = client
        // ch-lint: allow-no-project: reprocess progress counter over the whole quarantine, no rows leave the worker
        .query("SELECT count() AS n FROM quarantine FINAL")
        .fetch_one::<One>()
        .await
        .map_err(|error| ReprocessError::ClickHouse(clickhouse_error_class(&error)))?;
    Ok(row.n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::{BillClass, EnvKind, SourceClass, quarantine_row};
    use chrono::TimeZone;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn payload() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "name": "pageview",
            "occurred_at": 1_893_542_400_000_i64,
            "project_tz": "UTC",
            "day_start": "2030-01-02T00:00:00Z",
            "config_version": 4,
            "properties": {"plan": "pro"},
            "redacted_rules": {},
            "redacted_keys": {},
            "removed_keys": [],
            "device_type": "desktop"
        }))
        .expect("payload")
    }

    fn journal_event<'a>(event_id: &'a str, seq: i64, payload: &'a [u8]) -> JournalEvent<'a> {
        JournalEvent {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id,
            accepted_at: Utc.with_ymd_and_hms(2030, 1, 2, 12, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 2).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 100 + seq as u64,
            journal_seq: seq,
            schema_version: 1,
            cleaner_version: 2,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            payload,
        }
    }

    fn candidate_from(event_id: &str, seq: i64, body: &[u8]) -> ReprocessCandidate {
        let journal = journal_event(event_id, seq, body);
        let row = quarantine_row(
            &journal,
            CURRENT_MAPPING_V,
            "payload_decode",
            "/properties",
            &BTreeSet::new(),
        )
        .expect("quarantine");
        ReprocessCandidate::from(row)
    }

    #[test]
    fn plan_maps_quarantine_to_same_raw_identity() {
        let body = payload();
        let candidate = candidate_from("e-1", 10, &body);
        let journal = journal_event("e-1", 10, &body);
        let expected = map_journal_event(&journal, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap();

        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .expect("plan");
        assert_eq!(plan.mapped, 1);
        assert_eq!(plan.discarded, 0);
        assert_eq!(plan.batch.production.len(), 1);
        assert_eq!(plan.batch.production[0].event_id, expected.row.event_id);
        assert_eq!(plan.batch.production[0].ver, expected.row.ver);
        assert_eq!(
            plan.batch.production[0].accepted_at,
            expected.row.accepted_at
        );
        assert_eq!(plan.batch.dirty_days.len(), 1);
        assert_eq!(plan.delete_event_ids, vec!["e-1".to_owned()]);
    }

    #[test]
    fn staging_rows_are_reprocessed_without_a_dirty_day() {
        let body = payload();
        let mut journal = journal_event("e-stg", 12, &body);
        journal.env_kind = EnvKind::Staging;
        let row = quarantine_row(
            &journal,
            CURRENT_MAPPING_V,
            "payload_decode",
            "/properties",
            &BTreeSet::new(),
        )
        .expect("quarantine");
        let plan = plan_reprocess(
            &[ReprocessCandidate::from(row)],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .expect("plan");
        assert_eq!(plan.mapped, 1);
        assert_eq!(plan.batch.staging.len(), 1);
        assert!(plan.batch.dirty_days.is_empty());
    }

    #[test]
    fn deleted_project_is_discarded_not_inserted() {
        let body = payload();
        let candidate = candidate_from("e-del", 11, &body);
        let mut registry = RegistrySnapshot::default();
        registry.projects.insert(Uuid::from_u128(2), 1);
        let plan = plan_reprocess(
            &[candidate],
            &registry,
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .expect("plan");
        assert_eq!(plan.mapped, 0);
        assert_eq!(plan.discarded, 1);
        assert!(plan.batch.production.is_empty());
        assert!(plan.batch.dirty_days.is_empty());
        // Still removed from quarantine so it is not retried forever.
        assert_eq!(plan.delete_event_ids, vec!["e-del".to_owned()]);
    }

    #[test]
    fn hold_project_is_discarded() {
        let body = payload();
        let candidate = candidate_from("e-hold", 12, &body);
        let mut holds = ReprocessHoldFilter::default();
        holds.projects.insert(Uuid::from_u128(2));
        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &holds,
            Utc::now(),
        )
        .expect("plan");
        assert_eq!(plan.discarded, 1);
        assert_eq!(plan.mapped, 0);
    }

    #[test]
    fn double_plan_is_idempotent_on_ver() {
        let body = payload();
        let a = candidate_from("e-idem", 13, &body);
        let b = candidate_from("e-idem", 13, &body);
        let plan1 = plan_reprocess(
            std::slice::from_ref(&a),
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        let plan2 = plan_reprocess(
            std::slice::from_ref(&b),
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan1.batch.production[0].ver, plan2.batch.production[0].ver);
        assert_eq!(
            plan1.batch.production[0].event_id,
            plan2.batch.production[0].event_id
        );
    }

    #[test]
    fn deleted_property_key_stripped_on_reprocess() {
        let body = payload();
        let mut candidate = candidate_from("e-key", 14, &body);
        // Simulate quarantine payload that still mentions a key (pre-strip edge).
        candidate.row.payload = String::from_utf8(body.clone()).unwrap();
        let mut registry = RegistrySnapshot::default();
        registry
            .deleted_keys
            .entry(Uuid::from_u128(2))
            .or_default()
            .insert("plan".into());
        let plan = plan_reprocess(
            &[candidate],
            &registry,
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.mapped, 1);
        assert!(!plan.batch.production[0].properties.contains_key("plan"));
    }

    #[test]
    fn hold_property_key_is_not_treated_as_delete() {
        // ADR-0007 §4: property_key hold must not drop / strip like a deletion.
        let body = payload();
        let candidate = candidate_from("e-pk-hold", 15, &body);
        let holds = ReprocessHoldFilter::default();
        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &holds,
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.mapped, 1);
        assert!(plan.batch.production[0].properties.contains_key("plan"));
    }

    #[test]
    fn legacy_payload_format_zero_is_refused_and_kept() {
        let body = payload();
        let mut candidate = candidate_from("e-legacy", 16, &body);
        candidate.row.payload_format = 0;
        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.refused_legacy, 1);
        assert_eq!(plan.mapped, 0);
        assert!(plan.delete_event_ids.is_empty());
        assert!(plan.batch.production.is_empty());
        assert_eq!(REFUSE_LEGACY_JOURNAL_FIELDS, "legacy_journal_fields");
    }

    #[test]
    fn mapping_v_mismatch_is_refused_and_kept() {
        let body = payload();
        let mut candidate = candidate_from("e-mv", 17, &body);
        candidate.row.mapping_v = CURRENT_MAPPING_V.wrapping_add(1).max(2);
        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.refused_mapping_v, 1);
        assert_eq!(plan.mapped, 0);
        assert!(plan.delete_event_ids.is_empty());
        assert_eq!(REFUSE_MAPPING_V_MISMATCH, "mapping_v_mismatch");
    }

    #[test]
    fn unknown_project_outside_known_snapshot_is_discarded() {
        let body = payload();
        let candidate = candidate_from("e-unknown", 18, &body);
        let mut registry = RegistrySnapshot::default();
        registry.known_projects.insert(Uuid::from_u128(99));
        let plan = plan_reprocess(
            &[candidate],
            &registry,
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.discarded, 1);
        assert_eq!(plan.mapped, 0);
        assert_eq!(plan.delete_event_ids, vec!["e-unknown".to_owned()]);
    }

    #[test]
    fn empty_known_projects_does_not_filter() {
        let body = payload();
        let candidate = candidate_from("e-any", 19, &body);
        let plan = plan_reprocess(
            &[candidate],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(plan.mapped, 1);
        assert!(plan.discarded == 0);
    }

    #[test]
    fn refuse_only_page_detection() {
        let body = payload();
        let mut legacy = candidate_from("e-leg", 20, &body);
        legacy.row.payload_format = 0;
        let refuse = plan_reprocess(
            &[legacy],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert!(is_refuse_only_page(&refuse));
        let ok = plan_reprocess(
            &[candidate_from("e-ok", 21, &body)],
            &RegistrySnapshot::default(),
            &ReprocessHoldFilter::default(),
            Utc::now(),
        )
        .unwrap();
        assert!(!is_refuse_only_page(&ok));
    }

    #[test]
    fn keyset_pages_legacy_then_normal_accumulate() {
        // Simulates two keyset pages: refuse-only first, then a mappable row.
        let body = payload();
        let mut legacy = candidate_from("e-first-legacy", 30, &body);
        legacy.row.payload_format = 0;
        legacy.row.accepted_at = Utc.with_ymd_and_hms(2030, 1, 1, 10, 0, 0).unwrap();
        let mut normal = candidate_from("e-second-ok", 31, &body);
        normal.row.accepted_at = Utc.with_ymd_and_hms(2030, 1, 1, 11, 0, 0).unwrap();

        let mut totals = ReprocessCounts::default();
        for page in [vec![legacy], vec![normal]] {
            let plan = plan_reprocess(
                &page,
                &RegistrySnapshot::default(),
                &ReprocessHoldFilter::default(),
                Utc::now(),
            )
            .unwrap();
            if is_refuse_only_page(&plan) {
                totals.refused_legacy += plan.refused_legacy;
                totals.refused_mapping_v += plan.refused_mapping_v;
                totals.failed_mapping += plan.failed_mapping;
                continue;
            }
            totals.mapped += plan.mapped;
            totals.discarded += plan.discarded;
            totals.failed_mapping += plan.failed_mapping;
            totals.refused_legacy += plan.refused_legacy;
            totals.refused_mapping_v += plan.refused_mapping_v;
            assert_eq!(plan.delete_event_ids, vec!["e-second-ok".to_owned()]);
        }
        assert_eq!(totals.refused_legacy, 1);
        assert_eq!(totals.mapped, 1);
        assert_eq!(totals.discarded, 0);
    }
}
