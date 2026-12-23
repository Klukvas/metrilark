//! Quarantine reprocess CP path under `cp_operator_cli` (ticket 3-13).
//!
//! - Requires `maintenance_pause` job `all` or `deletion_runner` (same lock as
//!   the day builder and deletion runner); checked before every batch.
//! - Loads `deletion_registry` / `registry_hold` / live projects in one
//!   REPEATABLE READ READ ONLY transaction (refreshed between batches).
//! - Writes `operator_event` with reprocessed/remaining/refused counts and no payload.

use chrono::Utc;
use clickhouse::Client;
use metrilark_processing::{
    AnalyticsWriter, QuarantineKeyset, RegistrySnapshot, ReprocessCandidate, ReprocessCounts,
    ReprocessError, ReprocessHoldFilter, ReprocessStopAfter, apply_reprocess, count_quarantine,
    fetch_quarantine, is_refuse_only_page, plan_reprocess, sqlx_error_class,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::HashSet;
use thiserror::Error;
use tracing::info;
use uuid::Uuid;

/// Closed action name for the operator journal (data-model `operator_event`).
pub const REPROCESS_AUDIT_ACTION: &str = "quarantine.reprocess";

/// Default ClickHouse fetch size for one CLI batch.
pub const DEFAULT_REPROCESS_BATCH_SIZE: u64 = 1_000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MaintenancePauseError {
    #[error("reprocess requires maintenance_pause job 'all' or 'deletion_runner'")]
    Missing,
    #[error("reprocess maintenance_pause: {0}")]
    Db(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReprocessContextError {
    #[error(transparent)]
    Pause(#[from] MaintenancePauseError),
    #[error("reprocess context: {0}")]
    Db(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OperatorAuditError {
    #[error("reprocess audit: {0}")]
    Db(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReprocessRunError {
    #[error(transparent)]
    Pause(#[from] MaintenancePauseError),
    #[error(transparent)]
    Context(#[from] ReprocessContextError),
    #[error(transparent)]
    Audit(#[from] OperatorAuditError),
    #[error("reprocess clickhouse: {0}")]
    ClickHouse(String),
    #[error("reprocess write: {0}")]
    Write(String),
}

impl From<ReprocessError> for ReprocessRunError {
    fn from(error: ReprocessError) -> Self {
        match error {
            ReprocessError::ClickHouse(code) => Self::ClickHouse(code),
            ReprocessError::Write(code) => Self::Write(code),
            ReprocessError::Mapping(_) => Self::Write("mapping".to_owned()),
        }
    }
}

/// Pure check used by unit tests and by the live SELECT.
pub fn reprocess_paused<'a>(jobs: impl IntoIterator<Item = &'a str>) -> bool {
    jobs.into_iter()
        .any(|job| job == "all" || job == "deletion_runner")
}

/// Refuse unless `all` or `deletion_runner` is present (CLI: before work and
/// before each batch).
pub async fn assert_reprocess_maintenance_pause(
    pool: &PgPool,
) -> Result<(), MaintenancePauseError> {
    let rows = sqlx::query!(
        "/*cp:reprocess_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('all','deletion_runner')"
    )
    .fetch_all(pool)
    .await
    .map_err(|error| MaintenancePauseError::Db(sqlx_error_class(&error).to_owned()))?;
    if reprocess_paused(rows.iter().map(|row| row.job.as_str())) {
        Ok(())
    } else {
        Err(MaintenancePauseError::Missing)
    }
}

/// Snapshot for one reprocess pass under the operator pool.
#[derive(Debug, Clone)]
pub struct ReprocessOperatorContext {
    pub registry: RegistrySnapshot,
    pub holds: ReprocessHoldFilter,
}

/// Load deletion registry, property-key deletions, live projects, and active
/// org/project holds under one REPEATABLE READ READ ONLY transaction.
/// Property-key holds are intentionally ignored here (ADR-0007 §4 — not a delete).
pub async fn load_reprocess_snapshot(
    pool: &PgPool,
) -> Result<ReprocessOperatorContext, ReprocessContextError> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(|error| ReprocessContextError::Db(sqlx_error_class(&error).to_owned()))?;

    let registry_rows = sqlx::query!(
        "/*cp:reprocess_deletion_registry*/ SELECT registry_seq,kind,organization_id,project_id,up_to_generation,key_name FROM public.deletion_registry WHERE registry_seq >= 0 ORDER BY registry_seq"
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| ReprocessContextError::Db(sqlx_error_class(&error).to_owned()))?;

    let project_rows = sqlx::query!(
        "/*cp:reprocess_known_projects*/ SELECT id FROM public.project WHERE deleted_at IS NULL"
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| ReprocessContextError::Db(sqlx_error_class(&error).to_owned()))?;

    let hold_rows = sqlx::query!(
        "/*cp:reprocess_registry_hold*/ SELECT kind,organization_id,project_id FROM public.registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL AND kind IN ('organization','project')"
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| ReprocessContextError::Db(sqlx_error_class(&error).to_owned()))?;

    tx.commit()
        .await
        .map_err(|error| ReprocessContextError::Db(sqlx_error_class(&error).to_owned()))?;

    let mut registry = RegistrySnapshot {
        known_projects: HashSet::new(),
        ..RegistrySnapshot::default()
    };
    for row in &project_rows {
        registry.known_projects.insert(row.id);
    }
    for row in &registry_rows {
        registry.registry_seq = registry.registry_seq.max(row.registry_seq);
        match row.kind.as_str() {
            "organization" => {
                if let Some(org) = row.organization_id {
                    registry.organizations.insert(org);
                }
            }
            "project" => {
                if let (Some(project), Some(up_to)) = (row.project_id, row.up_to_generation) {
                    let up_to = u64::try_from(up_to).unwrap_or(u64::MAX);
                    registry
                        .projects
                        .entry(project)
                        .and_modify(|g| *g = (*g).max(up_to))
                        .or_insert(up_to);
                }
            }
            "property_key" => {
                if let (Some(project), Some(key)) = (row.project_id, row.key_name.clone()) {
                    registry
                        .deleted_keys
                        .entry(project)
                        .or_default()
                        .insert(key);
                }
            }
            _ => {
                // `user` and future kinds: fence does not drop analytics rows here.
                info!(
                    target: "metrilark_processing::registry",
                    kind = %row.kind,
                    seq = row.registry_seq,
                    "registry kind ignored by write filter"
                );
            }
        }
    }

    let mut holds = ReprocessHoldFilter {
        organizations: HashSet::new(),
        projects: HashSet::new(),
    };
    for row in &hold_rows {
        match row.kind.as_str() {
            "organization" => {
                if let Some(org) = row.organization_id {
                    holds.organizations.insert(org);
                }
            }
            "project" => {
                if let Some(project) = row.project_id {
                    holds.projects.insert(project);
                }
            }
            _ => {}
        }
    }

    Ok(ReprocessOperatorContext { registry, holds })
}

/// Assert pause, then load a RR snapshot (one-shot helper for callers/tests).
pub async fn load_reprocess_context(
    pool: &PgPool,
) -> Result<ReprocessOperatorContext, ReprocessContextError> {
    assert_reprocess_maintenance_pause(pool).await?;
    load_reprocess_snapshot(pool).await
}

/// Audit payload: counts only (privacy.md — no quarantine payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReprocessAudit {
    pub reprocessed: u64,
    pub remaining: u64,
    pub discarded: u64,
    pub failed_mapping: u64,
    pub refused_legacy: u64,
    pub refused_mapping_v: u64,
}

impl ReprocessAudit {
    pub fn from_counts(counts: &ReprocessCounts, remaining: u64) -> Self {
        Self {
            reprocessed: counts.mapped as u64,
            remaining,
            discarded: counts.discarded as u64,
            failed_mapping: counts.failed_mapping as u64,
            refused_legacy: counts.refused_legacy as u64,
            refused_mapping_v: counts.refused_mapping_v as u64,
        }
    }

    pub fn details_json(&self) -> Value {
        json!({
            "reprocessed": self.reprocessed,
            "remaining": self.remaining,
            "discarded": self.discarded,
            "failed_mapping": self.failed_mapping,
            "refused_legacy": self.refused_legacy,
            "refused_mapping_v": self.refused_mapping_v,
        })
    }
}

/// Insert `operator_event` for a completed pass.
///
/// `target_id` is a stable nil UUID for system-scoped reprocess; details carry
/// only counters.
pub async fn write_reprocess_audit(
    pool: &PgPool,
    audit: &ReprocessAudit,
) -> Result<(), OperatorAuditError> {
    let details = audit.details_json();
    // Closed details schema: counters only — never payload / event_id lists.
    sqlx::query!(
        "/*cp:reprocess_operator_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) VALUES ('operator','system',$1,$2,$3)",
        Uuid::nil(),
        REPROCESS_AUDIT_ACTION,
        details
    )
    .execute(pool)
    .await
    .map_err(|error| OperatorAuditError::Db(sqlx_error_class(&error).to_owned()))?;
    Ok(())
}

/// Options for [`run_quarantine_reprocess`].
#[derive(Debug, Clone, Copy)]
pub struct ReprocessRunOptions {
    pub batch_size: u64,
    pub stop: ReprocessStopAfter,
}

impl Default for ReprocessRunOptions {
    fn default() -> Self {
        Self {
            batch_size: DEFAULT_REPROCESS_BATCH_SIZE,
            stop: ReprocessStopAfter::DeleteQuarantine,
        }
    }
}

/// Why a multi-batch run ended (besides empty quarantine).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReprocessStopReason {
    /// Keyset walk reached the end of quarantine (empty page or short final page).
    Completed,
    /// `maintenance_pause` cleared between batches — no further INSERT.
    PauseCleared,
}

/// Aggregated outcome of a CLI / ops run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReprocessRunResult {
    pub counts: ReprocessCounts,
    pub remaining: u64,
    pub batches: u32,
    pub stop_reason: ReprocessStopReason,
}

/// Drive quarantine reprocess: pause → RR snapshot → fetch → plan → apply,
/// refreshing the snapshot and re-checking pause before every batch.
///
/// Quarantine is walked with a keyset on `(accepted_at, event_id)`. A page that
/// is only refused / failed_mapping advances the cursor and continues so rows
/// later in the queue are still reprocessed; the same page is never re-fetched.
pub async fn run_quarantine_reprocess(
    pool: &PgPool,
    writer: &AnalyticsWriter,
    client: &Client,
    options: ReprocessRunOptions,
) -> Result<ReprocessRunResult, ReprocessRunError> {
    let batch_size = options.batch_size.max(1);
    let mut totals = ReprocessCounts::default();
    let mut batches = 0_u32;
    let mut stop_reason = ReprocessStopReason::Completed;
    let mut after: Option<QuarantineKeyset> = None;

    loop {
        // Pause must hold before each batch; if cleared — stop with no new INSERT.
        match assert_reprocess_maintenance_pause(pool).await {
            Ok(()) => {}
            Err(MaintenancePauseError::Missing) if batches > 0 => {
                stop_reason = ReprocessStopReason::PauseCleared;
                break;
            }
            Err(error) => return Err(error.into()),
        }

        let ctx = load_reprocess_snapshot(pool).await?;
        let rows = fetch_quarantine(client, batch_size, after.as_ref()).await?;
        if rows.is_empty() {
            break;
        }

        let page_len = rows.len();
        let page_end = QuarantineKeyset::from_row(rows.last().expect("non-empty page"));
        let candidates: Vec<ReprocessCandidate> =
            rows.into_iter().map(ReprocessCandidate::from).collect();
        let plan = plan_reprocess(&candidates, &ctx.registry, &ctx.holds, Utc::now())?;

        // Refuse-only / failed-mapping page: leave rows in quarantine, advance
        // keyset past this page, keep walking the queue.
        if is_refuse_only_page(&plan) {
            totals.refused_legacy += plan.refused_legacy;
            totals.refused_mapping_v += plan.refused_mapping_v;
            totals.failed_mapping += plan.failed_mapping;
            batches += 1;
            after = Some(page_end);
            if page_len < batch_size as usize {
                break;
            }
            continue;
        }

        // Re-check pause immediately before INSERT (TOCTOU with collector).
        match assert_reprocess_maintenance_pause(pool).await {
            Ok(()) => {}
            Err(MaintenancePauseError::Missing) if batches > 0 => {
                stop_reason = ReprocessStopReason::PauseCleared;
                break;
            }
            Err(error) => return Err(error.into()),
        }

        let batch_counts = apply_reprocess(writer, client, &plan, options.stop).await?;
        totals.accumulate(&batch_counts);
        batches += 1;
        after = Some(page_end);

        if options.stop == ReprocessStopAfter::AfterInsert {
            break;
        }
        // Page was smaller than limit → drained.
        if page_len < batch_size as usize {
            break;
        }
    }

    let remaining = count_quarantine(client).await?;
    let audit = ReprocessAudit::from_counts(&totals, remaining);
    write_reprocess_audit(pool, &audit).await?;

    Ok(ReprocessRunResult {
        counts: totals,
        remaining,
        batches,
        stop_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_processing::ReprocessCounts;

    #[test]
    fn pause_requires_all_or_deletion_runner() {
        assert!(!reprocess_paused([]));
        assert!(!reprocess_paused(["retention", "reports"]));
        assert!(reprocess_paused(["all"]));
        assert!(reprocess_paused(["deletion_runner"]));
        assert!(reprocess_paused(["retention", "deletion_runner"]));
    }

    #[test]
    fn audit_details_have_no_payload_key() {
        let audit = ReprocessAudit::from_counts(
            &ReprocessCounts {
                mapped: 3,
                discarded: 1,
                failed_mapping: 0,
                deleted_from_quarantine: 4,
                refused_legacy: 2,
                refused_mapping_v: 1,
            },
            7,
        );
        let details = audit.details_json();
        assert_eq!(details["reprocessed"], 3);
        assert_eq!(details["remaining"], 7);
        assert_eq!(details["discarded"], 1);
        assert_eq!(details["refused_legacy"], 2);
        assert_eq!(details["refused_mapping_v"], 1);
        assert!(details.get("payload").is_none());
        let text = details.to_string();
        assert!(!text.contains("payload"));
    }

    #[test]
    fn property_key_hold_filter_stays_empty_by_construction() {
        // load_reprocess_snapshot only SELECTs organization/project holds.
        let holds = ReprocessHoldFilter {
            organizations: HashSet::new(),
            projects: HashSet::new(),
        };
        assert!(!holds.drops(Uuid::from_u128(1), Uuid::from_u128(2)));
    }
}
