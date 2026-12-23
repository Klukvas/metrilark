//! Rows of the usage screen (`getUsage`, ticket 3-11; ADR-0004 п. 11,
//! metering.md «Экран потребления»), read as `cp_api` in one repeatable-read
//! snapshot so `counts`, `by_project` and the flags come from one moment. The
//! API never reads journal-pg: operational counters are the control-plane
//! mirror, the sealed total is the ledger. The screen itself is assembled by
//! `metrilark_metering::usage_screen`.
use super::BillingState;
use super::orgs::{billing_state, stored};
use super::{KeptData, PgTenancy, TenancyError};
use crate::auth::transaction::Tx;
use crate::billing::provider_facts;
use chrono::{DateTime, Utc};
use metrilark_metering::usage_screen::{
    BY_PROJECT_LIMIT, LedgerTotal, MirrorCounts, MirrorProjectRow, MirrorState, PlanKind,
    PlanTerms, ProjectLabel, UsageInputs, WindowInput, sealed_hours, windowless_mirror_start,
};
use metrilark_metering::{WindowAdjustment, window_billable_units};
use std::collections::HashMap;
use uuid::Uuid;

/// The billing block (shared with `getSubscription`) and the screen's rows.
#[derive(Debug, Clone)]
pub struct UsageSnapshot {
    pub kept: KeptData,
    pub inputs: UsageInputs,
}

/// One rows read beyond the schema's `maxItems` lets the model refuse the
/// screen instead of the database silently truncating it.
const PROJECT_ROWS_READ: i64 = BY_PROJECT_LIMIT as i64 + 1;

impl PgTenancy {
    /// Reads everything `getUsage` shows for an admitted organization.
    pub async fn usage(&self, organization: Uuid) -> Result<UsageSnapshot, TenancyError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(TenancyError::db)?;
        // Like the other bounded cp_api reads: a stuck statement answers 503
        // (`TenancyError::Unavailable`) instead of holding the request.
        sqlx::query!("/*cp:usage_statement_timeout*/ SET LOCAL statement_timeout = '5s'")
            .execute(&mut *tx)
            .await
            .map_err(TenancyError::db)?;
        let snapshot = read(&mut tx, organization).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(snapshot)
    }
}

