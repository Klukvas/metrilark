//! Control-plane SQL via `sqlx::query!` (`ledger_writer`).

use chrono::{DateTime, Utc};
use sqlx::Acquire;
use sqlx::Error;
use std::future::Future;
use thiserror::Error;
use uuid::Uuid;

use crate::types::{LedgerCursor, OpenKey, Origin, Position, units_per_event};

#[derive(Debug, Error)]
pub enum CpError {
    #[error("ledger cursor missing")]
    MissingCursor,
    #[error("control plane sql: {0}")]
    Sql(#[from] Error),
}

pub async fn lock_ledger_cursor(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<LedgerCursor, CpError> {
    let row = sqlx::query!(
        "/*cp:ledger_cursor_for_update*/ SELECT dataset_id,activation_id,epoch,txid,seq,sealed_until FROM public.ledger_cursor WHERE epoch>=0 FOR UPDATE"
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CpError::MissingCursor)?;
    let position = match (row.txid, row.seq) {
        (Some(txid), Some(seq)) => Some(Position {
            txid: txid as u64,
            seq,
        }),
        _ => None,
    };
    Ok(LedgerCursor {
        origin: Origin {
            dataset_id: row.dataset_id,
            activation_id: row.activation_id,
            epoch: row.epoch,
        },
        position,
        sealed_until: row.sealed_until,
    })
}

pub async fn add_open_units(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    key: &OpenKey,
) -> Result<(), CpError> {
    let units = units_per_event();
    sqlx::query!(
        "/*cp:usage_open_add*/ INSERT INTO public.usage_open (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc) DO UPDATE SET units=usage_open.units+$8",
        key.organization_id,
        key.environment_id,
        key.env_kind.as_str(),
        key.source_class.as_str(),
        key.bill_class.as_str(),
        key.tariff_rules_version,
        key.hour_utc,
        units
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn insert_late(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    key: &OpenKey,
    window_start: DateTime<Utc>,
    ref_json: serde_json::Value,
) -> Result<(), CpError> {
    let units = units_per_event();
    sqlx::query!(
        "/*cp:usage_adjustment_late*/ INSERT INTO public.usage_adjustment (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'late','late','ledger',$10)",
        key.organization_id,
        key.environment_id,
        key.env_kind.as_str(),
        key.source_class.as_str(),
        key.bill_class.as_str(),
        key.tariff_rules_version,
        key.hour_utc,
        window_start,
        units,
        ref_json
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_sealable_hours(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    processed_until: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, CpError> {
    let rows = sqlx::query!(
        "/*cp:usage_open_sealable_hours*/ SELECT DISTINCT hour_utc FROM public.usage_open WHERE hour_utc+interval '1 hour'<=$1::timestamptz ORDER BY hour_utc",
        processed_until
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|row| row.hour_utc).collect())
}

pub async fn seal_hour(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    hour: DateTime<Utc>,
) -> Result<(), CpError> {
    let rows = sqlx::query!(
        "/*cp:usage_open_hour_rows*/ SELECT organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units FROM public.usage_open WHERE hour_utc=$1",
        hour
    )
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        sqlx::query!(
            "/*cp:usage_ledger_seal_row*/ INSERT INTO public.usage_ledger (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units,sealed_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,now())",
            row.organization_id,
            row.environment_id,
            row.env_kind,
            row.source_class,
            row.bill_class,
            row.tariff_rules_version,
            row.hour_utc,
            row.units
        )
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query!(
        "/*cp:usage_open_clear_hour*/ DELETE FROM public.usage_open WHERE hour_utc=$1",
        hour
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn advance_cursor(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    position: Option<Position>,
    sealed_until: Option<DateTime<Utc>>,
) -> Result<(), CpError> {
    let (txid, seq) = match position {
        Some(p) => (Some(p.txid as i64), Some(p.seq)),
        None => (None, None),
    };
    sqlx::query!(
        "/*cp:ledger_cursor_advance*/ UPDATE public.ledger_cursor SET txid=$1,seq=$2,sealed_until=CASE WHEN $3::timestamptz IS NULL THEN sealed_until ELSE $3::timestamptz END",
        txid,
        seq,
        sealed_until
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Production environment ids for ClickHouse reconcile (`events_raw` has no `env_kind`).
///
/// `ledger_writer` already has SELECT on `environment` including `kind` (model +
/// `cp_policy.json`). Auth catalog is single-relation, so this is all production
/// environments (tombstones kept forever); org scope stays on the CH query.
pub async fn list_production_environment_ids(pool: &sqlx::PgPool) -> Result<Vec<Uuid>, CpError> {
    let kind = "production";
    let rows = sqlx::query!(
        "/*cp:ledger_production_environments*/ SELECT id FROM public.environment WHERE kind=$1",
        kind
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.id).collect())
}

#[expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
pub fn read_sealed_until<'a, 'c, A>(
    conn: A,
) -> impl Future<Output = Result<Option<DateTime<Utc>>, CpError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut conn = conn.acquire().await?;
        let row = sqlx::query!(
            "/*cp:ledger_cursor_sealed_until*/ SELECT sealed_until FROM public.ledger_cursor WHERE epoch>=0"
        )
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(CpError::MissingCursor)?;
        Ok(row.sealed_until)
    }
}

pub async fn list_reconcile_organizations(
    pool: &sqlx::PgPool,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
) -> Result<Vec<Uuid>, CpError> {
    let rows = sqlx::query!(
        "/*cp:ledger_reconcile_orgs*/ SELECT DISTINCT organization_id FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2",
        from_hour,
        to_hour
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.organization_id).collect())
}

#[derive(Debug, Clone)]
pub struct LedgerBillableRow {
    pub organization_id: Uuid,
    pub environment_id: Uuid,
    pub hour_utc: DateTime<Utc>,
    pub units: i64,
}

pub async fn list_billable_ledger_rows(
    pool: &sqlx::PgPool,
    organization_id: Uuid,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
) -> Result<Vec<LedgerBillableRow>, CpError> {
    let env_kind = "production";
    let bill_class = "billable";
    let rows = sqlx::query!(
        "/*cp:ledger_billable_rows*/ SELECT organization_id,environment_id,hour_utc,units FROM public.usage_ledger WHERE organization_id=$1 AND hour_utc>=$2 AND hour_utc<$3 AND env_kind=$4 AND bill_class=$5",
        organization_id,
        from_hour,
        to_hour,
        env_kind,
        bill_class
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| LedgerBillableRow {
            organization_id: row.organization_id,
            environment_id: row.environment_id,
            hour_utc: row.hour_utc,
            units: row.units,
        })
        .collect())
}

pub async fn list_environment_projects(pool: &sqlx::PgPool) -> Result<Vec<(Uuid, Uuid)>, CpError> {
    let kind = "production";
    let rows = sqlx::query!(
        "/*cp:ledger_environment_projects*/ SELECT id,project_id FROM public.environment WHERE kind=$1",
        kind
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.id, row.project_id))
        .collect())
}

#[derive(Debug, Clone)]
pub struct DeletionExclusionRow {
    pub kind: String,
    pub organization_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
}

#[expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
pub fn list_deletion_exclusions<'a, 'c, A>(
    conn: A,
) -> impl Future<Output = Result<Vec<DeletionExclusionRow>, CpError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut conn = conn.acquire().await?;
        let rows = sqlx::query!(
            "/*cp:ledger_deletion_exclusions*/ SELECT kind,organization_id,project_id FROM public.deletion_registry WHERE registry_seq>=0"
        )
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| DeletionExclusionRow {
                kind: row.kind,
                organization_id: row.organization_id,
                project_id: row.project_id,
            })
            .collect())
    }
}

