//! Budget snapshot reader of ingestion (2-01 S6, D6; ADR-0001 §9).
//!
//! `ingest_writer` (SELECT on `budget_snapshot`, S3) re-reads the global and
//! the organization rows every 2 s ([`crate::budget_sampler::SNAPSHOT_REREAD`]).
//! The age of a reading is `clock_timestamp() − written_at` by the primary
//! clock, taken in the same SELECT, plus the monotonic time since the read.
//! A failed read is [`Observation::Stale`]; no global row is
//! [`Observation::Missing`]. Global fields come from the global row only;
//! an organization without a row has zero usage. Not wired to HTTP here:
//! 2-02 maps [`super::BudgetRefusal`] onto its closed `UnavailableReason`.
use super::sql::{BudgetRow, QuotaRow};
use crate::budget_sampler::{Mode, SNAPSHOT_FUTURE_TOLERANCE, SNAPSHOT_MAX_AGE};
use sqlx::Error;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Fields of the global row (sizes in bytes, lag in ms; all ≥ 0 by CHECK).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalBudget {
    pub unprocessed_bytes: u64,
    pub side_pool_bytes: u64,
    pub key_bytes: u64,
    pub free_bytes: u64,
    pub mode: Mode,
    pub n_live: u64,
    pub horizon_lag_ms: u64,
}

/// Fields of one organization row; a missing row is all zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrganizationBudget {
    /// Both lanes.
    pub unprocessed_bytes: u64,
    /// Lane 2 only (side pool share, К-9).
    pub side_bytes: u64,
    /// `225 × Σ keys` of the organization.
    pub key_bytes: u64,
}

/// One cell of the quota grid an organization with a known window gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QuotaCell {
    pub organization_id: Uuid,
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
}

/// A published cell: the signed count and the window it was summed over
/// (2-38). The window travels with the count, because the sampler's CP
/// window read and admission's plan cache refresh independently: a count
/// of another window must never meet the current window's limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaCount {
    pub window_start: chrono::DateTime<chrono::Utc>,
    pub count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub global: GlobalBudget,
    pub organizations: HashMap<Uuid, OrganizationBudget>,
    /// `window_count` (signed) of the quota rows published by the same cycle
    /// as the global row, each with its own `window_start`. A missing cell is
    /// unknown, never zero (2-03 part 3, 2-38).
    pub quota: HashMap<QuotaCell, QuotaCount>,
    /// Exact cut of this publication; absent on older sampler publications.
    pub counted: Option<super::CountedBoundary>,
    /// Current epoch is genesis without seed metadata or has a verified seed.
    pub quota_epoch_ready: bool,
    pub written_at: chrono::DateTime<chrono::Utc>,
    /// `clock_timestamp() − written_at` of the global row at read time (ms;
    /// negative when `written_at` lies in the future).
    pub server_age_ms: i64,
}

impl BudgetSnapshot {
    pub fn organization(&self, organization: Uuid) -> OrganizationBudget {
        self.organizations
            .get(&organization)
            .copied()
            .unwrap_or_default()
    }
}

/// What admission may use at a given monotonic instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation<'a> {
    /// No snapshot read yet, or no global row.
    Missing,
    /// Read failed, older than 30 s, or `written_at` more than 1 s ahead.
    Stale,
    Fresh {
        snapshot: &'a BudgetSnapshot,
        age_ms: u64,
    },
}

/// Age of a reading: `None` (stale) beyond 30 s or more than 1 s in the future.
pub fn freshness(server_age_ms: i64, elapsed: Duration) -> Option<u64> {
    let tolerance = i64::try_from(SNAPSHOT_FUTURE_TOLERANCE.as_millis()).unwrap_or(i64::MAX);
    if server_age_ms < -tolerance {
        return None;
    }
    let server = u64::try_from(server_age_ms).unwrap_or(0);
    let elapsed = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let age = server.saturating_add(elapsed);
    let bound = u64::try_from(SNAPSHOT_MAX_AGE.as_millis()).unwrap_or(u64::MAX);
    (age <= bound).then_some(age)
}

#[derive(Clone, Debug)]
enum Reading {
    Unread,
    Failed,
    Missing,
    Read {
        snapshot: Arc<BudgetSnapshot>,
        read_at: Instant,
    },
}

/// Holds the last reading; [`Self::refresh`] replaces it.
#[derive(Clone, Debug)]
pub struct BudgetSnapshotReader {
    pool: PgPool,
    last: Reading,
}

