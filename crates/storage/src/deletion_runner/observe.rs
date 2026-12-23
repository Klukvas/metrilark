//! What the deletion alerts of 4-08 read (D1): the age of the oldest copy
//! outbox row, of the open jobs' fence and acknowledgement, of the pauses and
//! of the unconfirmed holds. Read once per cycle under `cp_deletion_runner`,
//! before the pause and leadership checks, so the series keep moving while a
//! pause stands. The worker turns [`Ages`] into gauges; no id leaves here.
use super::RunnerDbError;
use chrono::{DateTime, Utc};

/// Everything is `Option`/vector as the control plane holds it; ages are
/// computed apart from the read, from the caller's clock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// `registry_copy_outbox.created_at` of the oldest row.
    pub outbox_oldest: Option<DateTime<Utc>>,
    pub jobs: Vec<JobStamps>,
    /// `maintenance_pause.paused_at` of every pause.
    pub pauses: Vec<DateTime<Utc>>,
    pub holds: Vec<HoldStamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStamps {
    pub state: OpenState,
    pub purge_after: DateTime<Utc>,
    pub fenced_at: Option<DateTime<Utc>>,
    pub fence_acked_at: Option<DateTime<Utc>>,
}

/// The four states of `deletion_job` before `deleted` or `cancelled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenState {
    Scheduled,
    Fenced,
    Purging,
    Verifying,
}

/// Which alert family an unconfirmed hold belongs to (ADR-0008 п. 7):
/// a project or organization hold stops the deletion at once, a `user` or
/// `property_key` hold waits for a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldScope {
    ProjectOrg,
    UserKey,
}