#[derive(Debug, Clone)]
pub struct DataGapRow {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub from_ts: DateTime<Utc>,
    pub to_ts: DateTime<Utc>,
}

#[expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
pub fn list_data_gaps<'a, 'c, A>(
    conn: A,
) -> impl Future<Output = Result<Vec<DataGapRow>, CpError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut conn = conn.acquire().await?;
        let rows = sqlx::query!(
            "/*cp:ledger_data_gap_exclusions*/ SELECT project_id,environment_id,from_ts,to_ts FROM public.data_gaps WHERE id IS NOT NULL"
        )
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| DataGapRow {
                project_id: row.project_id,
                environment_id: row.environment_id,
                from_ts: row.from_ts,
                to_ts: row.to_ts,
            })
            .collect())
    }
}

#[derive(Debug, Clone)]
pub struct LedgerGapRow {
    pub organization_id: Option<Uuid>,
    pub from_hour: DateTime<Utc>,
    pub to_hour: DateTime<Utc>,
}

#[expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
pub fn list_ledger_gaps<'a, 'c, A>(
    conn: A,
) -> impl Future<Output = Result<Vec<LedgerGapRow>, CpError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut conn = conn.acquire().await?;
        let rows = sqlx::query!(
            "/*cp:ledger_gap_exclusions*/ SELECT organization_id,from_hour,to_hour FROM public.ledger_gap WHERE id IS NOT NULL"
        )
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| LedgerGapRow {
                organization_id: row.organization_id,
                from_hour: row.from_hour,
                to_hour: row.to_hour,
            })
            .collect())
    }
}

