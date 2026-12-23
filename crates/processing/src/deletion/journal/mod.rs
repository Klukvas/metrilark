//! `journal_purge` step (4-06 S7, ADR-0007 p. 7, D-8): deletes a deleted
//! project's or organization's rows from journal-pg as `journal_maint`.
//!
//! Event rows go first, by `organization_id` and, for a project, `project_id`;
//! then the dedup key tables, by the entity's `environment_id` list. Each batch
//! is one REPEATABLE READ transaction on one hourly leaf, at most 5000 rows,
//! under the 5 s statement and transaction timeouts; a batch slower than half
//! of that halves the next one. The bound is `cleanup_bound` (journal cursor,
//! aged ledger position, sampler cursor, H): rows above it stay, and the step
//! waits instead of skipping. `maint_paused_at` stops it before any DELETE.
//! `key_usage` is not written here: the sampler's closed-hour sweep recounts
//! it from the remaining keys.
//!
//! [`JournalPurge`] is the runner's step around it (S21).
mod sql;
mod step;

pub use step::JournalPurge;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Largest batch the journal functions accept (ADR-0007 p. 7).
pub const MAX_BATCH: i32 = 5000;
/// Smallest batch after halving: progress stays measurable on a slow disk.
pub const MIN_BATCH: i32 = 100;
/// A batch slower than this halves the next one (half of the 5 s timeout).
pub const SLOW_BATCH: Duration = Duration::from_millis(2500);

/// Order of the purge: event rows before the keys they were deduplicated by.
const RELATIONS: [&str; 3] = ["event", "dedup_event_key", "dedup_business_key"];

/// Rows of one deleted entity in journal-pg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurgeScope {
    organization_id: Uuid,
    project_id: Option<Uuid>,
    environment_ids: Vec<Uuid>,
}

impl PurgeScope {
    pub fn project(organization_id: Uuid, project_id: Uuid, environment_ids: Vec<Uuid>) -> Self {
        Self {
            organization_id,
            project_id: Some(project_id),
            environment_ids,
        }
    }

    pub fn organization(organization_id: Uuid, environment_ids: Vec<Uuid>) -> Self {
        Self {
            organization_id,
            project_id: None,
            environment_ids,
        }
    }

