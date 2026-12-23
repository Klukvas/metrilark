//! Restore steps 1, 3a, 5, 5a, 11a and 16 under `cp_failover` (ADR-0008 п. 14,
//! 4-07 S22). Every step writes one `operator_event` row with `details.step`
//! (`restore.run`, or `failover.run` under `metrilark failover`: [`super::audit`]),
//! and a repeat leaves the same state. Steps 6 and 10 (the outbox quarantine
//! and the billing release) live in [`super::quarantine`]; the reads of step
//! 15 (`restore verify`) in [`super::verify`].
//!
//! Step 1 pauses `all`, `reports`, `billing_write` and `billing_timers`.
//! Step 16 releases everything but the two billing rows: those go only with a
//! reconciled provider (step 10 or `restore billing-reconcile`). A restore
//! whose registry copy was never reconciled keeps the deletion runner paused.

use super::audit::{Run, record, serialize, step_event};
use super::{FailoverError, auth, maintenance};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::Acquire;
use sqlx::PgPool;
use uuid::Uuid;

/// The rows step 1 writes, all before any job of the restored base runs.
pub const RESTORE_PAUSES: [&str; 4] = ["all", "reports", "billing_write", "billing_timers"];
/// Released only by a reconciled provider (step 10).
pub const BILLING_PAUSES: [&str; 2] = ["billing_write", "billing_timers"];
/// Released at step 16: the restore's own row and any operator pause of the
/// jobs it stopped.
const OPEN_PAUSES: [&str; 4] = ["all", "reports", "deletion_runner", "retention"];
/// The deletion runner waits for a reconcile of the registry copy.
const DELETION_RUNNER: &str = "deletion_runner";
/// `account_delete_reapply` of a user the restored base never had.
const NO_USER: &str = "P0002";

/// Where the restored base came from (ADR-0008 п. 14 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    Promote,
    Pitr,
}

impl RestoreMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "promote" => Some(Self::Promote),
            "pitr" => Some(Self::Pitr),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Pitr => "pitr",
        }
    }
}

/// Step 5's re-applied deletions and unresolved operator alerts. Alerts
/// refer to organizations, never to the deleted account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reapplied {
    pub reapplied: u64,
    pub missing: u64,
    pub ownerless_organizations: Vec<Uuid>,
}

/// Only the latest attempt can authorize replay. A pending attempt
/// supersedes older successes even if the operator changed copies.
/// Equal timestamps leave the order unknown, so refuse that case.
pub(super) async fn ch_before_replay_done<'c, A>(
    connection: A,
    backup_id: &str,
    since: DateTime<Utc>,
    copy: &serde_json::Value,
) -> Result<bool, FailoverError>
where
    A: Acquire<'c, Database = sqlx::Postgres>,
{
    let rows = before_replay_rows(connection, since).await?;
    Ok(
        super::replay_guard::confirmed_before_replay(&rows, since, copy)
            .is_some_and(|details| matches_replay(details, backup_id, since)),
    )
}

/// The two newest `before_replay` rows of step 12 at or after `since`.
pub(super) async fn before_replay_rows<'c, A>(
    connection: A,
    since: DateTime<Utc>,
) -> Result<Vec<Evidence>, FailoverError>
where
    A: Acquire<'c, Database = sqlx::Postgres>,
{
    let mut connection = connection.acquire().await?;
    let rows = sqlx::query!(
        "/*cp:restore_ch_before_replay_done*/ SELECT at,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'='12' AND details->'result'->>'phase'='before_replay' AND at>=$1 ORDER BY id DESC LIMIT 2",
        since
    )
    .fetch_all(&mut *connection)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Evidence {
            at: row.at,
            details: row.details,
        })
        .collect())
}

pub(super) fn matches_replay(
    details: &serde_json::Value,
    backup_id: &str,
    since: DateTime<Utc>,
) -> bool {
    let result = &details["result"];
    result["complete"].as_bool() == Some(true)
        && result["backup_id"].as_str() == Some(backup_id)
        && result["started_at"]
            .as_str()
            .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            == Some(since)
}

