//! Step 15, worker side. One read-only ledger_writer snapshot fixes both
//! the cursor and the hour totals, including retained environment rows for
//! deleted projects. No credentials or raw events leave the worker.
mod inventory;
pub use inventory::{ControlInventory, InventoryRows, capture_inventory};

use crate::{HourlyEvidenceRequest, OrganizationScope};
use chrono::{DateTime, Duration, Timelike, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("ledger_snapshot_unavailable")]
    Unavailable,
    #[error("ledger_snapshot_exceeds_limit")]
    Limit,
    #[error("ledger_snapshot_sql")]
    Sql(#[from] sqlx::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HourKey {
    pub organization: Uuid,
    pub project: Uuid,
    pub environment: String,
    pub source: String,
    pub hour: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Totals {
    pub open: i64,
    pub sealed: i64,
    pub late: i64,
    pub correction: i64,
}

pub type ActualHours = BTreeMap<HourKey, Totals>;

#[derive(Debug)]
pub struct Capture {
    pub request: HourlyEvidenceRequest,
    /// None is the observed NULL/NULL cursor of this origin, never a
    /// missing cursor row or a default position substituted on read error.
    pub cut: Option<(u64, i64)>,
    pub rows: ActualHours,
    pub production: BTreeSet<Uuid>,
    pub digest: [u8; 32],
}

/// Canonical order is the tuple order of HourKey. Hash the projected
/// counts separately from the actor's authenticated transport receipt.
pub fn digest(
    request: &HourlyEvidenceRequest,
    cut: Option<(u64, i64)>,
    rows: &ActualHours,
    production: &BTreeSet<Uuid>,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"ledger-cp-verification-v1\0");
    let scope = match request.organization_scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    hash.update(
        serde_json::json!([
            request.operation_id,
            request.dataset_id,
            request.activation_id,
            request.epoch,
            scope,
            request.from_hour,
            request.to_hour,
            cut.map(|(txid, _)| txid),
            cut.map(|(_, seq)| seq)
        ])
        .to_string(),
    );
    for id in production {
        hash.update(id.as_bytes());
    }
    hash.update(b"\0hours\0");
    for (key, n) in rows {
        hash.update(
            serde_json::json!([
                key.organization,
                key.project,
                key.environment,
                key.source,
                key.hour,
                n.open,
                n.sealed,
                n.late,
                n.correction
            ])
            .to_string(),
        );
    }
    hash.finalize().into()
}

// Each query returns one overflow sentinel. Never use a truncated snapshot.
fn bounded<T>(rows: Vec<T>) -> Result<Vec<T>, CaptureError> {
    if rows.len() > 100_000 {
        return Err(CaptureError::Limit);
    }
    Ok(rows)
}

type Environments = BTreeMap<Uuid, (Uuid, Uuid, String)>;

fn key(
    envs: &Environments,
    organization: Uuid,
    id: Uuid,
    environment: String,
    source: String,
    hour: DateTime<Utc>,
) -> Result<HourKey, CaptureError> {
    let (project, owner, kind) = envs.get(&id).ok_or(CaptureError::Unavailable)?;
    if *owner != organization
        || *kind != environment
        || organization.is_nil()
        || !matches!(source.as_str(), "trusted_server" | "public_browser")
    {
        return Err(CaptureError::Unavailable);
    }
    Ok(HourKey {
        organization,
        project: *project,
        environment,
        source,
        hour,
    })
}

fn add(total: &mut i64, units: i64) -> Result<(), CaptureError> {
    if units < 0 {
        return Err(CaptureError::Unavailable);
    }
    *total = total.checked_add(units).ok_or(CaptureError::Unavailable)?;
    Ok(())
}

fn checked_cut(
    txid: Option<i64>,
    seq: Option<i64>,
    epoch: i64,
) -> Result<Option<(u64, i64)>, CaptureError> {
    match (txid, seq) {
        (None, None) => Ok(None),
        (Some(txid), Some(seq)) if txid > 0 && (1..=epoch * (1_i64 << 40)).contains(&seq) => {
            let txid = u64::try_from(txid).map_err(|_| CaptureError::Unavailable)?;
            Ok(Some((txid, seq)))
        }
        _ => Err(CaptureError::Unavailable),
    }
}

