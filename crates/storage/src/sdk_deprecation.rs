//! SDK deprecation letters (operations «Версии SDK», data-model
//! `sdk_version_seen`; 4-08 S15): owners and admins of organizations whose
//! projects sent a version in the last 30 days hear about its end of support
//! six months, 90, 30 and 7 days ahead. One task in every API process under
//! `cp_api`, hourly, under a session advisory lock, like the quota letters.
//!
//! A `public_browser` version counts only after 24 distinct hours, since any
//! holder of a public id can report one; a `trusted_server` version counts
//! as seen. No letter goes while the version flush is older than 24 h.
//!
//! Each stage is owed for one day from its start. Within that day a second
//! letter is held back by the organization's `sdk.deprecation` outbox rows
//! of the last 24 h: an outbox row outlives its creation by at least 48 h
//! (deleted only 48 h after its terminal state), so it is still there for
//! every later pass of the same day. No new table is needed for that.
use crate::auth::{AuthError, transaction::Tx};
use crate::mail::SdkEndOfSupport;
use crate::quota_notices::{active, bounded};
use crate::tenancy::TenancyError;
use crate::tenancy::letters::{self, Letter};
use chrono::{DateTime, Duration, Utc};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::SessionKeys;
use sqlx::Connection;
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

/// The task's session lock, next to the other API tasks' negative keys.
pub const TASK_LOCK: i64 = -0x2350_0000_0000_0007;
/// Days before `support_ends_at` on which a letter is owed: the
/// announcement no later than six months ahead, then the reminders.
const STAGE_DAYS: [i64; 4] = [180, 90, 30, 7];
/// How long a stage stays owed; never longer than the 48 h an outbox row
/// is kept after its terminal state, or a repeat would go unseen.
const STAGE_HOURS: i64 = 24;
const _: () = assert!(
    STAGE_HOURS <= 48,
    "an outbox row is kept 48 h after it ends"
);

/// What one pass did, for the job's log line and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DeprecationRun {
    /// Another instance held the task lock: this one did nothing.
    pub skipped: bool,
    /// The version flush is older than 24 h: nothing was sent.
    pub stale: bool,
    /// Organizations whose owners and admins got a letter this pass.
    pub organizations: u64,
    /// Organizations whose transaction failed and rolled back this pass.
    pub failed: u64,
}

#[derive(Clone)]
pub struct PgSdkDeprecation {
    pool: sqlx::PgPool,
    keys: Arc<SessionKeys>,
}
impl std::fmt::Debug for PgSdkDeprecation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSdkDeprecation").finish_non_exhaustive()
    }
}

/// A released version whose support ends within six months.
struct EndingRelease {
    sdk: String,
    major: i16,
    minor: i16,
    patch: i16,
    support_ends_at: DateTime<Utc>,
}

impl PgSdkDeprecation {
    pub fn new(settings: &PostgresSettings, keys: Arc<SessionKeys>) -> Result<Self, AuthError> {
        if settings.user != "cp_api" {
            return Err(AuthError::InvalidInput);
        }
        // One session: it holds the lock and runs every transaction of a pass.
        let mut dedicated = settings.clone();
        dedicated.max_connections = 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
            keys,
        })
    }

    pub async fn run(&self) -> Result<DeprecationRun, TenancyError> {
        // Detached: the session lock closes with the connection on any return.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(TenancyError::db)?
            .detach();
        let acquired = sqlx::query!(
            "/*cp:sdk_deprecation_task_lock*/ SELECT pg_try_advisory_lock($1) AS acquired",
            TASK_LOCK
        )
        .fetch_one(&mut connection)
        .await
        .map_err(TenancyError::db)?
        .acquired
        .unwrap_or(false);
        if !acquired {
            return Ok(DeprecationRun {
                skipped: true,
                ..DeprecationRun::default()
            });
        }
        let mut read = connection.begin().await.map_err(TenancyError::db)?;
        bounded(&mut read).await?;
        let Some(owed) = owed_organizations(&mut read)
            .await
            .map_err(TenancyError::db)?
        else {
            return Ok(DeprecationRun {
                stale: true,
                ..DeprecationRun::default()
            });
        };
        read.commit().await.map_err(TenancyError::db)?;
        let mut run = DeprecationRun::default();
        for organization in owed {
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = self.deliver(&mut tx, organization).await;
            match settle(tx, done).await {
                Some(true) => run.organizations += 1,
                Some(false) => {}
                None => run.failed += 1,
            }
        }
        Ok(run)
    }

    /// `true` when this pass queued the organization's letters.
    async fn deliver(&self, tx: &mut Tx<'_>, organization: Uuid) -> Result<bool, TenancyError> {
        if !active(tx, organization).await? {
            return Ok(false);
        }
        let recent=sqlx::query!("/*cp:sdk_deprecation_recent_letter*/ SELECT id FROM public.notification_outbox WHERE organization_id=$1 AND kind='sdk.deprecation' AND created_at>now()-interval '24 hours' LIMIT 1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
        if recent.is_some() {
            return Ok(false);
        }
        letters::queue_to_managers(tx, &self.keys, Letter::SdkDeprecation, organization).await?;
        Ok(true)
    }
}

/// Commits a delivered organization; a failure rolls it back alone and is
/// retried next pass while its stage is still owed. None is a failure.
async fn settle(tx: Tx<'_>, done: Result<bool, TenancyError>) -> Option<bool> {
    let done = done.ok()?;
    match tx.commit().await {
        Ok(()) => Some(done),
        Err(error) => {
            TenancyError::db(error);
            None
        }
    }
}

