//! Quota and anomaly letters (ADR-0004 п. 11, 2-35): one task in every API
//! process, every five minutes, under a session advisory lock, so of several
//! API instances one passes at a time. Each threshold is written once per
//! window: the `quota_notice` row and its outbox rows commit together, and its
//! primary key refuses a second row even without the lock. Staging stops are
//! a banner from `quota_state.stop_state`; they never reach this task.
use crate::auth::{AuthError, transaction::Tx};
use crate::tenancy::TenancyError;
use crate::tenancy::letters::{self, Letter};
use chrono::{DateTime, Utc};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::SessionKeys;
use metrilark_metering::{
    ClosedWindow, DueNotice, NoticeLetter, NoticeThreshold, NoticeWindow, SentNotice, due_notices,
    upgrade_suggest_window,
};
use sqlx::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use uuid::Uuid;

/// The task's session lock. Mail leases use the first eight bytes of uuidv7
/// ids, which stay positive for millennia; a negative key never meets them.
pub const TASK_LOCK: i64 = -0x2350_0000_0000_0001;
/// Unnotified anomaly rows one pass reads; the rest wait for the next pass.
const ANOMALY_BATCH: i64 = 500;

/// What one pass did, for the job's log line and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NoticeRun {
    /// Another instance held the task lock: this one did nothing.
    pub skipped: bool,
    pub notices: u64,
    pub repeats: u64,
    pub anomalies_marked: u64,
    pub anomaly_letters: u64,
    /// `upgrade_suggest` rows written, each with its letters (3-11).
    pub upgrade_suggestions: u64,
    /// Organizations whose transaction failed and rolled back this pass.
    pub failed: u64,
}

#[derive(Clone)]
pub struct PgQuotaNotices {
    pool: sqlx::PgPool,
    keys: Arc<SessionKeys>,
    /// The anomaly queue is walked by project across passes, so rows a pass
    /// leaves unmarked (no window yet, a failed organization) never hold the
    /// head of the queue. Nil starts over; a short batch wraps to nil.
    anomaly_after: Arc<Mutex<Uuid>>,
}
impl std::fmt::Debug for PgQuotaNotices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgQuotaNotices").finish_non_exhaustive()
    }
}

/// The current window of an organization from `organization_plan_view`.
#[derive(Debug, Clone, Copy)]
struct PlanWindow {
    start: DateTime<Utc>,
    trial: bool,
    /// None for `internal`: no included volume, no threshold letters.
    included_events: Option<i64>,
    window_credit: i64,
}