/// A non-violated ordinary certificate on the observed CP cursor. Only
/// ledger_writer can acquire it, before optional archive work and again in
/// the transaction that projects the pre-adjustment rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverySeal {
    pub certificate_id: Uuid,
    pub certificate_sha256: [u8; 32],
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub cursor: (u64, i64),
    pub certificate_cursor: (u64, i64),
    pub sealed_until: DateTime<Utc>,
    pub processed_until: DateTime<Utc>,
    pub ordinary_until: DateTime<Utc>,
    pub floor_p: DateTime<Utc>,
    pub continuity_id: Uuid,
    pub snapshot_sha256: [u8; 32],
}

fn fixed_hash(bytes: Option<Vec<u8>>) -> Result<[u8; 32], CaptureError> {
    let value: [u8; 32] = bytes
        .ok_or(CaptureError::Unavailable)?
        .try_into()
        .map_err(|_| CaptureError::Unavailable)?;
    if value == [0; 32] {
        return Err(CaptureError::Unavailable);
    }
    Ok(value)
}

async fn read_seal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<RecoverySeal, CaptureError> {
    let row=sqlx::query!("/*cp:ledger_recovery_seal*/ SELECT certificate_id,certificate_sha256,dataset_id,activation_id,epoch,txid,seq,sealed_until,certificate_txid,certificate_seq,processed_until,ordinary_until,floor_p,continuity_id,snapshot_sha256 FROM public.ledger_recovery_seal()").fetch_optional(&mut **tx).await?.ok_or(CaptureError::Unavailable)?;
    let epoch = row.epoch.ok_or(CaptureError::Unavailable)?;
    if !(1..=8_388_607).contains(&epoch) {
        return Err(CaptureError::Unavailable);
    }
    let position =
        |txid, seq| checked_cut(txid, seq, i64::from(epoch))?.ok_or(CaptureError::Unavailable);
    let seal = RecoverySeal {
        certificate_id: row.certificate_id.ok_or(CaptureError::Unavailable)?,
        certificate_sha256: fixed_hash(row.certificate_sha256)?,
        dataset_id: row.dataset_id.ok_or(CaptureError::Unavailable)?,
        activation_id: row.activation_id.ok_or(CaptureError::Unavailable)?,
        epoch,
        cursor: position(row.txid, row.seq)?,
        certificate_cursor: position(row.certificate_txid, row.certificate_seq)?,
        sealed_until: row.sealed_until.ok_or(CaptureError::Unavailable)?,
        processed_until: row.processed_until.ok_or(CaptureError::Unavailable)?,
        ordinary_until: row.ordinary_until.ok_or(CaptureError::Unavailable)?,
        floor_p: row.floor_p.ok_or(CaptureError::Unavailable)?,
        continuity_id: row.continuity_id.ok_or(CaptureError::Unavailable)?,
        snapshot_sha256: fixed_hash(row.snapshot_sha256)?,
    };
    if seal.certificate_id.is_nil()
        || seal.dataset_id.is_nil()
        || seal.activation_id.is_nil()
        || seal.continuity_id.is_nil()
        || seal.certificate_cursor > seal.cursor
        || seal.ordinary_until > seal.floor_p
        || crate::ordinary_until_for_processed(seal.processed_until) != seal.ordinary_until
        || crate::ordinary_until_for_processed(seal.sealed_until) != seal.sealed_until
        || !crate::ordinary_bound_supported(seal.ordinary_until, Some(seal.sealed_until))
    {
        return Err(CaptureError::Unavailable);
    }
    Ok(seal)
}

pub async fn recovery_seal(pool: &PgPool) -> Result<RecoverySeal, CaptureError> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;

    let seal = read_seal(&mut tx).await?;
    tx.commit().await?;
    Ok(seal)
}

/// Kept distinct from the final verification snapshot. The archive can
/// move sealed_until forward, but cannot mint a new certificate or move C.
#[derive(Debug)]
pub struct GapCapture {
    pub sealed_until: DateTime<Utc>,
    pub snapshot: [u8; 32],
    pub rows: ActualHours,
}

pub async fn capture_gap(
    pool: &PgPool,
    request: &HourlyEvidenceRequest,
    held: &RecoverySeal,
) -> Result<GapCapture, CaptureError> {
    validate_request(request)?;
    if request.dataset_id != held.dataset_id
        || request.activation_id != held.activation_id
        || request.epoch != held.epoch
        || held.snapshot_sha256 == [0; 32]
        || request.from_hour != held.ordinary_until
    {
        return Err(CaptureError::Unavailable);
    }
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;

    let current = read_seal(&mut tx).await?;
    let expected = RecoverySeal {
        snapshot_sha256: current.snapshot_sha256,
        sealed_until: current.sealed_until,
        ..held.clone()
    };
    if current != expected || current.sealed_until < held.sealed_until {
        return Err(CaptureError::Unavailable);
    }
    let (rows, _, _) = read_hours(&mut tx, request).await?;
    tx.commit().await?;
    Ok(GapCapture {
        sealed_until: current.sealed_until,
        snapshot: current.snapshot_sha256,
        rows,
    })
}