async fn read(tx: &mut Tx<'_>, organization: Uuid) -> Result<UsageSnapshot, TenancyError> {
    let org=sqlx::query!("/*cp:usage_organization*/ SELECT created_at,trial_started_at,data_kept_at,autodelete_warned_at FROM public.organization WHERE id=$1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or_else(stored)?;
    let (billing, now) = billing_state(tx, organization).await?;
    let provider = provider_facts(tx, organization).await?;
    let views = plan_views(tx, organization).await?;
    let window = current_window(&views, &billing.billing_state)?;
    let plan = match window {
        Some(_) => Some(plan_terms(tx, organization).await?),
        None => None,
    };
    let mirror_start = match window {
        Some(window) => Some(window.start),
        None => {
            let last = views.iter().filter_map(|v| v.last_window_start).max();
            let last_is_trial =
                last.is_some() && last == org.trial_started_at && !paid_window(&billing, now);
            windowless_mirror_start(last, last_is_trial, now)
        }
    };
    let (mirror_state, project_rows) = match mirror_start {
        Some(start) => mirror(tx, organization, start, window.is_some()).await?,
        None => (None, Vec::new()),
    };
    let labels = project_labels(tx, organization, &project_rows).await?;
    let latest_flush=sqlx::query!("/*cp:usage_mirror_flush_latest*/ SELECT flushed_at FROM public.quota_mirror_flush WHERE flushed_at IS NOT NULL ORDER BY flushed_at DESC LIMIT 1").fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.map(|r| r.flushed_at);
    let (from, to) = sealed_hours(window.as_ref(), now);
    let ledger = ledger_total(tx, organization, from, to).await?;
    Ok(UsageSnapshot {
        kept: KeptData {
            created_at: org.created_at,
            trial_started_at: org.trial_started_at,
            data_kept_at: org.data_kept_at,
            autodelete_warned_at: org.autodelete_warned_at,
            provider,
            billing,
            server_now: now,
        },
        inputs: UsageInputs {
            now,
            window,
            plan,
            mirror_state,
            project_rows,
            labels,
            latest_flush,
            ledger,
        },
    })
}

/// `organization_plan_view.has_paid_window`: its `last_window_start` is then
/// a calendar month, otherwise the trial start hour of a 30-day window.
fn paid_window(billing: &BillingState, now: DateTime<Utc>) -> bool {
    matches!(
        billing.billing_state.as_str(),
        "active" | "past_due" | "canceled"
    ) && billing
        .ingest_allowed_from
        .is_some_and(|from| from <= now && billing.ingest_stops_at.is_none_or(|stops| stops > from))
}

/// One `organization_plan_view` row (one per plan version).
struct PlanView {
    window_start: Option<DateTime<Utc>>,
    window_end: Option<DateTime<Utc>>,
    last_window_start: Option<DateTime<Utc>>,
    window_credit: i64,
}

async fn plan_views(tx: &mut Tx<'_>, organization: Uuid) -> Result<Vec<PlanView>, TenancyError> {
    let rows=sqlx::query!("/*cp:usage_plan_view*/ SELECT window_start,window_end,last_window_start,window_credit FROM public.organization_plan_view WHERE organization_id=$1",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(rows
        .into_iter()
        .map(|r| PlanView {
            window_start: r.window_start,
            window_end: r.window_end,
            last_window_start: r.last_window_start,
            window_credit: r.window_credit.unwrap_or(0),
        })
        .collect())
}

/// The view fills the window on at most one row (its current version).
/// Its kind follows the entitlement the view used: a trial while trialing
/// (or pending), the `internal` plan, otherwise a paid calendar month. Two
/// windows or half a window are corrupt data, refused like admission does.
fn current_window(
    views: &[PlanView],
    billing_state: &str,
) -> Result<Option<WindowInput>, TenancyError> {
    let mut found = None;
    for view in views {
        match (view.window_start, view.window_end) {
            (None, None) => {}
            (Some(start), Some(end)) if found.is_none() => {
                let kind = match billing_state {
                    "trialing" | "pending" => PlanKind::Trial,
                    "internal" => PlanKind::Internal,
                    _ => PlanKind::Paid,
                };
                found = Some(WindowInput {
                    kind,
                    start,
                    end,
                    credit: view.window_credit,
                });
            }
            _ => return Err(stored()),
        }
    }
    Ok(found)
}

/// The version admission counts the window by: the newest
/// `limits_effective_at` already in effect (ADR-0004 п. 10, К-38), with the
/// tier name from the catalog. A window without one is corrupt data.
async fn plan_terms(tx: &mut Tx<'_>, organization: Uuid) -> Result<PlanTerms, TenancyError> {
    let version=sqlx::query!("/*cp:usage_plan_version*/ SELECT plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit FROM public.plan_version WHERE organization_id=$1 AND limits_effective_at<=now() ORDER BY limits_effective_at DESC,version DESC LIMIT 1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or_else(stored)?;
    let plan = sqlx::query!(
        "/*cp:usage_plan_name*/ SELECT name FROM public.plan WHERE id=$1",
        version.plan_id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(TenancyError::db)?
    .ok_or_else(stored)?;
    Ok(PlanTerms {
        plan_id: version.plan_id,
        name: plan.name,
        included_events: version.included_events,
        stop_point_pct: version.stop_point_pct,
        trusted_stop_pct: version.trusted_stop_pct,
        tolerance: version.tolerance,
        staging_limit: version.staging_limit,
    })
}

/// The mirror rows of one window. The state row only matters for the
/// current window; the model ignores it otherwise.
async fn mirror(
    tx: &mut Tx<'_>,
    organization: Uuid,
    start: DateTime<Utc>,
    current: bool,
) -> Result<(Option<MirrorState>, Vec<MirrorProjectRow>), TenancyError> {
    let state = if current {
        sqlx::query!("/*cp:usage_quota_state*/ SELECT stop_state,mirrored_at FROM public.quota_state WHERE organization_id=$1 AND window_start=$2",organization,start).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.map(|r| MirrorState { stop_state: r.stop_state, mirrored_at: r.mirrored_at })
    } else {
        None
    };
    let rows=sqlx::query!("/*cp:usage_quota_projects*/ SELECT project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic FROM public.quota_state_project WHERE organization_id=$1 AND window_start=$2 ORDER BY project_id LIMIT $3",organization,start,PROJECT_ROWS_READ).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let rows = rows
        .into_iter()
        .map(|r| MirrorProjectRow {
            project_id: r.project_id,
            counts: MirrorCounts {
                prod_accepted: r.prod_accepted,
                prod_billable: r.prod_billable,
                trusted_billable: r.trusted_billable,
                bot: r.bot,
                staging: r.staging,
                diagnostic: r.diagnostic,
            },
        })
        .collect();
    Ok((state, rows))
}

/// Names of the mirrored projects; a deleted project's tombstone keeps its
/// row without a name. A row the model cannot label stays out of the map.
async fn project_labels(
    tx: &mut Tx<'_>,
    organization: Uuid,
    rows: &[MirrorProjectRow],
) -> Result<HashMap<Uuid, ProjectLabel>, TenancyError> {
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<Uuid> = rows.iter().map(|row| row.project_id).collect();
    let projects=sqlx::query!("/*cp:usage_project_labels*/ SELECT id,lifecycle_state,name FROM public.project WHERE organization_id=$1 AND id=ANY($2)",organization,&ids).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(projects
        .into_iter()
        .filter_map(|p| {
            ProjectLabel::from_row(&p.lifecycle_state, p.name).map(|label| (p.id, label))
        })
        .collect())
}

/// Sealed production billable ledger hours of `[from, to)` and the billable
/// `late`/`correction` adjustments of the same hours. Adjustments are taken
/// by `hour_utc`, not `window_start`: a late row's `window_start` is always
/// the calendar month of its event, never a trial window.
async fn ledger_total(
    tx: &mut Tx<'_>,
    organization: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<LedgerTotal, TenancyError> {
    // `ledger_cursor` is a singleton; the filter is the bounded-SELECT form
    // the query catalog asks for, and a NULL watermark reads as "none".
    let sealed_until=sqlx::query!("/*cp:usage_ledger_sealed_until*/ SELECT sealed_until FROM public.ledger_cursor WHERE sealed_until IS NOT NULL").fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.and_then(|r| r.sealed_until);
    let (env_kind, bill_class) = ("production", "billable");
    // One row per sealed hour: the query catalog has no aggregate form yet
    // (sum in SQL is an open question to the reviewer); the read is bounded
    // by the transaction's statement timeout.
    let ledger=sqlx::query!("/*cp:usage_ledger_units*/ SELECT units FROM public.usage_ledger WHERE organization_id=$1 AND hour_utc>=$2 AND hour_utc<$3 AND env_kind=$4 AND bill_class=$5",organization,from,to,env_kind,bill_class).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let adjustments=sqlx::query!("/*cp:usage_adjustment_units*/ SELECT units,kind,env_kind,bill_class FROM public.usage_adjustment WHERE organization_id=$1 AND hour_utc>=$2 AND hour_utc<$3",organization,from,to).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let billable_units = window_billable_units(
        ledger.into_iter().map(|row| row.units),
        adjustments.iter().map(|row| WindowAdjustment {
            units: row.units,
            kind: &row.kind,
            env_kind: &row.env_kind,
            bill_class: &row.bill_class,
        }),
    );
    Ok(LedgerTotal {
        sealed_until,
        billable_units,
    })
}
