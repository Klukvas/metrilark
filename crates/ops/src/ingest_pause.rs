//! `metrilark ingest pause|resume --env <uuid> --reason <code>` (4-08 S12,
//! decision 2-24): the operator stops or reopens one environment's ingestion.
//!
//! The change, its `operator_event` row and the organization's `audit_event`
//! row commit in one transaction under `cp_operator_cli`, so a failed audit
//! rolls the change back. Ingestion reads the state through
//! `ingest_environment` and `ingest_project` and applies it within 60 s of
//! COMMIT, as a key revocation (ADR-0004). A resume clears only the three
//! pause columns: deletion, restore hold and `suspended_at` are not its own.
//! A repeat changes nothing and is still audited, with equal before/after.

use metrilark_processing::sqlx_error_class;
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// The closed reason codes of `environment.ingest_pause_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestPauseReason {
    Abuse,
    Incident,
    Maintenance,
}

impl IngestPauseReason {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "abuse" => Some(Self::Abuse),
            "incident" => Some(Self::Incident),
            "maintenance" => Some(Self::Maintenance),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Abuse => "abuse",
            Self::Incident => "incident",
            Self::Maintenance => "maintenance",
        }
    }
}

/// Which way the command moves the pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestPauseCommand {
    Pause,
    Resume,
}

impl IngestPauseCommand {
    fn operator_action(self) -> &'static str {
        match self {
            Self::Pause => "ingest.pause",
            Self::Resume => "ingest.resume",
        }
    }

    fn audit_action(self) -> &'static str {
        match self {
            Self::Pause => "operator.ingest.pause",
            Self::Resume => "operator.ingest.resume",
        }
    }

    fn pauses(self) -> bool {
        self == Self::Pause
    }
}

/// Why the command wrote nothing. A database failure is a static class: a
/// refused grant is `db_permission_denied`, never the statement.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum IngestPauseError {
    #[error("environment_not_found")]
    EnvironmentNotFound,
    #[error("ingest pause storage: {0}")]
    Db(&'static str),
}

impl From<sqlx::Error> for IngestPauseError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(sqlx_error_class(&error))
    }
}

/// Pauses or resumes `environment`. `true` when this call changed the state.
///
/// `paused_by` is the id of this pause's `operator_event` row: the CLI does
/// not authenticate a person, and the journal row is the audit subject that
/// says who paused, when and why (data-model `environment`).
pub async fn set_ingest_pause(
    pool: &PgPool,
    command: IngestPauseCommand,
    environment: Uuid,
    reason: IngestPauseReason,
) -> Result<bool, IngestPauseError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query!(
        "/*cp:operator_ingest_pause_environment*/ SELECT project_id,ingest_paused_at FROM public.environment WHERE id=$1 FOR NO KEY UPDATE",
        environment
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(IngestPauseError::EnvironmentNotFound)?;
    let organization = sqlx::query!(
        "/*cp:operator_ingest_pause_organization*/ SELECT organization_id FROM public.project WHERE id=$1",
        row.project_id
    )
    .fetch_one(&mut *tx)
    .await?
    .organization_id;
    let paused_before = row.ingest_paused_at.is_some();
    let paused_after = command.pauses();
    let details = json!({
        "environment_id": environment.to_string(),
        "reason": reason.as_str(),
        "paused_before": paused_before,
        "paused_after": paused_after,
    });
    let event = sqlx::query!(
        "/*cp:operator_ingest_pause_journal*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) VALUES ('operator','environment',$1,$2,$3) RETURNING id",
        environment,
        command.operator_action(),
        details
    )
    .fetch_one(&mut *tx)
    .await?
    .id;
    match (paused_before, paused_after) {
        (false, true) => {
            sqlx::query!(
                "/*cp:operator_ingest_pause_set*/ UPDATE public.environment SET ingest_paused_at=now(),ingest_pause_reason=$2,paused_by=$3 WHERE id=$1",
                environment,
                reason.as_str(),
                event
            )
            .execute(&mut *tx)
            .await?;
        }
        (true, false) => {
            sqlx::query!(
                "/*cp:operator_ingest_pause_clear*/ UPDATE public.environment SET ingest_paused_at=NULL,ingest_pause_reason=NULL,paused_by=NULL WHERE id=$1",
                environment
            )
            .execute(&mut *tx)
            .await?;
        }
        _ => {}
    }
    sqlx::query!(
        "/*cp:operator_ingest_pause_audit*/ INSERT INTO public.audit_event (organization_id,actor_kind,action,target_type,target_id,details) VALUES ($1,'operator',$2,'environment',$3,$4)",
        organization,
        command.audit_action(),
        environment,
        details
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(paused_before != paused_after)
}

#[cfg(test)]
mod tests {
    use super::{IngestPauseCommand, IngestPauseReason};

    #[test]
    fn only_the_three_closed_codes_are_reasons() {
        for reason in [
            IngestPauseReason::Abuse,
            IngestPauseReason::Incident,
            IngestPauseReason::Maintenance,
        ] {
            assert_eq!(IngestPauseReason::parse(reason.as_str()), Some(reason));
        }
        for other in ["", "ABUSE", "abuse ", "spam", "other", "free text"] {
            assert_eq!(IngestPauseReason::parse(other), None, "{other:?}");
        }
    }

    #[test]
    fn each_command_audits_its_own_pair_of_actions() {
        assert_eq!(IngestPauseCommand::Pause.operator_action(), "ingest.pause");
        assert_eq!(
            IngestPauseCommand::Pause.audit_action(),
            "operator.ingest.pause"
        );
        assert_eq!(
            IngestPauseCommand::Resume.operator_action(),
            "ingest.resume"
        );
        assert_eq!(
            IngestPauseCommand::Resume.audit_action(),
            "operator.ingest.resume"
        );
    }
}