/// Active organizations owed a letter now, or None while the flush is stale.
async fn owed_organizations(tx: &mut Tx<'_>) -> Result<Option<BTreeSet<Uuid>>, sqlx::Error> {
    let fresh=sqlx::query!("/*cp:sdk_deprecation_flush_fresh*/ SELECT instance_id FROM public.sdk_seen_flush WHERE flushed_at>now()-interval '24 hours' LIMIT 1").fetch_optional(&mut **tx).await?;
    if fresh.is_none() {
        return Ok(None);
    }
    let (releases, now) = ending_releases(tx).await?;
    let mut projects = Vec::new();
    for release in releases
        .iter()
        .filter(|release| stage_owed(release.support_ends_at, now))
    {
        let seen=sqlx::query!("/*cp:sdk_deprecation_release_projects*/ SELECT project_id FROM public.sdk_version_seen WHERE sdk_name=$1 AND major=$2 AND minor=$3 AND patch=$4 AND last_seen_at>now()-interval '30 days' AND (source_class='trusted_server' OR hours_seen>=24)",release.sdk,release.major,release.minor,release.patch).fetch_all(&mut **tx).await?;
        projects.extend(seen.into_iter().map(|row| row.project_id));
    }
    if projects.is_empty() {
        return Ok(Some(BTreeSet::new()));
    }
    let organizations=sqlx::query!("/*cp:sdk_deprecation_project_organizations*/ SELECT organization_id FROM public.project WHERE id=ANY($1) AND lifecycle_state='active'",&projects).fetch_all(&mut **tx).await?;
    Ok(Some(
        organizations
            .into_iter()
            .map(|row| row.organization_id)
            .collect(),
    ))
}

/// The versions the organization's active projects still send whose support
/// ends within six months, earliest end first: the letter's list.
pub(crate) async fn versions_in_use(
    tx: &mut Tx<'_>,
    organization: Option<Uuid>,
) -> Result<Vec<SdkEndOfSupport>, sqlx::Error> {
    let Some(organization) = organization else {
        return Ok(Vec::new());
    };
    let projects: Vec<Uuid>=sqlx::query!("/*cp:sdk_deprecation_organization_projects*/ SELECT id FROM public.project WHERE organization_id=$1 AND lifecycle_state='active'",organization).fetch_all(&mut **tx).await?.into_iter().map(|row| row.id).collect();
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let seen=sqlx::query!("/*cp:sdk_deprecation_projects_versions*/ SELECT sdk_name,major,minor,patch FROM public.sdk_version_seen WHERE project_id=ANY($1) AND last_seen_at>now()-interval '30 days' AND (source_class='trusted_server' OR hours_seen>=24)",&projects).fetch_all(&mut **tx).await?;
    let seen: BTreeSet<(String, i16, i16, i16)> = seen
        .into_iter()
        .map(|row| (row.sdk_name, row.major, row.minor, row.patch))
        .collect();
    let (releases, _) = ending_releases(tx).await?;
    let mut versions: Vec<SdkEndOfSupport> = releases
        .into_iter()
        .filter(|r| seen.contains(&(r.sdk.clone(), r.major, r.minor, r.patch)))
        .map(|r| SdkEndOfSupport {
            version: format!("{}.{}.{}", r.major, r.minor, r.patch),
            sdk: r.sdk,
            support_ends_at: r.support_ends_at,
        })
        .collect();
    versions.sort_by(|a, b| {
        (a.support_ends_at, &a.sdk, &a.version).cmp(&(b.support_ends_at, &b.sdk, &b.version))
    });
    Ok(versions)
}

/// Released versions whose support ends within six months, and the
/// database's clock: stages are judged on server time, like `created_at`.
async fn ending_releases(
    tx: &mut Tx<'_>,
) -> Result<(Vec<EndingRelease>, DateTime<Utc>), sqlx::Error> {
    let rows=sqlx::query!("/*cp:sdk_deprecation_ending_releases*/ SELECT sdk_name,major,minor,patch,support_ends_at,now() AS server_now FROM public.sdk_release WHERE support_ends_at>now() AND support_ends_at<=now()+interval '180 days'").fetch_all(&mut **tx).await?;
    let mut now = None;
    let mut releases = Vec::with_capacity(rows.len());
    for row in rows {
        now = now.or(row.server_now);
        if let Some(support_ends_at) = row.support_ends_at {
            releases.push(EndingRelease {
                sdk: row.sdk_name,
                major: row.major,
                minor: row.minor,
                patch: row.patch,
                support_ends_at,
            });
        }
    }
    Ok((releases, now.unwrap_or_else(Utc::now)))
}

/// A stage starts `STAGE_DAYS` before the end and stays owed for a day.
fn stage_owed(support_ends_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    STAGE_DAYS.iter().any(|days| {
        let start = support_ends_at - Duration::days(*days);
        start <= now && now < start + Duration::hours(STAGE_HOURS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stage_is_owed_for_one_day_from_its_start() {
        let end = DateTime::parse_from_rfc3339("2027-07-01T00:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        for days in STAGE_DAYS {
            let start = end - Duration::days(days);
            assert!(stage_owed(end, start), "{days}");
            assert!(stage_owed(end, start + Duration::hours(23)), "{days}");
            assert!(!stage_owed(end, start + Duration::hours(24)), "{days}");
            assert!(!stage_owed(end, start - Duration::seconds(1)), "{days}");
        }
        assert!(!stage_owed(end, end - Duration::days(60)));
        assert!(!stage_owed(end, end - Duration::days(181)));
    }
}