#[derive(Debug, Clone)]
pub struct RestoreGapHourRow {
    pub organization_id: Uuid,
    pub environment_id: Uuid,
    pub hour_utc: DateTime<Utc>,
}

#[expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
pub fn list_restore_gap_hours<'a, 'c, A>(
    conn: A,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
) -> impl Future<Output = Result<Vec<RestoreGapHourRow>, CpError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut conn = conn.acquire().await?;
        let reason = "restore_gap";
        let rows = sqlx::query!(
            "/*cp:ledger_restore_gap_hours*/ SELECT organization_id,environment_id,hour_utc FROM public.usage_adjustment WHERE reason=$1 AND hour_utc>=$2 AND hour_utc<$3",
            reason,
            from_hour,
            to_hour
        )
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                Some(RestoreGapHourRow {
                    organization_id: row.organization_id,
                    environment_id: row.environment_id,
                    hour_utc: row.hour_utc?,
                })
            })
            .collect())
    }
}

pub async fn list_window_ledger_units(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization_id: Uuid,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) -> Result<Vec<i64>, CpError> {
    let env_kind = "production";
    let bill_class = "billable";
    let rows = sqlx::query!(
        "/*cp:ledger_window_units*/ SELECT units FROM public.usage_ledger WHERE organization_id=$1 AND hour_utc>=$2 AND hour_utc<$3 AND env_kind=$4 AND bill_class=$5",
        organization_id,
        window_start,
        window_end,
        env_kind,
        bill_class
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|row| row.units).collect())
}

/// Every adjustment of the window with its dimensions; which of them count
/// as billable is decided once, in [`crate::window_billable_units`].
pub async fn list_window_adjustment_units(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization_id: Uuid,
    window_start: DateTime<Utc>,
) -> Result<Vec<StoredAdjustment>, CpError> {
    let rows = sqlx::query!(
        "/*cp:ledger_window_adjustments*/ SELECT units,kind,env_kind,bill_class FROM public.usage_adjustment WHERE organization_id=$1 AND window_start=$2",
        organization_id,
        window_start
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| StoredAdjustment {
            units: row.units,
            kind: row.kind,
            env_kind: row.env_kind,
            bill_class: row.bill_class,
        })
        .collect())
}

/// One `usage_adjustment` row as the window sum reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAdjustment {
    pub units: i64,
    pub kind: String,
    pub env_kind: String,
    pub bill_class: String,
}

impl StoredAdjustment {
    pub fn as_window(&self) -> crate::WindowAdjustment<'_> {
        crate::WindowAdjustment {
            units: self.units,
            kind: &self.kind,
            env_kind: &self.env_kind,
            bill_class: &self.bill_class,
        }
    }
}

pub async fn load_window_plan(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization_id: Uuid,
    at: DateTime<Utc>,
) -> Result<Option<(String, Option<i64>)>, CpError> {
    let row = sqlx::query!(
        "/*cp:ledger_window_plan*/ SELECT plan_id,included_events FROM public.plan_version WHERE organization_id=$1 AND effective_from<=$2 ORDER BY effective_from DESC LIMIT 1",
        organization_id,
        at
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|row| (row.plan_id, row.included_events)))
}

pub async fn window_close_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization_id: Uuid,
    window_start: DateTime<Utc>,
) -> Result<bool, CpError> {
    let row = sqlx::query!(
        "/*cp:ledger_window_close_exists*/ SELECT organization_id FROM public.quota_window_close WHERE organization_id=$1 AND window_start=$2",
        organization_id,
        window_start
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

pub async fn list_orgs_in_ledger_window(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) -> Result<Vec<Uuid>, CpError> {
    let rows = sqlx::query!(
        "/*cp:ledger_window_orgs*/ SELECT DISTINCT organization_id FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2",
        window_start,
        window_end
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|row| row.organization_id).collect())
}

pub async fn list_orgs_in_adjustment_window(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    window_start: DateTime<Utc>,
) -> Result<Vec<Uuid>, CpError> {
    let rows = sqlx::query!(
        "/*cp:ledger_window_adjustment_orgs*/ SELECT DISTINCT organization_id FROM public.usage_adjustment WHERE window_start=$1",
        window_start
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|row| row.organization_id).collect())
}