fn validate_request(request: &HourlyEvidenceRequest) -> Result<(), CaptureError> {
    let start = request.from_hour;
    let end = request.to_hour;
    let aligned = |t: DateTime<Utc>| t.minute() == 0 && t.second() == 0 && t.nanosecond() == 0;
    if matches!(request.organization_scope, OrganizationScope::One(id) if id.is_nil())
        || request.operation_id.is_nil()
        || request.dataset_id.is_nil()
        || request.activation_id.is_nil()
        || !(1..=8_388_607).contains(&request.epoch)
        || !aligned(start)
        || !aligned(end)
        || start >= end
        || end - start > Duration::days(62)
    {
        return Err(CaptureError::Unavailable);
    }
    Ok(())
}

async fn read_hours(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &HourlyEvidenceRequest,
) -> Result<(ActualHours, BTreeSet<Uuid>, Environments), CaptureError> {
    let (start, end) = (request.from_hour, request.to_hour);
    let mut owners = BTreeMap::new();
    for row in bounded(sqlx::query!("/*cp:ledger_verify_projects*/ SELECT id,organization_id FROM public.project WHERE id IS NOT NULL LIMIT 100001").fetch_all(&mut **tx).await?)?{
        if row.id.is_nil()||row.organization_id.is_nil(){return Err(CaptureError::Unavailable);}
        owners.insert(row.id,row.organization_id);
    }
    let mut envs = Environments::new();
    let mut production = BTreeSet::new();
    for row in bounded(sqlx::query!("/*cp:ledger_verify_environments*/ SELECT id,project_id,kind FROM public.environment WHERE id IS NOT NULL LIMIT 100001").fetch_all(&mut **tx).await?)? {
        if row.id.is_nil() || row.project_id.is_nil() || !matches!(row.kind.as_str(),"production"|"staging"){
            return Err(CaptureError::Unavailable);
        }
        if row.kind=="production"{production.insert(row.id);}
        let owner=owners.get(&row.project_id).copied().ok_or(CaptureError::Unavailable)?;
        envs.insert(row.id,(row.project_id,owner,row.kind));
    }
    let mut rows = ActualHours::new();
    let mut corrections = BTreeMap::<HourKey, i128>::new();
    for r in bounded(sqlx::query!("/*cp:ledger_verify_open*/ SELECT organization_id,environment_id,env_kind,source_class,hour_utc,units FROM public.usage_open WHERE hour_utc>=$1 AND hour_utc<$2 AND bill_class='billable' LIMIT 100001",start,end).fetch_all(&mut **tx).await?)?{
        let k=key(&envs,r.organization_id,r.environment_id,r.env_kind,r.source_class,r.hour_utc)?;
        if matches!(request.organization_scope, OrganizationScope::One(org) if r.organization_id != org) {continue;}
        add(&mut rows.entry(k).or_default().open,r.units)?;
    }
    for r in bounded(sqlx::query!("/*cp:ledger_verify_ledger*/ SELECT organization_id,environment_id,env_kind,source_class,hour_utc,units FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2 AND bill_class='billable' LIMIT 100001",start,end).fetch_all(&mut **tx).await?)?{
        let k=key(&envs,r.organization_id,r.environment_id,r.env_kind,r.source_class,r.hour_utc)?;
        if matches!(request.organization_scope, OrganizationScope::One(org) if r.organization_id != org) {continue;}
        add(&mut rows.entry(k).or_default().sealed,r.units)?;
    }
    for r in bounded(sqlx::query!("/*cp:ledger_verify_adjustment*/ SELECT organization_id,environment_id,env_kind,source_class,hour_utc,units,kind FROM public.usage_adjustment WHERE hour_utc>=$1 AND hour_utc<$2 AND bill_class='billable' LIMIT 100001",start,end).fetch_all(&mut **tx).await?)?{
        let k=key(&envs,r.organization_id,r.environment_id,r.env_kind,r.source_class,r.hour_utc.ok_or(CaptureError::Unavailable)?)?;
        if matches!(request.organization_scope, OrganizationScope::One(org) if r.organization_id != org) {continue;}

        match r.kind.as_str(){
            "late" if r.units>=0=>add(&mut rows.entry(k).or_default().late,r.units)?,
            "correction"=>*corrections.entry(k).or_default()+=i128::from(r.units),
            _=>return Err(CaptureError::Unavailable),
        }
    }

    // Input row order is unspecified. A pair of corrections may cancel
    // after an intermediate sum outside BIGINT.
    for (key, n) in corrections {
        rows.entry(key).or_default().correction =
            i64::try_from(n).map_err(|_| CaptureError::Unavailable)?;
    }
    Ok((rows, production, envs))
}
pub async fn capture(
    pool: &PgPool,
    request: &HourlyEvidenceRequest,
) -> Result<Capture, CaptureError> {
    validate_request(request)?;
    if request.organization_scope != OrganizationScope::All {
        return Err(CaptureError::Unavailable);
    }
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let (observed, _) = project(&mut tx, request).await?;
    tx.commit().await?;
    Ok(observed)
}