/// Step 1: the pause rows, before any job of the restored base runs.
pub(super) async fn pause_for_restore(
    pool: &PgPool,
    run: Run,
    reason: &str,
) -> Result<Vec<&'static str>, FailoverError> {
    let mut tx = pool.begin().await?;
    serialize(&mut tx).await?;
    let mut paused = Vec::new();
    for job in RESTORE_PAUSES {
        if maintenance::pause_in(&mut tx, job, reason).await? {
            paused.push(job);
        }
    }
    step_event(&mut tx, run, "1", json!({"paused": paused})).await?;
    tx.commit().await?;
    Ok(paused)
}

/// `salt_restore_check` refuses with its own SQLSTATE: a found salt, not a
/// broken database.
pub(super) const SALT_REFUSED: &str = "MLK06";

/// Step 3a: `salt_restore_check()` blocks everything after it. A refusal is
/// recorded too: the operator sees which restore stopped here.
pub(super) async fn salt_check(pool: &PgPool, run: Run) -> Result<(), FailoverError> {
    let checked = salt_restore_check(pool, None).await;
    let passed = checked.is_ok();
    let failed_check = checked.as_ref().err().and_then(salt_refusal);
    record(
        pool,
        run,
        "3a",
        json!({"passed": passed, "failed_check": failed_check}),
    )
    .await?;
    checked
        .map(|_| ())
        .map_err(|error| match sql_state(&error).as_deref() {
            Some(SALT_REFUSED) => FailoverError("salt_check_failed"),
            _ => FailoverError::from(error),
        })
}

/// `salt_restore_check(opened_at)`: `None` at step 3a proves the table
/// empty; `restore verify` passes the moment of step 3a instead.
pub(super) async fn salt_restore_check(
    pool: &PgPool,
    opened_at: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "/*cp:restore_salt_check*/ SELECT public.salt_restore_check($1)",
        opened_at
    )
    .execute(pool)
    .await
    .map(|_| ())
}

/// Step 5, after `auth revoke-all` and `auth expire-tokens`: the account
/// deletions of the registry again, then one restore letter per user.
pub(super) async fn reapply_accounts(
    pool: &PgPool,
    run: Run,
    restored_at: DateTime<Utc>,
) -> Result<Reapplied, FailoverError> {
    let sessions = auth::revoke_all(pool).await?;
    let tokens = auth::expire_tokens(pool).await?;
    let users = sqlx::query!(
        "/*cp:restore_registry_users*/ SELECT DISTINCT user_id FROM public.deletion_registry WHERE kind='user' AND user_id IS NOT NULL ORDER BY user_id"
    )
    .fetch_all(pool)
    .await?;
    let mut outcome = Reapplied::default();
    for user in users.into_iter().filter_map(|row| row.user_id) {
        reapply_one(pool, user, &mut outcome).await?;
    }
    sqlx::query!(
        "/*cp:restore_notify_users*/ SELECT public.restore_notify($1)",
        restored_at
    )
    .execute(pool)
    .await?;
    // Read durable alerts, including a retry after an interrupted step 5.
    let alerts = sqlx::query!(
        "/*cp:restore_owner_alerts*/ SELECT id,action,target_id,details FROM public.operator_event WHERE target_type='organization' AND (action='owner.assign' OR (action='restore.run' AND details->>'alert'='restore_owner_missing'))"
    )
    .fetch_all(pool)
    .await?;
    let events = alerts
        .into_iter()
        .map(|row| {
            let organization = row
                .target_id
                .ok_or(FailoverError("restore_owner_alert_invalid"))?;
            Ok((organization, row.id, row.action, row.details))
        })
        .collect::<Result<Vec<_>, FailoverError>>()?;
    outcome.ownerless_organizations = metrilark_storage::operator::unresolved_owner_alerts(events)
        .into_iter()
        .map(|(org, _)| org)
        .collect();
    outcome.ownerless_organizations.dedup();
    if !outcome.ownerless_organizations.is_empty() {
        tracing::warn!(
            target: "metrilark_cli::restore",
            code = "restore_owner_missing",
            "restore step 5 left organizations awaiting manual owner assignment"
        );
    }
    let details = json!({
        "sessions_revoked": sessions,
        "tokens_expired": tokens.tokens,
        "reapplied": outcome.reapplied,
        "missing": outcome.missing,
        "ownerless_organizations": outcome.ownerless_organizations,
    });
    record(pool, run, "5", details).await?;
    Ok(outcome)
}