impl HoldScope {
    /// The `scope` label of the hold gauges.
    pub fn label(self) -> &'static str {
        match self {
            HoldScope::ProjectOrg => "project_org",
            HoldScope::UserKey => "user_key",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldStamp {
    pub scope: HoldScope,
    pub held_at: DateTime<Utc>,
}

/// The gauges' values; every age is 0 while nothing is open.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ages {
    pub outbox_oldest_seconds: f64,
    /// Longest `now - purge_after` of a job still `deleting.scheduled`.
    pub fence_overdue_seconds: f64,
    /// Longest `now - fenced_at` of a `deleting.fenced` job without ack.
    pub fence_ack_missing_seconds: f64,
    /// Longest `now - fence_acked_at` of an open job.
    pub acked_unfinished_seconds: f64,
    pub pause_oldest_seconds: f64,
    pub project_org: HoldAges,
    pub user_key: HoldAges,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HoldAges {
    pub unconfirmed: usize,
    pub oldest_seconds: f64,
}

impl HoldAges {
    fn of(holds: &[HoldStamp], scope: HoldScope, now: DateTime<Utc>) -> Self {
        let own = holds.iter().filter(|hold| hold.scope == scope);
        Self {
            unconfirmed: own.clone().count(),
            oldest_seconds: oldest(own.map(|hold| hold.held_at), now),
        }
    }
}

/// Seconds since the oldest stamp; 0 for none, and for a stamp ahead of the
/// clock (a skew must not read as a negative age).
fn oldest(stamps: impl Iterator<Item = DateTime<Utc>>, now: DateTime<Utc>) -> f64 {
    stamps
        .map(|stamp| (now - stamp).num_milliseconds().max(0) as f64 / 1000.0)
        .fold(0.0, f64::max)
}

impl Snapshot {
    pub fn ages(&self, now: DateTime<Utc>) -> Ages {
        let jobs = |state: OpenState| self.jobs.iter().filter(move |job| job.state == state);
        Ages {
            outbox_oldest_seconds: oldest(self.outbox_oldest.into_iter(), now),
            fence_overdue_seconds: oldest(
                jobs(OpenState::Scheduled).map(|job| job.purge_after),
                now,
            ),
            fence_ack_missing_seconds: oldest(
                jobs(OpenState::Fenced)
                    .filter(|job| job.fence_acked_at.is_none())
                    .filter_map(|job| job.fenced_at),
                now,
            ),
            acked_unfinished_seconds: oldest(
                self.jobs.iter().filter_map(|job| job.fence_acked_at),
                now,
            ),
            pause_oldest_seconds: oldest(self.pauses.iter().copied(), now),
            project_org: HoldAges::of(&self.holds, HoldScope::ProjectOrg, now),
            user_key: HoldAges::of(&self.holds, HoldScope::UserKey, now),
        }
    }
}

/// The four reads of a cycle. A failure leaves the gauges as they were: the
/// database alerts speak for an unreachable control plane.
pub async fn read(pool: &sqlx::PgPool) -> Result<Snapshot, RunnerDbError> {
    let outbox = sqlx::query!("/*cp:observe_outbox_oldest*/ SELECT created_at FROM public.registry_copy_outbox WHERE id IS NOT NULL ORDER BY id LIMIT 1").fetch_optional(pool).await.map_err(RunnerDbError::Database)?;
    let jobs = sqlx::query!("/*cp:observe_open_jobs*/ SELECT state,purge_after,fenced_at,fence_acked_at FROM public.deletion_job WHERE state IN ('deleting.scheduled','deleting.fenced','deleting.purging','deleting.verifying')").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    let pauses =
        sqlx::query!("/*cp:observe_pauses*/ SELECT paused_at FROM public.maintenance_pause WHERE paused_at IS NOT NULL")
            .fetch_all(pool)
            .await
            .map_err(RunnerDbError::Database)?;
    let holds = sqlx::query!("/*cp:observe_holds*/ SELECT kind,held_at FROM public.registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(Snapshot {
        outbox_oldest: outbox.map(|row| row.created_at),
        jobs: jobs
            .into_iter()
            .map(|row| {
                Ok(JobStamps {
                    state: open_state(&row.state)?,
                    purge_after: row.purge_after,
                    fenced_at: row.fenced_at,
                    fence_acked_at: row.fence_acked_at,
                })
            })
            .collect::<Result<_, RunnerDbError>>()?,
        pauses: pauses.into_iter().map(|row| row.paused_at).collect(),
        holds: holds
            .into_iter()
            .map(|row| {
                Ok(HoldStamp {
                    scope: hold_scope(&row.kind)?,
                    held_at: row.held_at,
                })
            })
            .collect::<Result<_, RunnerDbError>>()?,
    })
}

fn open_state(state: &str) -> Result<OpenState, RunnerDbError> {
    match state {
        "deleting.scheduled" => Ok(OpenState::Scheduled),
        "deleting.fenced" => Ok(OpenState::Fenced),
        "deleting.purging" => Ok(OpenState::Purging),
        "deleting.verifying" => Ok(OpenState::Verifying),
        _ => Err(RunnerDbError::UnknownValue),
    }
}

fn hold_scope(kind: &str) -> Result<HoldScope, RunnerDbError> {
    match kind {
        "project" | "organization" => Ok(HoldScope::ProjectOrg),
        "user" | "property_key" => Ok(HoldScope::UserKey),
        _ => Err(RunnerDbError::UnknownValue),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap()
    }

    fn ago(seconds: i64) -> DateTime<Utc> {
        now() - Duration::seconds(seconds)
    }

    fn job(state: OpenState) -> JobStamps {
        JobStamps {
            state,
            purge_after: ago(0),
            fenced_at: None,
            fence_acked_at: None,
        }
    }

    #[test]
    fn nothing_open_reads_zero() {
        let ages = Snapshot::default().ages(now());
        assert_eq!(ages.outbox_oldest_seconds, 0.0);
        assert_eq!(ages.fence_overdue_seconds, 0.0);
        assert_eq!(ages.fence_ack_missing_seconds, 0.0);
        assert_eq!(ages.acked_unfinished_seconds, 0.0);
        assert_eq!(ages.pause_oldest_seconds, 0.0);
        assert_eq!(ages.project_org, HoldAges::default());
        assert_eq!(ages.user_key, HoldAges::default());
    }

    #[test]
    fn fence_overdue_is_the_oldest_scheduled_job_only() {
        let snapshot = Snapshot {
            jobs: vec![
                JobStamps {
                    purge_after: ago(4000),
                    ..job(OpenState::Scheduled)
                },
                JobStamps {
                    purge_after: ago(9000),
                    ..job(OpenState::Scheduled)
                },
                JobStamps {
                    purge_after: ago(99_000),
                    ..job(OpenState::Purging)
                },
                JobStamps {
                    purge_after: ago(-600),
                    ..job(OpenState::Scheduled)
                },
            ],
            ..Snapshot::default()
        };
        assert_eq!(snapshot.ages(now()).fence_overdue_seconds, 9000.0);
    }

    #[test]
    fn fence_ack_missing_counts_fenced_jobs_without_an_ack() {
        let snapshot = Snapshot {
            jobs: vec![
                JobStamps {
                    fenced_at: Some(ago(3700)),
                    ..job(OpenState::Fenced)
                },
                JobStamps {
                    fenced_at: Some(ago(50_000)),
                    fence_acked_at: Some(ago(40_000)),
                    ..job(OpenState::Fenced)
                },
                JobStamps {
                    fenced_at: Some(ago(90_000)),
                    ..job(OpenState::Purging)
                },
            ],
            ..Snapshot::default()
        };
        assert_eq!(snapshot.ages(now()).fence_ack_missing_seconds, 3700.0);
    }

    #[test]
    fn acked_unfinished_is_the_oldest_ack_of_any_open_job() {
        let acked = |state, seconds| JobStamps {
            fence_acked_at: Some(ago(seconds)),
            ..job(state)
        };
        let snapshot = Snapshot {
            jobs: vec![
                acked(OpenState::Fenced, 100),
                acked(OpenState::Purging, 72_001),
                acked(OpenState::Verifying, 80_000),
                job(OpenState::Scheduled),
            ],
            ..Snapshot::default()
        };
        assert_eq!(snapshot.ages(now()).acked_unfinished_seconds, 80_000.0);
    }

    #[test]
    fn outbox_and_pause_ages_take_the_oldest_stamp() {
        let snapshot = Snapshot {
            outbox_oldest: Some(ago(301)),
            pauses: vec![ago(30), ago(21_601), ago(5)],
            ..Snapshot::default()
        };
        let ages = snapshot.ages(now());
        assert_eq!(ages.outbox_oldest_seconds, 301.0);
        assert_eq!(ages.pause_oldest_seconds, 21_601.0);
    }

    #[test]
    fn holds_split_by_scope_and_a_future_stamp_is_not_negative() {
        let hold = |scope, seconds| HoldStamp {
            scope,
            held_at: ago(seconds),
        };
        let snapshot = Snapshot {
            holds: vec![
                hold(HoldScope::ProjectOrg, 10),
                hold(HoldScope::ProjectOrg, 20),
                hold(HoldScope::UserKey, 90_000),
                hold(HoldScope::UserKey, -5),
            ],
            ..Snapshot::default()
        };
        let ages = snapshot.ages(now());
        assert_eq!(ages.project_org.unconfirmed, 2);
        assert_eq!(ages.project_org.oldest_seconds, 20.0);
        assert_eq!(ages.user_key.unconfirmed, 2);
        assert_eq!(ages.user_key.oldest_seconds, 90_000.0);
    }

    #[test]
    fn kinds_map_to_the_two_scopes_and_unknown_values_are_refused() {
        assert_eq!(hold_scope("project").unwrap(), HoldScope::ProjectOrg);
        assert_eq!(hold_scope("organization").unwrap(), HoldScope::ProjectOrg);
        assert_eq!(hold_scope("user").unwrap(), HoldScope::UserKey);
        assert_eq!(hold_scope("property_key").unwrap(), HoldScope::UserKey);
        assert!(hold_scope("x").is_err());
        assert_eq!(open_state("deleting.fenced").unwrap(), OpenState::Fenced);
        assert!(open_state("deleted").is_err());
        assert_eq!(HoldScope::UserKey.label(), "user_key");
    }
}
