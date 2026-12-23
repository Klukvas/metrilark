//! First, independent worker observation for the hourly recovery check.
//! Never obtain exclusions or sealed rows from the archive being checked.
use super::{Capture, CaptureError, Environments, bounded, project, validate_request};
use crate::{ExclusionSpan, HourlyEvidenceRequest, OrganizationScope, ReconcileExclusion, cp};
use chrono::{Duration, NaiveDate};
use serde_json::{Value, json};
use sqlx::PgPool;

#[derive(Debug)]
pub struct ControlInventory(InventoryRows);

// Consumption makes the projection available for comparison. An edited
// projection cannot be passed back as an original worker observation.
impl ControlInventory {
    pub fn into_rows(self) -> InventoryRows {
        self.0
    }

    pub fn capture(&self) -> &Capture {
        &self.0.capture
    }

    pub fn exclusions(&self) -> &[ExclusionSpan] {
        &self.0.exclusions
    }
}

#[derive(Debug)]
pub struct InventoryRows {
    pub capture: Capture,
    pub from: NaiveDate,
    pub through: NaiveDate,
    pub sealed: Vec<Value>,
    pub exclusions: Vec<ExclusionSpan>,
}

fn unavailable(_: cp::CpError) -> CaptureError {
    CaptureError::Unavailable
}

/// The caller supplies the inclusive range from the independent recovery
/// plan. The last day must already be completely sealed in this snapshot.
pub async fn capture_inventory(
    pool: &PgPool,
    request: &HourlyEvidenceRequest,
    from: NaiveDate,
    through: NaiveDate,
) -> Result<ControlInventory, CaptureError> {
    validate_request(request)?;
    if request.organization_scope != OrganizationScope::All || through < from {
        return Err(CaptureError::Unavailable);
    }
    let start = from.and_time(chrono::NaiveTime::MIN).and_utc();
    let end = through
        .succ_opt()
        .ok_or(CaptureError::Unavailable)?
        .and_time(chrono::NaiveTime::MIN)
        .and_utc();
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let (capture, envs) = project(&mut tx, request).await?;
    let seal = cp::read_sealed_until(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(CaptureError::Unavailable)?;
    if seal < end - Duration::hours(1) {
        return Err(CaptureError::Unavailable);
    }
    let rows = bounded(sqlx::query!("/*cp:ledger_verify_archive*/ SELECT organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2 ORDER BY hour_utc,organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version LIMIT 100001", start, end).fetch_all(&mut *tx).await?)?;
    let mut sealed = Vec::with_capacity(rows.len());
    for r in rows {
        let (_, owner, kind) = envs
            .get(&r.environment_id)
            .ok_or(CaptureError::Unavailable)?;
        if *owner != r.organization_id || *kind != r.env_kind {
            return Err(CaptureError::Unavailable);
        }
        sealed.push(json!({
            "organization_id": r.organization_id, "environment_id": r.environment_id,
            "env_kind": r.env_kind, "source_class": r.source_class, "bill_class": r.bill_class,
            "tariff_rules_version": r.tariff_rules_version, "hour_utc": r.hour_utc, "units": r.units
        }));
    }
    let exclusions = exclusions(&mut tx, &envs, request).await?;
    tx.commit().await?;
    Ok(ControlInventory(InventoryRows {
        capture,
        from,
        through,
        sealed,
        exclusions,
    }))
}

async fn exclusions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    envs: &Environments,
    request: &HourlyEvidenceRequest,
) -> Result<Vec<ExclusionSpan>, CaptureError> {
    let mut spans = Vec::new();
    let from = request.from_hour;
    let end = request.to_hour;
    let to = end - Duration::hours(1);
    for r in bounded(
        cp::list_deletion_exclusions(&mut **tx)
            .await
            .map_err(unavailable)?,
    )? {
        match (r.kind.as_str(), r.organization_id, r.project_id) {
            ("organization", Some(_), None) | ("project", Some(_), Some(_)) => (),
            ("user" | "property_key", _, _) => continue,
            _ => return Err(CaptureError::Unavailable),
        }
        spans.push(ExclusionSpan {
            organization_id: r.organization_id,
            project_id: r.project_id,
            from,
            to,
            reason: ReconcileExclusion::DeletionRegistry,
        });
    }
    for g in bounded(cp::list_data_gaps(&mut **tx).await.map_err(unavailable)?)? {
        spans.push(ExclusionSpan {
            organization_id: None,
            project_id: Some(g.project_id),
            from: g.from_ts,
            to: g.to_ts,
            reason: ReconcileExclusion::DataGap,
        });
    }
    for g in bounded(cp::list_ledger_gaps(&mut **tx).await.map_err(unavailable)?)? {
        spans.push(ExclusionSpan {
            organization_id: g.organization_id,
            project_id: None,
            from: g.from_hour,
            to: g.to_hour,
            reason: ReconcileExclusion::LedgerGap,
        });
    }
    for g in bounded(
        cp::list_restore_gap_hours(&mut **tx, from, end)
            .await
            .map_err(unavailable)?,
    )? {
        let (project, owner, _) = envs
            .get(&g.environment_id)
            .ok_or(CaptureError::Unavailable)?;
        if *owner != g.organization_id {
            return Err(CaptureError::Unavailable);
        }
        spans.push(ExclusionSpan {
            organization_id: Some(*owner),
            project_id: Some(*project),
            from: g.hour_utc,
            to: g.hour_utc,
            reason: ReconcileExclusion::RestoreGapVersusClickhouse,
        });
    }
    if spans.iter().any(|s| s.to < s.from) {
        return Err(CaptureError::Unavailable);
    }
    spans.retain(|s| s.to >= from && s.from < end);
    // SQL row order and duplicate adjustments must not change the pin.
    spans.sort_unstable_by_key(|s| {
        let reason = match s.reason {
            ReconcileExclusion::DeletionRegistry => 0,
            ReconcileExclusion::DataGap => 1,
            ReconcileExclusion::LedgerGap => 2,
            ReconcileExclusion::RestoreGapVersusClickhouse => 3,
        };
        (reason, s.organization_id, s.project_id, s.from, s.to)
    });
    spans.dedup();
    bounded(spans)
}