impl BudgetSnapshotReader {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            last: Reading::Unread,
        }
    }

    /// One SELECT; any failure makes the reader stale until the next success
    /// and is returned for the caller's log (its SQLSTATE, never the text).
    pub async fn refresh(&mut self) -> Result<(), Error> {
        match read(&self.pool).await {
            Ok(Some(snapshot)) => {
                self.last = Reading::Read {
                    snapshot: Arc::new(snapshot),
                    read_at: Instant::now(),
                };
                Ok(())
            }
            Ok(None) => {
                self.last = Reading::Missing;
                Ok(())
            }
            Err(error) => {
                self.last = Reading::Failed;
                Err(error)
            }
        }
    }

    pub fn observe(&self, now: Instant) -> Observation<'_> {
        match &self.last {
            Reading::Unread | Reading::Missing => Observation::Missing,
            Reading::Failed => Observation::Stale,
            Reading::Read { snapshot, read_at } => {
                match freshness(
                    snapshot.server_age_ms,
                    now.saturating_duration_since(*read_at),
                ) {
                    Some(age_ms) => Observation::Fresh { snapshot, age_ms },
                    None => Observation::Stale,
                }
            }
        }
    }
}

/// `Ok(None)` without a global row; a malformed row is a protocol error.
pub(crate) async fn read(pool: &PgPool) -> Result<Option<BudgetSnapshot>, Error> {
    let rows = super::sql::budget_rows(pool).await?;
    assemble(&rows).map_err(|reason| Error::Protocol(format!("budget_snapshot: {reason}")))
}

/// The snapshot from its rows: the global row gives every global field and
/// the age; organization rows give only their own usage; quota rows of the
/// current cycle give the window counts.
pub(crate) fn assemble(rows: &[BudgetRow]) -> Result<Option<BudgetSnapshot>, &'static str> {
    let mut global = None;
    let mut organizations = HashMap::new();
    let mut quota = HashMap::new();
    for row in rows {
        let bytes =
            |index: usize| u64::try_from(row.values[index]).map_err(|_| "negative budget value");
        match (row.scope.as_str(), row.organization_id, row.quota) {
            ("quota", Some(organization_id), Some(cell)) => {
                add_quota(&mut quota, organization_id, cell)?;
            }
            (_, _, Some(_)) => return Err("unexpected budget row"),
            ("global", None, None) => {
                let budget = GlobalBudget {
                    unprocessed_bytes: bytes(0)?,
                    side_pool_bytes: bytes(2)?,
                    key_bytes: bytes(4)?,
                    free_bytes: bytes(6)?,
                    mode: Mode::from_last_row(Some(&row.mode))?,
                    n_live: bytes(7)?,
                    horizon_lag_ms: bytes(8)?,
                };
                global = Some((
                    budget,
                    row.server_age_ms,
                    row.counted,
                    row.quota_epoch_ready,
                    row.written_at,
                ));
            }
            ("organization", Some(organization), None) => {
                let budget = OrganizationBudget {
                    unprocessed_bytes: bytes(1)?,
                    side_bytes: bytes(3)?,
                    key_bytes: bytes(5)?,
                };
                organizations.insert(organization, budget);
            }
            _ => return Err("unexpected budget row"),
        }
    }
    Ok(global.map(
        |(global, server_age_ms, counted, quota_epoch_ready, written_at)| BudgetSnapshot {
            global,
            organizations,
            quota,
            counted,
            quota_epoch_ready,
            written_at,
            server_age_ms,
        },
    ))
}

