//! CAS via `journal.commit_processing` plus counters in one write transaction.

use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use sqlx::PgConnection;
use sqlx::Row;
use thiserror::Error;
use uuid::Uuid;

use crate::journal::read::Origin;
use crate::mapping::{BillClass, EnvKind};

#[derive(Debug, Error)]
pub enum CasError {
    #[error("journal cas sql: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("commit_processing refused or returned unexpected null")]
    Refused,
    /// data-model / capacity: ≤ [`crate::batch::MAX_ORGS_PER_PACKET`] org rows per packet.
    #[error("org_processed_bytes packet has {0} orgs; max is 100")]
    TooManyOrgs(usize),
}

/// Closed exposure v1 keys (alphabetical / COLLATE "C"), matching the helper.
pub const EXPOSURE_KEYS: &[&str] = &[
    "cycle_id",
    "from_seq",
    "from_txid",
    "min_accepted_at",
    "mode",
    "observed_h",
    "previous_floor_p",
    "reason",
    "row_count",
    "source_activation_id",
    "source_dataset_id",
    "source_epoch",
    "to_seq",
    "to_txid",
    "version",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureMode {
    Advancing,
    AlreadyCovered,
    Empty,
    Unavailable,
}

impl ExposureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Advancing => "advancing",
            Self::AlreadyCovered => "already_covered",
            Self::Empty => "empty",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExposureV1 {
    pub mode: ExposureMode,
    pub reason: Option<&'static str>,
    pub cycle_id: Uuid,
    pub from_txid: Option<u64>,
    pub from_seq: Option<i64>,
    pub to_txid: Option<u64>,
    pub to_seq: Option<i64>,
    pub observed_h: u64,
    pub min_accepted_at: Option<DateTime<Utc>>,
    pub previous_floor_p: Option<DateTime<Utc>>,
    pub row_count: i64,
    pub source: Origin,
}

impl ExposureV1 {
    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "cycle_id": self.cycle_id,
            "from_seq": self.from_seq,
            "from_txid": self.from_txid.map(|v| v.to_string()),
            "min_accepted_at": self.min_accepted_at.map(format_time),
            "mode": self.mode.as_str(),
            "observed_h": self.observed_h.to_string(),
            "previous_floor_p": self.previous_floor_p.map(format_time),
            "reason": self.reason,
            "row_count": self.row_count,
            "source_activation_id": self.source.activation_id,
            "source_dataset_id": self.source.dataset_id,
            "source_epoch": self.source.epoch,
            "to_seq": self.to_seq,
            "to_txid": self.to_txid.map(|v| v.to_string()),
            "version": 1,
        })
    }
}