impl PgQuotaNotices {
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
            anomaly_after: Arc::new(Mutex::new(Uuid::nil())),
        })
    }

    pub async fn run(&self) -> Result<NoticeRun, TenancyError> {
        // Detached: the connection closes on every return, error or task
        // cancellation, and the session lock goes with it, never back to a pool.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(TenancyError::db)?
            .detach();
        let acquired = sqlx::query!(
            "/*cp:quota_notice_task_lock*/ SELECT pg_try_advisory_lock($1) AS acquired",
            TASK_LOCK
        )
        .fetch_one(&mut connection)
        .await
        .map_err(TenancyError::db)?
        .acquired
        .unwrap_or(false);
        if !acquired {
            return Ok(NoticeRun {
                skipped: true,
                ..NoticeRun::default()
            });
        }
        // One read transaction, then one transaction per organization.
        let mut read = connection.begin().await.map_err(TenancyError::db)?;
        bounded(&mut read).await?;
        let windows = plan_windows(&mut read).await?;
        let owed = owed_notices(&mut read, &windows).await?;
        let after = *self
            .anomaly_after
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (anomalies, next) = unnotified_anomalies(&mut read, after).await?;
        read.commit().await.map_err(TenancyError::db)?;
        *self
            .anomaly_after
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = next;
        // A failed organization rolls back alone (its cause is already
        // logged) and is retried next pass; it never blocks the others.
        let mut run = NoticeRun::default();
        for (organization, window_start, due) in owed {
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = self
                .deliver(&mut tx, organization, window_start, &due)
                .await;
            run = run.merged(settle(tx, done).await);
        }
        for (organization, rows) in anomalies {
            let window = windows.get(&organization).map(|w| w.start);
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = self
                .notify_anomalies(&mut tx, organization, window, &rows)
                .await;
            run = run.merged(settle(tx, done).await);
        }
        // Upgrade suggestions come last, read in their own transaction: a
        // slow or failing read skips only them for this pass, never the
        // threshold and anomaly letters above.
        let upgrades = match connection.begin().await {
            Ok(read) => read_upgrades(read).await,
            Err(error) => Err(TenancyError::db(error)),
        }
        .unwrap_or_else(upgrades_skipped);
        for (organization, window_start) in upgrades {
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = self
                .suggest_upgrade(&mut tx, organization, window_start)
                .await;
            run = run.merged(settle(tx, done).await);
        }
        Ok(run)
    }

    /// One transaction per organization: the lifecycle lock keeps a deletion
    /// that cancels the organization's letters from interleaving with them.
    async fn deliver(
        &self,
        tx: &mut Tx<'_>,
        organization: Uuid,
        window_start: DateTime<Utc>,
        due: &[DueNotice],
    ) -> Result<NoticeRun, TenancyError> {
        if !active(tx, organization).await? {
            return Ok(NoticeRun::default());
        }
        let mut run = NoticeRun::default();
        for notice in due {
            match *notice {
                DueNotice::First {
                    threshold,
                    letter,
                    repeats,
                } => {
                    let inserted=sqlx::query!("/*cp:quota_notice_insert*/ INSERT INTO public.quota_notice (organization_id,window_start,threshold,repeat_after) VALUES ($1,$2,$3,CASE WHEN $4 THEN now()+interval '24 hours' END) ON CONFLICT (organization_id,window_start,threshold) DO NOTHING RETURNING threshold",organization,window_start,threshold.as_str(),repeats).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
                    if inserted.is_some() {
                        let letter = stored_letter(letter);
                        letters::queue_to_managers(tx, &self.keys, letter, organization).await?;
                        run.notices += 1;
                    }
                }
                DueNotice::RepeatStop => {
                    let repeated=sqlx::query!("/*cp:quota_notice_repeat*/ UPDATE public.quota_notice SET repeat_after=NULL WHERE organization_id=$1 AND window_start=$2 AND threshold='stop' AND repeat_after<=now() RETURNING threshold",organization,window_start).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
                    if repeated.is_some() {
                        let letter = Letter::QuotaStopped;
                        letters::queue_to_managers(tx, &self.keys, letter, organization).await?;
                        run.repeats += 1;
                    }
                }
            }
        }
        Ok(run)
    }

    /// One letter per organization and window (`quota_notice` threshold
    /// `anomaly`), naming the project of the earliest hour read, to its owners.
    /// Every read row is marked notified in that transaction; later anomalies
    /// of the window are marked without a letter: the operator alert has them.
    async fn notify_anomalies(
        &self,
        tx: &mut Tx<'_>,
        organization: Uuid,
        window: Option<DateTime<Utc>>,
        anomalies: &[Anomaly],
    ) -> Result<NoticeRun, TenancyError> {
        let mut run = NoticeRun::default();
        let is_active = active(tx, organization).await?;
        // No window, or two current ones while the plan changes: the letter
        // may still be owed, so the rows wait for a later pass unmarked. A
        // deleting organization gets no letter and its rows are marked.
        let window = match window {
            Some(start) if is_active => Some(start),
            Some(_) => None,
            None if is_active => return Ok(run),
            None => None,
        };
        if let (Some(start), Some(first)) = (window, anomalies.iter().min_by_key(|a| a.hour)) {
            let inserted=sqlx::query!("/*cp:quota_notice_anomaly_insert*/ INSERT INTO public.quota_notice (organization_id,window_start,threshold) VALUES ($1,$2,'anomaly') ON CONFLICT (organization_id,window_start,threshold) DO NOTHING RETURNING threshold",organization,start).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
            if inserted.is_some() {
                let letter = Letter::QuotaAnomaly(first.project);
                letters::queue_to_owners(tx, &self.keys, letter, organization).await?;
                run.anomaly_letters += 1;
            }
        }
        for anomaly in anomalies {
            let marked=sqlx::query!("/*cp:quota_anomaly_notified*/ UPDATE public.quota_anomaly SET notified_at=now() WHERE project_id=$1 AND hour_utc=$2 AND kind=$3 AND notified_at IS NULL",anomaly.project,anomaly.hour,anomaly.kind).execute(&mut **tx).await.map_err(TenancyError::db)?.rows_affected();
            run.anomalies_marked += marked;
        }
        Ok(run)
    }

    /// One letter per pair of windows to owners and admins, keyed by the
    /// second window (metering.md, N-26). A deleting organization gets
    /// neither the row nor a letter.
    async fn suggest_upgrade(
        &self,
        tx: &mut Tx<'_>,
        organization: Uuid,
        window_start: DateTime<Utc>,
    ) -> Result<NoticeRun, TenancyError> {
        if !active(tx, organization).await? {
            return Ok(NoticeRun::default());
        }
        let inserted=sqlx::query!("/*cp:quota_notice_upgrade_insert*/ INSERT INTO public.quota_notice (organization_id,window_start,threshold) VALUES ($1,$2,'upgrade_suggest') ON CONFLICT (organization_id,window_start,threshold) DO NOTHING RETURNING threshold",organization,window_start).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
        let mut run = NoticeRun::default();
        if inserted.is_some() {
            letters::queue_to_managers(tx, &self.keys, Letter::QuotaUpgradeSuggest, organization)
                .await?;
            run.upgrade_suggestions += 1;
        }
        Ok(run)
    }
}