/// Rows of earlier cycles stay behind (the sampler has no DELETE): they mean
/// "unknown" and are skipped. A repeated current cell is a protocol error.
fn add_quota(
    quota: &mut HashMap<QuotaCell, QuotaCount>,
    organization_id: Uuid,
    row: QuotaRow,
) -> Result<(), &'static str> {
    if !(1..=2).contains(&row.env_kind)
        || !(1..=2).contains(&row.source_class)
        || !(1..=3).contains(&row.bill_class)
    {
        return Err("quota dimension out of range");
    }
    if !row.current {
        return Ok(());
    }
    let cell = QuotaCell {
        organization_id,
        env_kind: row.env_kind,
        source_class: row.source_class,
        bill_class: row.bill_class,
    };
    let value = QuotaCount {
        window_start: row.window_start,
        count: row.window_count,
    };
    if quota.insert(cell, value).is_some() {
        return Err("duplicate quota row");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BudgetRow, QuotaCell, QuotaCount, QuotaRow, assemble, freshness};
    use crate::budget_sampler::Mode;
    use uuid::Uuid;

    fn row(scope: &str, organization: Option<u128>, values: [i64; 9], mode: &str) -> BudgetRow {
        BudgetRow {
            scope: scope.to_owned(),
            organization_id: organization.map(Uuid::from_u128),
            values,
            mode: mode.to_owned(),
            server_age_ms: 1_500,
            quota: None,
            counted: None,
            quota_epoch_ready: false,
            written_at: chrono::DateTime::UNIX_EPOCH,
        }
    }

    fn window(hour: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::UNIX_EPOCH + chrono::Duration::hours(hour)
    }

    fn quota(organization: u128, bill_class: i16, window_count: i64, current: bool) -> BudgetRow {
        BudgetRow {
            quota: Some(QuotaRow {
                window_start: window(1),
                env_kind: 1,
                source_class: 2,
                bill_class,
                window_count,
                current,
            }),
            ..row("quota", Some(organization), [0; 9], "synchronous")
        }
    }

    #[test]
    fn global_fields_come_from_the_global_row_only() {
        let rows = [
            row(
                "organization",
                Some(1),
                [9, 10, 9, 11, 9, 12, 9, 9, 9],
                "degraded",
            ),
            row(
                "global",
                None,
                [100, 1, 20, 2, 300, 3, 4_000, 2, 50],
                "degraded",
            ),
        ];
        let snapshot = assemble(&rows).expect("valid").expect("global");
        assert_eq!(snapshot.global.unprocessed_bytes, 100);
        assert_eq!(snapshot.global.side_pool_bytes, 20);
        assert_eq!(snapshot.global.key_bytes, 300);
        assert_eq!(snapshot.global.free_bytes, 4_000);
        assert_eq!(snapshot.global.mode, Mode::Degraded);
        assert_eq!(
            (snapshot.global.n_live, snapshot.global.horizon_lag_ms),
            (2, 50)
        );
        assert_eq!(snapshot.server_age_ms, 1_500);
        let own = snapshot.organization(Uuid::from_u128(1));
        assert_eq!(
            (own.unprocessed_bytes, own.side_bytes, own.key_bytes),
            (10, 11, 12)
        );
        assert_eq!(
            snapshot.organization(Uuid::from_u128(2)),
            Default::default()
        );
    }

    #[test]
    fn missing_global_row_and_malformed_rows() {
        assert_eq!(assemble(&[]), Ok(None));
        assert_eq!(
            assemble(&[row("organization", Some(1), [0; 9], "synchronous")]),
            Ok(None)
        );
        let negative = [row(
            "global",
            None,
            [-1, 0, 0, 0, 0, 0, 0, 0, 0],
            "synchronous",
        )];
        assert_eq!(assemble(&negative), Err("negative budget value"));
        assert_eq!(
            assemble(&[row("global", None, [0; 9], "other")]),
            Err("durability_mode_unknown")
        );
        assert_eq!(
            assemble(&[row("quota", Some(1), [0; 9], "synchronous")]),
            Err("unexpected budget row"),
            "a quota row without its dimensions"
        );
    }

    #[test]
    fn quota_rows_of_the_current_cycle_only_and_no_duplicates() {
        let global = row("global", None, [0; 9], "synchronous");
        let rows = [
            global.clone(),
            quota(1, 1, -3, true),
            quota(1, 2, 0, true),
            quota(1, 3, 99, false),
            quota(2, 1, 7, false),
        ];
        let snapshot = assemble(&rows).expect("valid").expect("global");
        let cell = |organization, bill_class| QuotaCell {
            organization_id: Uuid::from_u128(organization),
            env_kind: 1,
            source_class: 2,
            bill_class,
        };
        assert_eq!(
            snapshot.quota.len(),
            2,
            "rows of earlier cycles are unknown"
        );
        assert_eq!(
            snapshot.quota.get(&cell(1, 1)),
            Some(&QuotaCount {
                window_start: window(1),
                count: -3
            }),
            "signed count with its window"
        );
        assert_eq!(
            snapshot.quota.get(&cell(1, 2)),
            Some(&QuotaCount {
                window_start: window(1),
                count: 0
            })
        );
        assert_eq!(snapshot.quota.get(&cell(1, 3)), None);
        assert_eq!(snapshot.quota.get(&cell(2, 1)), None);
        assert_eq!(
            assemble(&[global.clone(), quota(1, 1, 1, true), quota(1, 1, 2, true)]),
            Err("duplicate quota row")
        );
        assert_eq!(
            assemble(&[global.clone(), quota(1, 4, 1, true)]),
            Err("quota dimension out of range")
        );
        let organization_with_dimensions = BudgetRow {
            scope: "organization".into(),
            ..quota(1, 1, 1, true)
        };
        assert_eq!(
            assemble(&[global, organization_with_dimensions]),
            Err("unexpected budget row")
        );
    }
    use std::time::Duration;

    #[test]
    fn age_is_server_age_plus_monotonic_elapsed_up_to_thirty_seconds() {
        assert_eq!(freshness(0, Duration::ZERO), Some(0));
        assert_eq!(freshness(10_000, Duration::from_secs(19)), Some(29_000));
        assert_eq!(
            freshness(10_000, Duration::from_secs(20)),
            Some(30_000),
            "30 s is not stale"
        );
        assert_eq!(
            freshness(10_000, Duration::from_millis(20_001)),
            None,
            "> 30 s"
        );
        assert_eq!(freshness(30_001, Duration::ZERO), None);
        assert_eq!(
            freshness(0, Duration::from_millis(30_001)),
            None,
            "elapsed alone"
        );
    }

    #[test]
    fn future_written_at_beyond_one_second_is_stale() {
        assert_eq!(
            freshness(-1_000, Duration::ZERO),
            Some(0),
            "1 s ahead tolerated"
        );
        assert_eq!(freshness(-1_001, Duration::ZERO), None);
        assert_eq!(freshness(-500, Duration::from_secs(5)), Some(5_000));
        assert_eq!(freshness(i64::MIN, Duration::ZERO), None);
        assert_eq!(freshness(i64::MAX, Duration::ZERO), None);
    }
}
