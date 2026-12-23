//! The `operator_event` row of every restore and failover step (ADR-0008
//! п. 14): `restore.run` for `metrilark restore run`, `failover.run` for
//! `metrilark failover` (4-08 S18), both with `details.step`. A failover row
//! also names its operation, so two runs on one base stay apart, and a
//! repeated failover reads back how far its operation got ([`progress`]).

use super::FailoverError;
use crate::restore::clickhouse::gaps::Break;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Which command the steps run under; it picks the audit action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    Restore,
    Failover(Uuid),
}

/// While reports are paused, the pause row serializes evidence writes
/// (including pending attempts) with step 16 until the transaction commits.
pub(super) async fn serialize(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<bool, FailoverError> {
    lock_pause(tx, "reports").await
}

pub(super) async fn lock_pause(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &str,
) -> Result<bool, FailoverError> {
    let row = sqlx::query!(
        "/*cp:restore_operation_lock*/ SELECT job FROM public.maintenance_pause WHERE job=$1 FOR UPDATE",
        job
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

/// One step row, inside the step's own transaction.
pub(super) async fn step_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: Run,
    step: &str,
    details: Value,
) -> Result<(), FailoverError> {
    match run {
        Run::Restore => {
            let details = json!({"step": step, "result": details});
            sqlx::query!(
                "/*cp:restore_step_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','restore.run',$1)",
                details
            )
            .execute(&mut **tx)
            .await?;
        }
        Run::Failover(operation) => {
            let details = json!({"step": step, "operation": operation, "result": details});
            sqlx::query!(
                "/*cp:failover_step_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','failover.run',$1)",
                details
            )
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

/// A step's row on its own, after the step's work committed.
pub(super) async fn record(
    pool: &PgPool,
    run: Run,
    step: &str,
    details: Value,
) -> Result<(), FailoverError> {
    let mut tx = pool.begin().await?;
    if !serialize(&mut tx).await? && run == Run::Restore && matches!(step, "12" | "13" | "14") {
        return Err(FailoverError("restore_incomplete"));
    }
    step_event(&mut tx, run, step, details).await?;
    tx.commit().await?;
    Ok(())
}

/// How far one failover operation got, by its own rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FailoverProgress {
    /// `started_at` of the operation as its newest step-3 row pinned it: a
    /// repeat with another one would resend and cancel the wrong letters.
    pub started_at: Option<DateTime<Utc>>,
    /// The newest step-3a row of the operation that passed.
    pub salt_checked_at: Option<DateTime<Utc>>,
    /// A step-11 row: ingestion and the salt rotator were being opened, so
    /// the base may already carry new salts and live traffic.
    pub opening: bool,
    /// The closing `done` row: the API opened, the operation is over.
    pub finished: bool,
}

/// The step 3, 3a, 11 and `done` rows of this failover operation.
pub(super) async fn progress(
    pool: &PgPool,
    operation: Uuid,
) -> Result<FailoverProgress, FailoverError> {
    let rows = sqlx::query!(
        "/*cp:failover_progress*/ SELECT at,details FROM public.operator_event WHERE action='failover.run' AND details->>'operation'=$1 AND details->>'step' IN ('3','3a','11','done') ORDER BY at",
        operation.to_string()
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .fold(FailoverProgress::default(), |progress, row| {
            step_progress(progress, row.at, &row.details)
        }))
}

fn step_progress(
    progress: FailoverProgress,
    at: DateTime<Utc>,
    details: &Value,
) -> FailoverProgress {
    let result = |field: &str| details.get("result").and_then(|result| result.get(field));
    match details.get("step").and_then(Value::as_str) {
        Some("3") => FailoverProgress {
            started_at: result("started_at")
                .and_then(Value::as_str)
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                .map(|value| value.to_utc()),
            ..progress
        },
        Some("3a") if result("passed") == Some(&Value::Bool(true)) => FailoverProgress {
            salt_checked_at: Some(at),
            ..progress
        },
        Some("11") => FailoverProgress {
            opening: true,
            ..progress
        },
        Some("done") => FailoverProgress {
            finished: true,
            ..progress
        },
        _ => progress,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    fn fold(rows: &[Value]) -> FailoverProgress {
        rows.iter()
            .fold(FailoverProgress::default(), |progress, row| {
                step_progress(progress, Utc::now(), row)
            })
    }

    #[test]
    fn step_3_pins_started_at_and_done_finishes() {
        let started_at = DateTime::from_timestamp(1_797_580_800, 123_456_789).expect("instant");
        let rows = [
            json!({"step": "3", "result": {"started_at": started_at}}),
            json!({"step": "11", "result": {}}),
            json!({"step": "done", "result": {"api_open": true}}),
        ];
        let progress = fold(&rows);
        assert_eq!(progress.started_at, Some(started_at));
        assert!(progress.opening);
        assert!(progress.finished);
    }

    #[test]
    fn unreadable_started_at_pins_nothing() {
        let progress = fold(&[json!({"step": "3", "result": {"started_at": "yesterday"}})]);
        assert_eq!(progress.started_at, None);
        assert!(!progress.finished);
    }
}

const INVALID: FailoverError = FailoverError("restore_mutation_unconfirmed");

/// The target of a single ClickHouse change. Both phases must name the
/// copy and restore time. Other mutations have no phase.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Replay {
        phase: String,
        backup: String,
        copy: Value,
        since: DateTime<Utc>,
    },
    Floors,
    Gaps(Break),
}

impl Target {
    fn parse(step: &str, value: &Value) -> Result<Self, FailoverError> {
        let fields = value.as_object().ok_or(INVALID)?;
        let has_gap = ["reason", "from", "to"]
            .iter()
            .any(|key| fields.contains_key(*key));
        let has_replay = ["phase", "backup_id", "started_at"]
            .iter()
            .any(|key| fields.contains_key(*key));
        match step {
            "12" if !has_gap => {
                let phase = value["phase"].as_str().ok_or(INVALID)?;
                let backup = value["backup_id"].as_str().ok_or(INVALID)?;
                if !matches!(phase, "before_replay" | "after_replay")
                    || !crate::backup::manifest::valid_backup_id(backup)
                {
                    return Err(INVALID);
                }
                let since = value["started_at"]
                    .as_str()
                    .ok_or(INVALID)?
                    .parse()
                    .map_err(|_| INVALID)?;
                Ok(Self::Replay {
                    phase: phase.into(),
                    backup: backup.into(),
                    copy: super::replay::validate(value, phase, since)?,
                    since,
                })
            }
            "13" if !has_replay && !has_gap => {
                match value.get("done") {
                    Some(done)
                        if value["complete"] == true
                            && !fields.contains_key("pending")
                            && !fields.contains_key("code")
                            && done["staging_floor"] == "unknown" =>
                    {
                        // At most two updates per project, one per table.
                        // The restored control plane may lack a project.
                        let projects = done["projects"].as_u64().ok_or(INVALID)?;
                        let updated = done["updated"].as_u64().ok_or(INVALID)?;
                        if updated > projects.saturating_mul(2) {
                            return Err(INVALID);
                        }
                    }
                    None if value["complete"] != true => {}
                    _ => return Err(INVALID),
                }
                Ok(Self::Floors)
            }
            "14" if !has_replay => {
                let target = match value.get("done") {
                    Some(done)
                        if !has_gap
                            && value["complete"] == true
                            && value.get("pending").is_none()
                            && !fields.contains_key("code")
                            && ["inserted", "existing", "unknown_environment"]
                                .iter()
                                .all(|key| done[*key].is_u64()) =>
                    {
                        done
                    }
                    None if value["complete"] != true => value,
                    _ => return Err(INVALID),
                };
                let gap = Break::parse(
                    target["from"].as_str().ok_or(INVALID)?,
                    target["to"].as_str().ok_or(INVALID)?,
                    target["reason"].as_str().ok_or(INVALID)?,
                )
                .ok_or(INVALID)?;
                Ok(Self::Gaps(gap))
            }
            _ => Err(INVALID),
        }
    }
}

/// The same target is mandatory even if the previous reply was lost.
pub(super) fn retry(step: &str, prior: &Value, next: &Value) -> Option<Uuid> {
    let id = Uuid::parse_str(prior["attempt"].as_str()?).ok()?;
    (!id.is_nil()
        && prior["pending"] == true
        && prior["complete"] == false
        && next["pending"] == true
        && next["complete"] == false
        && Target::parse(step, prior).ok()? == Target::parse(step, next).ok()?)
    .then_some(id)
}

/// Only a recorded failure of this very attempt can precede its retry.
pub(super) fn failed(step: &str, pending: &Value, result: &Value) -> bool {
    result.get("pending").is_none()
        && result["complete"] == false
        && (step != "12" || super::replay::same_prefix(pending, result))
        && result["attempt"] == pending["attempt"]
        && result["code"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && Target::parse(step, pending)
            .is_ok_and(|target| Target::parse(step, result) == Ok(target))
}

/// Read both halves of a successful attempt. Checking just the last
/// boolean would accept an orphaned or unrelated completion.
pub(super) fn confirmed(step: &str, pending: &Value, result: &Value) -> Option<Uuid> {
    let attempt = Uuid::parse_str(pending["attempt"].as_str()?).ok()?;
    (!attempt.is_nil()
        && pending["pending"] == true
        && pending["complete"] == false
        && result.get("pending").is_none()
        && result["complete"] == true
        && (step != "12" || super::replay::same_prefix(pending, result))
        && result["attempt"] == pending["attempt"]
        && Target::parse(step, pending).ok()? == Target::parse(step, result).ok()?)
    .then_some(attempt)
}

/// Keep a restore mutation and its final audit row ahead of any new
/// verification. The pending row is durable even if this session dies.
#[derive(Debug)]
pub struct Mutation {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    step: &'static str,
    attempt: Uuid,
    target: Target,
    prefix: Option<Value>,
}

impl Mutation {
    pub async fn finish(self, mut result: Value) -> Result<(), FailoverError> {
        self.finish_report(&mut result).await
    }

    /// Keep the command's printed report identical to the committed row.
    pub async fn finish_report(mut self, result: &mut Value) -> Result<(), FailoverError> {
        if result.get("attempt").is_some()
            || result.get("pending").is_some()
            || !result["complete"].is_boolean()
            || self
                .prefix
                .as_ref()
                .is_some_and(|prefix| !super::replay::same_prefix(prefix, result))
            || self.target != Target::parse(self.step, result)?
        {
            return Err(INVALID);
        }
        let mut final_row = result.clone();
        final_row["attempt"] = json!(self.attempt);
        step_event(&mut self.tx, Run::Restore, self.step, final_row.clone()).await?;
        self.tx.commit().await?;
        *result = final_row;
        Ok(())
    }
}

impl super::Failover {
    pub async fn begin_mutation(
        &self,
        step: &'static str,
        mut pending: Value,
    ) -> Result<Mutation, FailoverError> {
        if self.run != Run::Restore || !matches!(step, "12" | "13" | "14") || !pending.is_object() {
            return Err(FailoverError("restore_step_unknown"));
        }
        if pending.get("attempt").is_some() || pending.get("pending").is_some() {
            return Err(INVALID);
        }
        let attempt = Uuid::new_v4();
        pending["attempt"] = json!(attempt);
        pending["pending"] = json!(true);
        pending["complete"] = json!(false);
        let target = Target::parse(step, &pending)?;
        let prefix = (step == "12").then(|| pending.clone());
        record(&self.pool, self.run, step, pending.clone()).await?;
        let mut tx = self.pool.begin().await?;
        // Never start work if a verifier, a retry or a release slipped
        // between committing the pending row and taking this lock.
        if !serialize(&mut tx).await?
            || super::steps::latest(&mut tx, DateTime::<Utc>::UNIX_EPOCH).await?
                != json!({"step":step,"result":pending})
        {
            return Err(FailoverError("restore_step_superseded"));
        }
        // Repeat the first-phase check while holding the pause. A new
        // earlier-phase attempt invalidates a prior unlocked observation.
        if let Target::Replay {
            phase,
            backup,
            since,
            copy,
        } = &target
            && phase == "after_replay"
            && !super::steps::ch_before_replay_done(&mut tx, backup, *since, copy).await?
        {
            return Err(INVALID);
        }
        Ok(Mutation {
            tx,
            step,
            attempt,
            target,
            prefix,
        })
    }
}