    fn leaf<'a>(&'a self, relation: &'a str, hour: DateTime<Utc>) -> sql::Leaf<'a> {
        sql::Leaf {
            relation,
            hour,
            organization_id: self.organization_id,
            project_id: self.project_id,
            environment_ids: &self.environment_ids,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PurgeOutcome {
    /// Another session holds the cleanup key (10601, 4); retry later.
    Busy,
    /// A batch was refused: `paused`, `above_bound`, `denied` or a bound
    /// verdict (`missing_bound`, `ledger_young`, an ancestry error). Rows
    /// deleted before the refusal stay deleted; the next run continues.
    Waiting {
        relation: String,
        hour: DateTime<Utc>,
        verdict: String,
        deleted: i64,
    },
    /// Every leaf is purged and the repeated count is 0.
    Purged(PurgeReport),
    /// All batches succeeded but the repeated count still sees rows.
    Remaining { rows: i64, report: PurgeReport },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub deleted: i64,
    pub batches: u32,
    pub slowest_batch: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum PurgeError {
    #[error("journal_purge {stage}: {source}")]
    Sql {
        stage: &'static str,
        #[source]
        source: sqlx::Error,
    },
    /// The call failed and so did its ROLLBACK: the session is aborted and
    /// the caller drops it.
    #[error("journal_purge {stage}: {source}; rollback: {rollback}")]
    Aborted {
        stage: &'static str,
        #[source]
        source: sqlx::Error,
        rollback: sqlx::Error,
    },
}

fn at(stage: &'static str) -> impl FnOnce(sqlx::Error) -> PurgeError {
    move |source| PurgeError::Sql { stage, source }
}

enum LeafResult {
    Done,
    Refused(String),
}

/// One run of the step on a dedicated `journal_maint` session. The cleanup
/// key is released before returning, also after an error inside the run.
pub async fn journal_purge(
    conn: &mut PgConnection,
    scope: &PurgeScope,
) -> Result<PurgeOutcome, PurgeError> {
    if !sql::try_lock(conn).await.map_err(at("lock"))? {
        return Ok(PurgeOutcome::Busy);
    }
    let outcome = locked_run(conn, scope).await;
    let released = sql::unlock(conn).await.map_err(at("unlock"));
    let outcome = outcome?;
    released?;
    Ok(outcome)
}

async fn locked_run(
    conn: &mut PgConnection,
    scope: &PurgeScope,
) -> Result<PurgeOutcome, PurgeError> {
    sql::timeouts_5s(conn).await.map_err(at("timeouts"))?;
    let leaves = ordered_leaves(sql::leaves(conn).await.map_err(at("leaves"))?);
    let mut report = PurgeReport::default();
    for (relation, hour) in &leaves {
        let leaf = scope.leaf(relation, *hour);
        if let LeafResult::Refused(verdict) = purge_leaf(conn, &leaf, &mut report).await? {
            return Ok(PurgeOutcome::Waiting {
                relation: relation.clone(),
                hour: *hour,
                verdict,
                deleted: report.deleted,
            });
        }
    }
    let rows = recount(conn, scope, &leaves).await?;
    Ok(if rows == 0 {
        PurgeOutcome::Purged(report)
    } else {
        PurgeOutcome::Remaining { rows, report }
    })
}

/// The entity's rows left in journal-pg, counted as the purge recounts them
/// (the verifying step, ADR-0007 п. 12); `None` while another session holds
/// the cleanup key. The key is released before returning.
pub async fn journal_remaining(
    conn: &mut PgConnection,
    scope: &PurgeScope,
) -> Result<Option<i64>, PurgeError> {
    if !sql::try_lock(conn).await.map_err(at("lock"))? {
        return Ok(None);
    }
    let counted = locked_count(conn, scope).await;
    let released = sql::unlock(conn).await.map_err(at("unlock"));
    let counted = counted?;
    released?;
    Ok(Some(counted))
}

async fn locked_count(conn: &mut PgConnection, scope: &PurgeScope) -> Result<i64, PurgeError> {
    sql::timeouts_5s(conn).await.map_err(at("timeouts"))?;
    let leaves = ordered_leaves(sql::leaves(conn).await.map_err(at("leaves"))?);
    recount(conn, scope, &leaves).await
}

async fn recount(
    conn: &mut PgConnection,
    scope: &PurgeScope,
    leaves: &[(String, DateTime<Utc>)],
) -> Result<i64, PurgeError> {
    let mut rows = 0;
    for (relation, hour) in leaves {
        sql::begin(conn).await.map_err(at("recount"))?;
        let counted = sql::purge_count(conn, &scope.leaf(relation, *hour)).await;
        rows += finish(conn, "recount", counted).await?;
    }
    Ok(rows)
}

/// Leaves of the purged tables, events first, each table oldest hour first.
fn ordered_leaves(mut leaves: Vec<(String, DateTime<Utc>)>) -> Vec<(String, DateTime<Utc>)> {
    leaves.retain(|(relation, _)| RELATIONS.contains(&relation.as_str()));
    leaves.sort_by_key(|(relation, hour)| {
        let rank = RELATIONS.iter().position(|name| name == relation);
        (rank, *hour)
    });
    leaves
}

async fn purge_leaf(
    conn: &mut PgConnection,
    leaf: &sql::Leaf<'_>,
    report: &mut PurgeReport,
) -> Result<LeafResult, PurgeError> {
    let mut limit = MAX_BATCH;
    loop {
        let started = Instant::now();
        sql::begin(conn).await.map_err(at("batch"))?;
        let deleted = sql::purge_batch(conn, leaf, limit).await;
        let batch = finish(conn, "batch", deleted).await?;
        let elapsed = started.elapsed();
        report.batches += 1;
        report.slowest_batch = report.slowest_batch.max(elapsed);
        if batch.verdict != "ok" {
            return Ok(LeafResult::Refused(batch.verdict));
        }
        report.deleted += batch.deleted;
        // A short batch is not the end: rows above the bound may remain, and
        // only the next call, deleting nothing, says `above_bound` or `ok`.
        if batch.deleted == 0 {
            return Ok(LeafResult::Done);
        }
        limit = next_limit(limit, elapsed);
    }
}

fn next_limit(limit: i32, elapsed: Duration) -> i32 {
    if elapsed > SLOW_BATCH {
        (limit / 2).max(MIN_BATCH)
    } else {
        limit
    }
}

/// Ends the REPEATABLE READ transaction of one call: COMMIT after success,
/// ROLLBACK after an error.
async fn finish<T>(
    conn: &mut PgConnection,
    stage: &'static str,
    result: Result<T, sqlx::Error>,
) -> Result<T, PurgeError> {
    match result {
        Ok(value) => {
            sql::commit(conn).await.map_err(at(stage))?;
            Ok(value)
        }
        Err(source) => match sql::rollback(conn).await {
            Ok(()) => Err(PurgeError::Sql { stage, source }),
            Err(rollback) => Err(PurgeError::Aborted {
                stage,
                source,
                rollback,
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(h: u32) -> DateTime<Utc> {
        chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 16, h, 0, 0).unwrap()
    }

    #[test]
    fn events_come_before_keys_and_hours_ascend() {
        let leaves = vec![
            ("dedup_business_key".to_owned(), hour(1)),
            ("event".to_owned(), hour(2)),
            ("dedup_event_key".to_owned(), hour(0)),
            ("event".to_owned(), hour(1)),
            ("other".to_owned(), hour(0)),
        ];
        let ordered: Vec<_> = ordered_leaves(leaves)
            .into_iter()
            .map(|(relation, at)| (relation, at.format("%H").to_string()))
            .collect();
        let expected = [
            ("event", "01"),
            ("event", "02"),
            ("dedup_event_key", "00"),
            ("dedup_business_key", "01"),
        ];
        assert_eq!(
            ordered,
            expected.map(|(r, h)| (r.to_owned(), h.to_owned())).to_vec()
        );
    }

    #[test]
    fn slow_batches_halve_down_to_the_floor() {
        assert_eq!(next_limit(MAX_BATCH, Duration::from_millis(100)), MAX_BATCH);
        assert_eq!(next_limit(MAX_BATCH, Duration::from_secs(3)), 2500);
        assert_eq!(next_limit(150, Duration::from_secs(3)), MIN_BATCH);
    }
}