fn format_time(ts: DateTime<Utc>) -> String {
    ts.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

#[derive(Debug, Clone)]
pub struct CommitArgs {
    pub expected: Origin,
    pub expected_txid: Option<u64>,
    pub expected_seq: Option<i64>,
    pub next_txid: Option<u64>,
    pub next_seq: Option<i64>,
    pub next_accepted_at: Option<DateTime<Utc>>,
    pub next_processed_until: DateTime<Utc>,
    pub next_registry_seq: i64,
    pub closed_h: u64,
    pub cycle_id: Uuid,
    pub exposure: ExposureV1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgBytesDelta {
    pub organization_id: Uuid,
    pub lane: i16,
    pub bytes: i64,
}

impl OrgBytesDelta {
    pub fn lane_for(env_kind: EnvKind, bill_class: BillClass) -> i16 {
        // Lane 1: production and bill_class ≠ diagnostic; lane 2: staging or diagnostic.
        if env_kind == EnvKind::Staging || bill_class == BillClass::Diagnostic {
            2
        } else {
            1
        }
    }
}

/// Begin the CAS write transaction with `synchronous_commit = local`.
pub async fn begin_cas_txn(conn: &mut PgConnection) -> Result<(), CasError> {
    sqlx::query("BEGIN").execute(&mut *conn).await?;
    sqlx::query("SET LOCAL synchronous_commit = local")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn commit_txn(conn: &mut PgConnection) -> Result<(), CasError> {
    sqlx::query("COMMIT").execute(&mut *conn).await?;
    Ok(())
}

pub async fn rollback_txn(conn: &mut PgConnection) -> Result<(), CasError> {
    sqlx::query("ROLLBACK").execute(&mut *conn).await?;
    Ok(())
}

/// Call `journal.commit_processing`. `true` = applied; `false` = exact retry / unavailable sticky.
pub async fn commit_processing(
    conn: &mut PgConnection,
    args: &CommitArgs,
) -> Result<bool, CasError> {
    let exposure = args.exposure.to_json();
    let row = sqlx::query("SELECT journal.commit_processing($1::uuid, $2::uuid, $3::integer, $4::text::xid8, $5::bigint, $6::text::xid8, $7::bigint, $8::timestamptz, $9::timestamptz, $10::bigint, $11::text::xid8, $12::uuid, $13::jsonb)")
    .bind(args.expected.dataset_id)
    .bind(args.expected.activation_id)
    .bind(args.expected.epoch)
    .bind(args.expected_txid.map(|v| v.to_string()))
    .bind(args.expected_seq)
    .bind(args.next_txid.map(|v| v.to_string()))
    .bind(args.next_seq)
    .bind(args.next_accepted_at)
    .bind(args.next_processed_until)
    .bind(args.next_registry_seq)
    .bind(args.closed_h.to_string())
    .bind(args.cycle_id)
    .bind(exposure)
    .fetch_one(&mut *conn)
    .await?;
    Ok(row.try_get(0)?)
}

/// Capacity check shared with the packet trimmer (data-model ≤ 100 orgs/packet).
pub fn require_org_limit(deltas: &[OrgBytesDelta]) -> Result<(), CasError> {
    if deltas.len() > crate::batch::MAX_ORGS_PER_PACKET {
        return Err(CasError::TooManyOrgs(deltas.len()));
    }
    Ok(())
}

/// Upsert processed bytes in the same outer transaction as CAS.
///
/// Capacity / data-model bound: ≤ 100 org rows per packet. The cycle trims
/// before mapping; this refuses (no silent `take(100)`) if a caller exceeds it.
pub async fn apply_org_bytes(
    conn: &mut PgConnection,
    deltas: &[OrgBytesDelta],
) -> Result<(), CasError> {
    require_org_limit(deltas)?;
    for delta in deltas {
        sqlx::query("INSERT INTO journal.org_processed_bytes AS o (organization_id, lane, bytes) VALUES ($1, $2, $3) ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = o.bytes + EXCLUDED.bytes")
        .bind(delta.organization_id)
        .bind(delta.lane)
        .bind(delta.bytes)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Reset `worker_restart.restarts` for the current epoch after a successful CAS.
/// Point lookup / update only — never DELETE.
pub async fn reset_worker_restart(
    conn: &mut PgConnection,
    origin: &Origin,
    txid: Option<u64>,
    seq: Option<i64>,
) -> Result<(), CasError> {
    sqlx::query("INSERT INTO journal.worker_restart AS w (dataset_id, activation_id, epoch, txid, seq, restarts, updated_at) VALUES ($1, $2, $3, $4::text::xid8, $5, 0, clock_timestamp()) ON CONFLICT (epoch) DO UPDATE SET dataset_id = EXCLUDED.dataset_id, activation_id = EXCLUDED.activation_id, txid = EXCLUDED.txid, seq = EXCLUDED.seq, restarts = 0, updated_at = EXCLUDED.updated_at")
    .bind(origin.dataset_id)
    .bind(origin.activation_id)
    .bind(origin.epoch)
    .bind(txid.map(|v| v.to_string()))
    .bind(seq)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_ingestion::budget_sampler::Lane;

    /// Bytes are added to a lane by the sampler and taken out by the worker,
    /// and a rollback pairs any two versions of them. A row counted in
    /// different lanes makes the recount negative and closes intake for every
    /// organization, so this table must not change (ADR-0011).
    #[test]
    fn the_worker_takes_bytes_out_of_the_lane_of_every_released_sampler() {
        use BillClass::{Billable, Bot, Diagnostic};
        use EnvKind::{Production, Staging};
        for (env_kind, bill_class, lane) in [
            (Production, Billable, 1),
            (Production, Bot, 1),
            // A token event or an engagement signal.
            (Production, Diagnostic, 2),
            (Staging, Billable, 2),
            (Staging, Bot, 2),
            (Staging, Diagnostic, 2),
        ] {
            let sampler = Lane::of(env_kind as i16, bill_class as i16).code();
            let worker = OrgBytesDelta::lane_for(env_kind, bill_class);
            assert_eq!((sampler, worker), (lane, lane));
        }
    }

    #[test]
    fn exposure_keys_match_closed_v1() {
        let keys: Vec<_> = EXPOSURE_KEYS.to_vec();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
        assert_eq!(keys.len(), 15);
        assert!(keys.contains(&"version"));
        assert!(keys.contains(&"previous_floor_p"));
    }

    #[test]
    fn exposure_json_has_exact_key_set() {
        let exposure = ExposureV1 {
            mode: ExposureMode::Empty,
            reason: None,
            cycle_id: Uuid::nil(),
            from_txid: None,
            from_seq: None,
            to_txid: None,
            to_seq: None,
            observed_h: 1,
            min_accepted_at: None,
            previous_floor_p: None,
            row_count: 0,
            source: Origin {
                dataset_id: Uuid::from_u128(1),
                activation_id: Uuid::from_u128(2),
                epoch: 1,
            },
        };
        let obj = exposure.to_json().as_object().unwrap().clone();
        let mut keys: Vec<_> = obj.keys().cloned().collect();
        keys.sort();
        let expected: Vec<_> = EXPOSURE_KEYS.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(keys, expected);
    }

    #[test]
    fn worker_restart_sql_never_deletes() {
        let src = include_str!("cas.rs");
        let code = src.split("#[cfg(test)]").next().expect("code");
        assert!(code.contains("restarts = 0"));
        assert!(!code.contains(&format!("DELETE FROM journal.{}", "worker_restart")));
    }

    #[test]
    fn apply_org_bytes_refuses_more_than_capacity_orgs() {
        let deltas: Vec<_> = (0..101)
            .map(|i| OrgBytesDelta {
                organization_id: Uuid::from_u128(i + 1),
                lane: 1,
                bytes: 1,
            })
            .collect();
        assert_eq!(
            require_org_limit(&deltas).unwrap_err().to_string(),
            "org_processed_bytes packet has 101 orgs; max is 100"
        );
        assert!(require_org_limit(&deltas[..100]).is_ok());
    }
}