impl NoticeRun {
    fn merged(self, other: Self) -> Self {
        Self {
            skipped: self.skipped || other.skipped,
            notices: self.notices + other.notices,
            repeats: self.repeats + other.repeats,
            anomalies_marked: self.anomalies_marked + other.anomalies_marked,
            anomaly_letters: self.anomaly_letters + other.anomaly_letters,
            upgrade_suggestions: self.upgrade_suggestions + other.upgrade_suggestions,
            failed: self.failed + other.failed,
        }
    }
}

/// Every transaction of a pass waits at most 1 s for a row lock and 5 s for a
/// statement, like other paths that lock `organization`: a lifecycle
/// transaction holding the row fails that organization alone instead of
/// stalling the pass, and with it the task lock and every other letter.
pub(crate) async fn bounded(tx: &mut Tx<'_>) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:quota_notice_lock_timeout*/ SET LOCAL lock_timeout = '1s'")
        .execute(&mut **tx)
        .await
        .map_err(TenancyError::db)?;
    sqlx::query!("/*cp:quota_notice_statement_timeout*/ SET LOCAL statement_timeout = '5s'")
        .execute(&mut **tx)
        .await
        .map_err(TenancyError::db)?;
    Ok(())
}

/// Commits a successful organization; a failure drops the transaction,
/// which rolls it back, and counts the organization as failed.
async fn settle(tx: Tx<'_>, done: Result<NoticeRun, TenancyError>) -> NoticeRun {
    let Ok(done) = done else {
        return NoticeRun {
            failed: 1,
            ..NoticeRun::default()
        };
    };
    match tx.commit().await {
        Ok(()) => done,
        Err(error) => {
            TenancyError::db(error);
            NoticeRun {
                failed: 1,
                ..NoticeRun::default()
            }
        }
    }
}

struct Anomaly {
    project: Uuid,
    hour: DateTime<Utc>,
    kind: String,
}

fn stored_letter(letter: NoticeLetter) -> Letter {
    match letter {
        NoticeLetter::Reached80 => Letter::QuotaReached80,
        NoticeLetter::Reached100 => Letter::QuotaReached100,
        NoticeLetter::Stopped => Letter::QuotaStopped,
        NoticeLetter::TrialStopped => Letter::QuotaTrialStopped,
    }
}