async fn reapply_one(
    pool: &PgPool,
    user: Uuid,
    outcome: &mut Reapplied,
) -> Result<(), FailoverError> {
    let applied = sqlx::query!(
        "/*cp:restore_account_reapply*/ SELECT public.account_delete_reapply($1)",
        user
    )
    .execute(pool)
    .await;
    match applied {
        Ok(_) => outcome.reapplied += 1,
        Err(error) => match sql_state(&error).as_deref() {
            Some(NO_USER) => outcome.missing += 1,
            _ => return Err(error.into()),
        },
    }
    Ok(())
}

/// Step 5a: the export keys of the registry, expired and fenced exports.
pub(super) async fn shred_keys(pool: &PgPool, run: Run) -> Result<i64, FailoverError> {
    let shredded = export_keys_shred(pool, false).await?;
    record(pool, run, "5a", json!({"shredded": shredded})).await?;
    Ok(shredded)
}

/// `export_keys_shred(dry_run)`: a dry run only counts the keys it would
/// shred.
pub(super) async fn export_keys_shred<'c, A>(
    connection: A,
    dry_run: bool,
) -> Result<i64, FailoverError>
where
    A: Acquire<'c, Database = sqlx::Postgres>,
{
    let mut connection = connection.acquire().await?;
    let row = sqlx::query!(
        "/*cp:restore_export_keys_shred*/ SELECT public.export_keys_shred($1) AS shredded",
        dry_run
    )
    .fetch_one(&mut *connection)
    .await?;
    row.shredded
        .ok_or(FailoverError("export_keys_shred_no_result"))
}