pub(crate) async fn cursor_fields(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<(crate::types::Origin, Option<i64>, Option<i64>)>, sqlx::Error> {
    let cursor=sqlx::query!("/*cp:ledger_verify_cursor*/ SELECT dataset_id,activation_id,epoch,txid,seq FROM public.ledger_cursor WHERE epoch>=0").fetch_optional(&mut **tx).await?;
    Ok(cursor.map(|row| {
        (
            crate::types::Origin {
                dataset_id: row.dataset_id,
                activation_id: row.activation_id,
                epoch: row.epoch,
            },
            row.txid,
            row.seq,
        )
    }))
}

async fn project(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &HourlyEvidenceRequest,
) -> Result<(Capture, Environments), CaptureError> {
    let (origin, txid, seq) = cursor_fields(tx).await?.ok_or(CaptureError::Unavailable)?;
    if origin.dataset_id != request.dataset_id
        || origin.activation_id != request.activation_id
        || origin.epoch != request.epoch
    {
        return Err(CaptureError::Unavailable);
    }
    let cut = checked_cut(txid, seq, i64::from(origin.epoch))?;
    let (rows, production, envs) = read_hours(tx, request).await?;
    // Every billable row creates a key, including corrections that sum
    // to zero. A NULL position cannot attest to any such row in the range.
    if cut.is_none() && !rows.is_empty() {
        return Err(CaptureError::Unavailable);
    }
    Ok((
        Capture {
            request: request.clone(),
            cut,
            digest: digest(request, cut, &rows, &production),
            rows,
            production,
        },
        envs,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_is_either_explicitly_empty_or_a_complete_positive_pair() {
        assert_eq!(checked_cut(None, None, 1).expect("empty"), None);
        let last = 1_i64 << 40;
        assert_eq!(
            checked_cut(Some(1), Some(last), 1).expect("last"),
            Some((1, last))
        );
        for pair in [
            (Some(1), None),
            (None, Some(1)),
            (Some(0), Some(1)),
            (Some(1), Some(0)),
            (Some(-1), Some(1)),
            (Some(1), Some(-1)),
            (Some(1), Some(last + 1)),
        ] {
            assert!(matches!(
                checked_cut(pair.0, pair.1, 1),
                Err(CaptureError::Unavailable)
            ));
        }
    }

    #[test]
    fn v1_digest_preserves_numeric_fields_and_writes_two_nulls_for_empty() {
        let request = HourlyEvidenceRequest {
            operation_id: Uuid::from_u128(1),
            dataset_id: Uuid::from_u128(2),
            activation_id: Uuid::from_u128(3),
            epoch: 1,
            organization_scope: OrganizationScope::All,
            from_hour: "2026-01-01T11:00:00Z".parse().expect("start"),
            to_hour: "2026-01-01T12:00:00Z".parse().expect("end"),
        };
        for (cut, fields) in [(Some((150, 151)), "150,151"), (None, "null,null")] {
            let expected: [u8; 32] = Sha256::new()
                .chain_update(b"ledger-cp-verification-v1\0")
                .chain_update(format!(
                    r#"["{}","{}","{}",1,null,"2026-01-01T11:00:00Z","2026-01-01T12:00:00Z",{fields}]"#,
                    request.operation_id, request.dataset_id, request.activation_id,
                ))
                .chain_update(b"\0hours\0")
                .finalize().into();
            assert_eq!(
                digest(&request, cut, &ActualHours::new(), &BTreeSet::new()),
                expected
            );
        }
    }
}