/// Locks the organization row like every lifecycle transition does.
pub(crate) async fn active(tx: &mut Tx<'_>, organization: Uuid) -> Result<bool, TenancyError> {
    let row=sqlx::query!("/*cp:quota_notice_org_lock*/ SELECT lifecycle_state FROM public.organization WHERE id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.is_some_and(|r| r.lifecycle_state == "active"))
}

/// Organizations whose current window owes notices, with what it owes.
async fn owed_notices(
    tx: &mut Tx<'_>,
    windows: &HashMap<Uuid, PlanWindow>,
) -> Result<Vec<(Uuid, DateTime<Utc>, Vec<DueNotice>)>, TenancyError> {
    let Some(earliest) = windows.values().map(|w| w.start).min() else {
        return Ok(Vec::new());
    };
    let mirrored = mirrored_windows(tx, earliest).await?;
    let sent = sent_notices(tx, earliest).await?;
    let mut owed = Vec::new();
    for (organization, window) in windows {
        let Some(included_events) = window.included_events else {
            continue;
        };
        let Some(&(billable, stopped)) = mirrored.get(&(*organization, window.start)) else {
            continue;
        };
        let notice = NoticeWindow {
            trial: window.trial,
            included_events,
            window_credit: window.window_credit,
            billable,
            stopped,
        };
        let rows = sent
            .get(&(*organization, window.start))
            .map_or(&[][..], Vec::as_slice);
        let due = due_notices(notice, rows);
        if !due.is_empty() {
            owed.push((*organization, window.start, due));
        }
    }
    owed.sort_by_key(|(organization, _, _)| *organization);
    Ok(owed)
}

/// Unnotified anomaly rows after the project cursor, grouped by organization,
/// with the cursor for the next pass: the last project of a full batch, nil
/// after a short one.
async fn unnotified_anomalies(
    tx: &mut Tx<'_>,
    after: Uuid,
) -> Result<(BTreeMap<Uuid, Vec<Anomaly>>, Uuid), TenancyError> {
    let rows=sqlx::query!("/*cp:quota_anomaly_unnotified*/ SELECT project_id,hour_utc,kind FROM public.quota_anomaly WHERE notified_at IS NULL AND project_id>$2 ORDER BY project_id,hour_utc,kind LIMIT $1",ANOMALY_BATCH,after).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let full = i64::try_from(rows.len()).is_ok_and(|read| read >= ANOMALY_BATCH);
    let next = rows
        .last()
        .filter(|_| full)
        .map_or(Uuid::nil(), |row| row.project_id);
    let mut projects: Vec<Uuid> = rows.iter().map(|row| row.project_id).collect();
    projects.dedup();
    let owners: HashMap<Uuid, Uuid> = sqlx::query!("/*cp:quota_anomaly_project_orgs*/ SELECT id,organization_id FROM public.project WHERE id=ANY($1)",&projects).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|row| (row.id, row.organization_id)).collect();
    let mut groups: BTreeMap<Uuid, Vec<Anomaly>> = BTreeMap::new();
    for row in rows {
        let Some(organization) = owners.get(&row.project_id) else {
            continue;
        };
        groups.entry(*organization).or_default().push(Anomaly {
            project: row.project_id,
            hour: row.hour_utc,
            kind: row.kind,
        });
    }
    Ok((groups, next))
}

async fn read_upgrades(mut read: Tx<'_>) -> Result<Vec<(Uuid, DateTime<Utc>)>, TenancyError> {
    bounded(&mut read).await?;
    let owed = owed_upgrade_suggestions(&mut read).await?;
    read.commit().await.map_err(TenancyError::db)?;
    Ok(owed)
}

/// The database cause is already logged by `TenancyError::db`; this marks
/// the pass as having skipped the suggestions, which come back next pass.
fn upgrades_skipped(_: TenancyError) -> Vec<(Uuid, DateTime<Utc>)> {
    tracing::warn!(
        target: "metrilark_storage::quota",
        code = "quota_upgrade_read_failed",
        "quota upgrade suggestion read failed; skipped this pass"
    );
    Vec::new()
}