/// Whether `registry reconcile` ran since the restore began.
async fn reconciled_since(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<bool, FailoverError> {
    let row = sqlx::query!(
        "/*cp:restore_reconcile_seen*/ SELECT id FROM public.operator_event WHERE action='registry.reconcile' AND at>=$1 LIMIT 1",
        since
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

/// Step 11a: the cabinet opens without reports. A PITR restore whose copy
/// was never reconciled stays closed: PITR rolls back more than a promote,
/// and only the copy brings the deletions back (ADR-0008 п. 7).
pub(super) async fn open_cabinet(
    pool: &PgPool,
    run: Run,
    mode: RestoreMode,
    since: DateTime<Utc>,
) -> Result<(), FailoverError> {
    let mut tx = pool.begin().await?;
    let reconciled = reconciled_since(&mut tx, since).await?;
    tx.commit().await?;
    let details = json!({"mode": mode.as_str(), "registry_reconciled": reconciled});
    if mode == RestoreMode::Pitr && !reconciled {
        record(
            pool,
            run,
            "11a",
            json!({"refused": "registry_reconcile_missing", "detail": details}),
        )
        .await?;
        return Err(FailoverError("registry_reconcile_missing"));
    }
    record(pool, run, "11a", details).await
}

/// One `restore.run` or `failover.run` row of this restore, as [`latest`]
/// reads it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Evidence {
    pub(super) at: DateTime<Utc>,
    pub(super) details: serde_json::Value,
}

/// The newest row and the one written just before it, by id.
async fn latest_pair(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<(Evidence, Option<Evidence>), FailoverError> {
    let rows = sqlx::query!(
        "/*cp:restore_release_evidence*/ SELECT at,details FROM public.operator_event WHERE action IN ('restore.run','failover.run') AND at>=$1 ORDER BY id DESC LIMIT 2",
        since
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut rows = rows.into_iter().map(|row| Evidence {
        at: row.at,
        details: row.details,
    });
    let last = rows.next().ok_or(FailoverError("restore_incomplete"))?;
    let previous = rows.next();
    if previous.as_ref().is_some_and(|other| other.at == last.at) {
        return Err(FailoverError("restore_incomplete"));
    }
    Ok((last, previous))
}

/// Operator events use the database uuidv7 default at INSERT. The at
/// column alone would sort by transaction start, before waiting for a lock.
pub(super) async fn latest(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<serde_json::Value, FailoverError> {
    latest_pair(tx, since).await.map(|(last, _)| last.details)
}

pub(super) async fn require_verified(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<(), FailoverError> {
    let (last, previous) = latest_pair(tx, since).await?;
    if verified_release(&last, previous.as_ref(), since) {
        Box::pin(super::transition::confirm_release(tx, since, &last.details)).await
    } else {
        Err(FailoverError("restore_incomplete"))
    }
}

/// A passing report counts only as the result of the reservation that
/// `begin_verify` wrote for it.
fn verified_release(last: &Evidence, previous: Option<&Evidence>, since: DateTime<Utc>) -> bool {
    release_allowed(&last.details, since) && bound_to_reservation(last, previous)
}

/// `record_verify` writes a result only while its own reservation is the
/// newest row of the restore, so the honest result follows it directly.
/// Anything between them (a step-1 barrier of another run, an earlier
/// result of the same attempt, another step) breaks the binding; the
/// registered path checks the same pair in `transition`.
fn bound_to_reservation(result: &Evidence, previous: Option<&Evidence>) -> bool {
    let Some(reservation) = previous else {
        return false;
    };
    let report = &result.details["result"];
    let pending = &reservation.details["result"];
    reservation.at < result.at
        && reservation.details["step"] == "15"
        && reservation.details.get("operation").is_none()
        && pending["pending"] == true
        && pending["verified"] == false
        && pending.get("checks").is_none()
        && pending["attempt"].is_string()
        && pending["attempt"] == report["attempt"]
        && pending["started_at"] == report["started_at"]
}

fn release_allowed(row: &serde_json::Value, since: DateTime<Utc>) -> bool {
    use crate::restore::verify::Check;
    let report = &row["result"];
    row["step"] == "15"
        && row.get("operation").is_none()
        && report["started_at"]
            .as_str()
            .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            == Some(since)
        && report["attempt"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| !id.is_nil())
        && report.get("pending").is_none()
        && report["verified"] == true
        && report["checks"].as_array().is_some_and(|checks| {
            checks.len() == Check::ALL.len()
                && Check::ALL.iter().all(|expected| {
                    checks.iter().any(|entry| {
                        entry["check"] == expected.as_str() && entry["outcome"] == "passed"
                    })
                })
        })
}

/// What step 16 released and kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Released {
    pub released: Vec<&'static str>,
    pub kept: Vec<&'static str>,
}

/// Holds the control-plane changes private until the journal action
/// succeeds. Dropping this value rolls back every pause and audit change.
#[derive(Debug)]
pub struct Release {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    run: Run,
    outcome: Released,
    since: DateTime<Utc>,
    already_released: bool,
}

impl Release {
    pub fn already_released(&self) -> bool {
        self.already_released
    }

    pub async fn commit(mut self, journal_resumed: bool) -> Result<Released, FailoverError> {
        if self.already_released {
            self.tx.rollback().await?;
            return Ok(self.outcome);
        }
        let details = json!({
            "started_at": self.since,
            "released": self.outcome.released,
            "kept": self.outcome.kept,
            "journal_maint_resumed": journal_resumed,
        });
        step_event(&mut self.tx, self.run, "16", details).await?;
        self.tx.commit().await?;
        Ok(self.outcome)
    }
}

/// `Release::commit` writes step 16 in the transaction that confirmed the
/// passing step-15 result, so the honest row follows that result directly.
/// A step 16 after anything else (another run's result, a reservation,
/// another step) is not the release of this verification.
fn finished(last: &Evidence, previous: Option<&Evidence>, since: DateTime<Utc>) -> bool {
    last.details["step"] == "16"
        && last.details["result"]["started_at"] == json!(since)
        && last.details.get("operation").is_none()
        && previous.is_some_and(|verified| {
            verified.at < last.at && release_allowed(&verified.details, since)
        })
}

impl super::Failover {
    /// A lost COMMIT reply does not imply rollback. Observe the CP before
    /// deciding whether journal maintenance needs a compensating pause.
    pub async fn release_committed(&self, since: DateTime<Utc>) -> Result<bool, FailoverError> {
        let mut tx = self.pool().begin().await?;
        let reports = serialize(&mut tx).await?;
        let (last, previous) = latest_pair(&mut tx, since).await?;
        tx.rollback().await?;
        Ok(!reports && finished(&last, previous.as_ref(), since))
    }
}

pub(super) async fn prepare_release(
    pool: &PgPool,
    run: Run,
    since: DateTime<Utc>,
) -> Result<Release, FailoverError> {
    let mut tx = pool.begin().await?;
    let paused_reports = serialize(&mut tx).await?;
    let (last, previous) = latest_pair(&mut tx, since).await?;
    if !paused_reports && finished(&last, previous.as_ref(), since) {
        return Ok(Release {
            tx,
            run,
            since,
            outcome: Released::default(),
            already_released: true,
        });
    }
    if !paused_reports || !verified_release(&last, previous.as_ref(), since) {
        return Err(FailoverError("restore_incomplete"));
    }
    Box::pin(super::transition::confirm_release(
        &mut tx,
        since,
        &last.details,
    ))
    .await?;
    let reconciled = reconciled_since(&mut tx, since).await?;
    if !reconciled {
        maintenance::pause_in(
            &mut tx,
            DELETION_RUNNER,
            "restore: registry copy not reconciled",
        )
        .await?;
    }
    let mut outcome = Released::default();
    for job in OPEN_PAUSES {
        if job == DELETION_RUNNER && !reconciled {
            outcome.kept.push(job);
        } else if maintenance::resume_in(&mut tx, job).await? {
            outcome.released.push(job);
        }
    }
    for job in BILLING_PAUSES {
        if paused(&mut tx, job).await? {
            outcome.kept.push(job);
        }
    }
    Ok(Release {
        tx,
        run,
        outcome,
        since,
        already_released: false,
    })
}

pub(super) async fn paused(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &str,
) -> Result<bool, FailoverError> {
    let row = sqlx::query!(
        "/*cp:restore_pause_seen*/ SELECT job FROM public.maintenance_pause WHERE job=$1",
        job
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

/// The check `salt_restore_check` names in its [`SALT_REFUSED`] message, one
/// of its own fixed words (`visitor_salt_not_empty`, …); nothing else is kept.
fn salt_refusal(error: &sqlx::Error) -> Option<String> {
    let database = error.as_database_error()?;
    if database.code().as_deref() != Some(SALT_REFUSED) {
        return None;
    }
    let check = database.message().strip_prefix("salt_check ")?;
    check
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        .then(|| check.to_owned())
}

pub(super) fn sql_state(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    #[test]
    fn release_requires_every_check_of_this_restore() {
        use crate::restore::verify::Check;
        let start = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let checks = Check::ALL.map(|c| json!({"check":c.as_str(),"outcome":"passed"}));
        let row = json!({"step":"15","result":{"started_at":start,"attempt":Uuid::new_v4(),"verified":true,"checks":checks}});
        assert!(release_allowed(&row, start));
        assert!(!release_allowed(&row, start - chrono::Duration::seconds(1)));
        for (ptr, val) in [
            ("/step", json!("12")),
            ("/result/verified", json!(false)),
            ("/result/started_at", json!(null)),
            ("/result/checks", json!([])),
            ("/result/checks/9/outcome", json!("unavailable")),
            ("/result/checks/9/check", json!("salt")),
        ] {
            let mut bad = row.clone();
            *bad.pointer_mut(ptr).unwrap() = val;
            assert!(!release_allowed(&bad, start));
        }
    }

    fn passing(start: DateTime<Utc>, attempt: Uuid) -> serde_json::Value {
        use crate::restore::verify::Check;
        let checks = Check::ALL.map(|c| json!({"check":c.as_str(),"outcome":"passed"}));
        json!({"step":"15","result":{"started_at":start,"attempt":attempt,"verified":true,"checks":checks}})
    }

    fn reservation(start: DateTime<Utc>, attempt: Uuid) -> serde_json::Value {
        json!({"step":"15","result":{"started_at":start,"attempt":attempt,"verified":false,"pending":true}})
    }

    fn at(start: DateTime<Utc>, seconds: i64, details: serde_json::Value) -> Evidence {
        Evidence {
            at: start + chrono::Duration::seconds(seconds),
            details,
        }
    }

    #[test]
    fn release_needs_the_reservation_of_its_attempt() {
        let start = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let attempt = Uuid::new_v4();
        let result = at(start, 20, passing(start, attempt));
        let reserved = at(start, 10, reservation(start, attempt));
        assert!(verified_release(&result, Some(&reserved), start));

        let other_run = start - chrono::Duration::seconds(1);
        let mut consumed = passing(start, attempt);
        consumed["result"]["verified"] = json!(false);
        let refused = [
            ("no reservation", None),
            ("another attempt", Some(reservation(start, Uuid::new_v4()))),
            ("another run", Some(reservation(other_run, attempt))),
            ("another step", Some(json!({"step":"14","result":{}}))),
            ("an earlier result", Some(passing(start, attempt))),
            ("a negative result", Some(consumed)),
        ];
        for (case, previous) in refused {
            let previous = previous.map(|details| at(start, 10, details));
            assert!(
                !verified_release(&result, previous.as_ref(), start),
                "{case}"
            );
        }
        let mut operation = reservation(start, attempt);
        operation["operation"] = json!("retry");
        assert!(!verified_release(
            &result,
            Some(&at(start, 10, operation)),
            start
        ));
        let mut checked = reservation(start, attempt);
        checked["result"]["checks"] = json!([]);
        assert!(!verified_release(
            &result,
            Some(&at(start, 10, checked)),
            start
        ));
    }

    #[test]
    fn release_refuses_a_reservation_written_after_its_result() {
        let start = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let attempt = Uuid::new_v4();
        let result = at(start, 20, passing(start, attempt));
        for seconds in [20, 30] {
            let late = at(start, seconds, reservation(start, attempt));
            assert!(!verified_release(&result, Some(&late), start));
        }
    }

    #[test]
    fn release_refuses_a_nil_or_pending_attempt_even_when_reserved() {
        let start = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let nil = at(start, 20, passing(start, Uuid::nil()));
        let nil_reserved = at(start, 10, reservation(start, Uuid::nil()));
        assert!(!verified_release(&nil, Some(&nil_reserved), start));

        let attempt = Uuid::new_v4();
        let mut pending = passing(start, attempt);
        pending["result"]["pending"] = json!(true);
        let reserved = at(start, 10, reservation(start, attempt));
        assert!(!verified_release(
            &at(start, 20, pending),
            Some(&reserved),
            start
        ));
        let mut missing = passing(start, attempt);
        missing["result"].as_object_mut().unwrap().remove("attempt");
        let mut unbound = reservation(start, attempt);
        unbound["result"].as_object_mut().unwrap().remove("attempt");
        assert!(!bound_to_reservation(
            &at(start, 20, missing),
            Some(&at(start, 10, unbound))
        ));
    }

    #[test]
    fn step_16_counts_only_right_after_the_result_it_released() {
        let start = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let attempt = Uuid::new_v4();
        let release = json!({"step":"16","result":{"started_at":start,"released":[],"kept":[]}});
        let done = at(start, 30, release);
        let verified = at(start, 20, passing(start, attempt));
        assert!(finished(&done, Some(&verified), start));

        let other_run = start - chrono::Duration::seconds(1);
        let refused = [
            ("nothing before it", None),
            (
                "a reservation",
                Some(at(start, 20, reservation(start, attempt))),
            ),
            (
                "another run",
                Some(at(start, 20, passing(other_run, attempt))),
            ),
            ("another step", Some(at(start, 20, json!({"step":"10"})))),
            (
                "written with it",
                Some(at(start, 30, passing(start, attempt))),
            ),
            (
                "written after it",
                Some(at(start, 40, passing(start, attempt))),
            ),
        ];
        for (case, previous) in refused {
            assert!(!finished(&done, previous.as_ref(), start), "{case}");
        }
        assert!(!finished(&done, Some(&verified), other_run));
    }

    #[test]
    fn replay_needs_the_same_copy_and_restore_and_a_boolean_success() {
        let start = DateTime::from_timestamp(1_790_000_000, 123_000_000).unwrap();
        let mut row = json!({"result":{"started_at":start, "backup_id":"copy", "complete":true}});
        assert!(matches_replay(&row, "copy", start));
        assert!(!matches_replay(&row, "other", start));
        assert!(!matches_replay(
            &row,
            "copy",
            start - chrono::Duration::seconds(1)
        ));
        for state in [json!(false), json!("true"), json!(null)] {
            row["result"]["complete"] = state;
            assert!(!matches_replay(&row, "copy", start));
        }
        assert!(!matches_replay(&json!({}), "copy", start));
    }
}