/// Organizations owed the `upgrade_suggest` letter, with the second window
/// of the pair. Only snapshots and notices inside the `quota_notice`
/// retention (`QUOTA_WINDOW_DAYS`, nightly janitor) are read: once the
/// janitor drops a pair's row, the pair is out of reach too, so it is never
/// owed twice. An organization already on another plan than the pair's
/// (an upgrade, or a late ledger) is not offered one.
async fn owed_upgrade_suggestions(
    tx: &mut Tx<'_>,
) -> Result<Vec<(Uuid, DateTime<Utc>)>, TenancyError> {
    let rows=sqlx::query!("/*cp:quota_notice_window_closes*/ SELECT organization_id,window_start,window_end,plan_id,over_100 FROM public.quota_window_close WHERE window_end>now()-interval '62 days'").fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let sent: HashSet<(Uuid, DateTime<Utc>)>=sqlx::query!("/*cp:quota_notice_upgrade_sent*/ SELECT organization_id,window_start FROM public.quota_notice WHERE threshold='upgrade_suggest' AND window_start>now()-interval '62 days'").fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|row| (row.organization_id, row.window_start)).collect();
    let mut closed: BTreeMap<Uuid, Vec<ClosedWindow>> = BTreeMap::new();
    for row in rows {
        closed
            .entry(row.organization_id)
            .or_default()
            .push(ClosedWindow {
                window_start: row.window_start,
                window_end: row.window_end,
                plan_id: row.plan_id,
                over_100: row.over_100,
            });
    }
    let pairs: Vec<(Uuid, ClosedWindow)> = closed
        .into_iter()
        .filter_map(|(organization, windows)| {
            upgrade_suggest_window(&windows).map(|second| (organization, second.clone()))
        })
        .filter(|(organization, second)| !sent.contains(&(*organization, second.window_start)))
        .collect();
    let organizations: Vec<Uuid> = pairs
        .iter()
        .map(|(organization, _)| *organization)
        .collect();
    let plans = current_plans(tx, &organizations).await?;
    Ok(pairs
        .into_iter()
        .filter(|(organization, second)| plans.get(organization) == Some(&second.plan_id))
        .map(|(organization, second)| (organization, second.window_start))
        .collect())
}

/// The tariff version in effect now, as the view selects it: the newest
/// `(effective_from, version)` already effective.
async fn current_plans(
    tx: &mut Tx<'_>,
    organizations: &[Uuid],
) -> Result<HashMap<Uuid, String>, TenancyError> {
    if organizations.is_empty() {
        return Ok(HashMap::new());
    }
    let rows=sqlx::query!("/*cp:quota_notice_current_plans*/ SELECT organization_id,plan_id,effective_from,version FROM public.plan_version WHERE organization_id=ANY($1) AND effective_from<=now()",organizations).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let mut newest: HashMap<Uuid, (DateTime<Utc>, i32, String)> = HashMap::new();
    for row in rows {
        let candidate = (row.effective_from, row.version, row.plan_id);
        newest
            .entry(row.organization_id)
            .and_modify(|seen| {
                if (candidate.0, candidate.1) > (seen.0, seen.1) {
                    *seen = candidate.clone();
                }
            })
            .or_insert(candidate);
    }
    Ok(newest
        .into_iter()
        .map(|(organization, (_, _, plan))| (organization, plan))
        .collect())
}

/// The current window of every entitled organization. An organization with
/// two different current rows is left out: its plan is being changed.
async fn plan_windows(tx: &mut Tx<'_>) -> Result<HashMap<Uuid, PlanWindow>, TenancyError> {
    let rows=sqlx::query!("/*cp:quota_notice_windows*/ SELECT organization_id,plan_kind,included_events,window_start,window_credit FROM public.organization_plan_view WHERE window_start IS NOT NULL").fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let mut windows: HashMap<Uuid, Option<PlanWindow>> = HashMap::new();
    for row in rows {
        let (Some(organization), Some(start)) = (row.organization_id, row.window_start) else {
            continue;
        };
        let kind = row.plan_kind.unwrap_or_default();
        let window = PlanWindow {
            start,
            trial: kind == "trial",
            included_events: row
                .included_events
                .filter(|events| *events > 0 && kind != "internal"),
            window_credit: row.window_credit.unwrap_or(0).max(0),
        };
        windows
            .entry(organization)
            .and_modify(|seen| {
                if seen.is_some_and(|seen| seen.start != window.start) {
                    *seen = None;
                }
            })
            .or_insert(Some(window));
    }
    Ok(windows
        .into_iter()
        .filter_map(|(organization, window)| window.map(|w| (organization, w)))
        .collect())
}

/// `(organization, window) → (signed billable sum, stopped)` from the mirror.
async fn mirrored_windows(
    tx: &mut Tx<'_>,
    earliest: DateTime<Utc>,
) -> Result<HashMap<(Uuid, DateTime<Utc>), (i128, bool)>, TenancyError> {
    let states=sqlx::query!("/*cp:quota_notice_states*/ SELECT organization_id,window_start,stop_state FROM public.quota_state WHERE window_start>=$1",earliest).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let mut mirrored: HashMap<(Uuid, DateTime<Utc>), (i128, bool)> = states
        .into_iter()
        .map(|row| {
            let stopped = row.stop_state.iter().any(|flag| flag == "stopped");
            ((row.organization_id, row.window_start), (0, stopped))
        })
        .collect();
    let projects=sqlx::query!("/*cp:quota_notice_project_sums*/ SELECT organization_id,window_start,prod_billable FROM public.quota_state_project WHERE window_start>=$1",earliest).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    for row in projects {
        if let Some((sum, _)) = mirrored.get_mut(&(row.organization_id, row.window_start)) {
            *sum += i128::from(row.prod_billable);
        }
    }
    Ok(mirrored)
}

/// The threshold rows already written, with whether a stop repeat is due.
async fn sent_notices(
    tx: &mut Tx<'_>,
    earliest: DateTime<Utc>,
) -> Result<HashMap<(Uuid, DateTime<Utc>), Vec<SentNotice>>, TenancyError> {
    let rows=sqlx::query!("/*cp:quota_notice_sent*/ SELECT organization_id,window_start,threshold,repeat_after,now() AS server_now FROM public.quota_notice WHERE window_start>=$1 AND threshold IN ('80','100','stop')",earliest).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let mut sent: HashMap<(Uuid, DateTime<Utc>), Vec<SentNotice>> = HashMap::new();
    for row in rows {
        let Some(threshold) = NoticeThreshold::parse(&row.threshold) else {
            continue;
        };
        let now = row.server_now.ok_or(TenancyError::Unavailable)?;
        sent.entry((row.organization_id, row.window_start))
            .or_default()
            .push(SentNotice {
                threshold,
                repeat_after_passed: row.repeat_after.map(|at| at <= now),
            });
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    /// The upgrade read reaches exactly as far back as `quota_notice` rows
    /// live, so a pair whose row the janitor dropped is never owed again.
    #[test]
    fn upgrade_read_is_bounded_by_the_quota_notice_retention() {
        let bound = format!(
            "window_end>now()-interval '{} days'",
            crate::janitor::QUOTA_WINDOW_DAYS
        );
        assert!(include_str!("quota_notices.rs").contains(&bound));
    }

    /// The 80/100 % letters of 2-03 decided on the same vectors as the scale
    /// and the oracle (ADR-0004 п. 11): a window that has sent nothing yet.
    #[test]
    fn quota_letters_follow_shared_threshold_vectors() {
        use metrilark_metering::{DueNotice, NoticeWindow, due_notices};
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/contracts/fixtures/vectors/quota_thresholds.json"
        ))
        .expect("vectors");
        let vectors = vectors["vectors"].as_array().expect("vector list");
        assert!(!vectors.is_empty());
        for vector in vectors {
            let (id, input) = (&vector["id"], &vector["input"]);
            let number = |field: &str| input[field].as_i64().expect(field);
            let window = NoticeWindow {
                trial: input["plan_kind"] == "trial",
                included_events: number("included_events"),
                window_credit: number("credits"),
                billable: i128::from(number("billable")),
                stopped: false,
            };
            let letters: Vec<&str> = due_notices(window, &[])
                .iter()
                .filter_map(|due| match due {
                    DueNotice::First { threshold, .. } => Some(threshold.as_str()),
                    DueNotice::RepeatStop => None,
                })
                .collect();
            let expected: Vec<&str> = vector["expected"]["letters"]
                .as_array()
                .expect("letters")
                .iter()
                .map(|letter| letter.as_str().expect("letter"))
                .collect();
            assert_eq!(letters, expected, "{id}");
        }
    }
}
