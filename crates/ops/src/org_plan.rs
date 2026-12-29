//! `metrilark org set-plan --org <uuid> --plan internal --reason <text>`: the
//! operator moves an existing organization to the `internal` plan (ADR-0004 п. 2а).
//!
//! The new `plan_version`, its `operator_event` row and the organization's
//! `audit_event` row commit in one transaction under `cp_operator_cli`. Limits,
//! ingestion and retention follow from the plan version alone. The free-text
//! reason stays in the operator journal: the organization's owner reads
//! `audit_event`, whose details are a closed schema.

use chrono::{DateTime, Utc};
use metrilark_billing::dates::upgrade_start;
use metrilark_processing::sqlx_error_class;
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

const INTERNAL: &str = "internal";
const TRIAL: &str = "trial";
const REASON_MAX_CHARS: usize = 256;

/// What the command did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetPlanOutcome {
    Changed {
        previous: String,
        version: i32,
        /// The hour the plan starts; until then the previous plan applies.
        effective_from: DateTime<Utc>,
    },
    /// The latest version is `internal`, started or not: nothing was written.
    AlreadyInternal,
}

/// Why the command wrote nothing. A database failure is a static class: a
/// refused grant is `db_permission_denied`, never the statement.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SetPlanError {
    #[error("invalid_input")]
    InvalidInput,
    #[error("organization_not_found")]
    OrganizationNotFound,
    /// Deleted, or its deletion is scheduled or running.
    #[error("organization_not_active")]
    OrganizationNotActive,
    /// No project started a trial and nothing was paid for. A first version
    /// that is `internal` marks an organization created as a service one
    /// (`probe_org`), so this command never writes one.
    #[error("organization_has_no_plan")]
    NoPlan,
    /// The provider would keep charging for a subscription this command
    /// neither sees nor cancels.
    #[error("organization_has_paid_plan")]
    PaidPlan,
    /// Another transaction wrote the next version first.
    #[error("plan_changed_concurrently")]
    Concurrent,
    #[error("set plan storage: {0}")]
    Db(&'static str),
}

impl From<sqlx::Error> for SetPlanError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(sqlx_error_class(&error))
    }
}

/// What can be checked without the database; the CLI asks before connecting.
pub fn valid_reason(reason: &str) -> bool {
    !reason.trim().is_empty()
        && reason.chars().count() <= REASON_MAX_CHARS
        && !reason.chars().any(char::is_control)
}

/// Moves `organization` to `internal` from the next tariff hour.
pub async fn set_internal(
    pool: &PgPool,
    organization: Uuid,
    reason: &str,
) -> Result<SetPlanOutcome, SetPlanError> {
    if !valid_reason(reason) {
        return Err(SetPlanError::InvalidInput);
    }
    let mut tx = pool.begin().await?;
    let now = active_organization_now(&mut tx, organization).await?;
    let latest = sqlx::query!(
        "/*cp:operator_plan_latest*/ SELECT version,plan_id FROM public.plan_version WHERE organization_id=$1 ORDER BY version DESC LIMIT 1",
        organization
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SetPlanError::NoPlan)?;
    match latest.plan_id.as_str() {
        INTERNAL => return Ok(SetPlanOutcome::AlreadyInternal),
        TRIAL => {}
        _ => return Err(SetPlanError::PaidPlan),
    }
    let version = latest.version + 1;
    // One hour carries one tariff version, as for a paid upgrade. The limits
    // wait for the same hour: the plan view opens ingestion and picks the
    // window by `effective_from`, so earlier limits would pair a NULL quota
    // with a trial window.
    let effective_from = upgrade_start(now).effective_from;
    // The role cannot lock the organization row; the primary key serializes
    // this insert with another operator and with the billing webhook.
    let inserted = sqlx::query!(
        "/*cp:operator_plan_insert*/ INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id) VALUES ($1,$2,$3,$3,'internal') ON CONFLICT (organization_id,version) DO NOTHING",
        organization,
        version,
        effective_from
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Err(SetPlanError::Concurrent);
    }
    record(&mut tx, organization, &latest.plan_id, version, reason).await?;
    tx.commit().await?;
    Ok(SetPlanOutcome::Changed {
        previous: latest.plan_id,
        version,
        effective_from,
    })
}

/// The transaction's clock, once the organization is known to be active.
async fn active_organization_now(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization: Uuid,
) -> Result<DateTime<Utc>, SetPlanError> {
    let row = sqlx::query!(
        "/*cp:operator_plan_organization*/ SELECT lifecycle_state,now() AS server_now FROM public.organization WHERE id=$1",
        organization
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(SetPlanError::OrganizationNotFound)?;
    if row.lifecycle_state != "active" {
        return Err(SetPlanError::OrganizationNotActive);
    }
    row.server_now.ok_or(SetPlanError::Db("db_error"))
}

async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization: Uuid,
    previous: &str,
    version: i32,
    reason: &str,
) -> Result<(), SetPlanError> {
    let change = json!({"from_plan_id": previous, "to_plan_id": INTERNAL});
    let mut journal = change.clone();
    journal["version"] = json!(version);
    journal["reason"] = json!(reason);
    sqlx::query!(
        "/*cp:operator_plan_journal*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) VALUES ('operator','organization',$1,'org.set_plan',$2)",
        organization,
        journal
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query!(
        "/*cp:operator_plan_audit*/ INSERT INTO public.audit_event (organization_id,actor_kind,action,target_type,target_id,details) VALUES ($1,'operator','subscription.plan_changed','organization',$1,$2)",
        organization,
        change
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{REASON_MAX_CHARS, valid_reason};

    #[test]
    fn a_reason_has_no_control_characters() {
        for refused in [
            "two\nlines",
            "tab\there",
            "end\r",
            "nul\0",
            "\u{1b}[31mred",
            "c1\u{85}",
        ] {
            assert!(!valid_reason(refused), "{refused:?}");
        }
    }

    #[test]
    fn a_reason_is_text_of_a_bounded_length() {
        assert!(valid_reason("own organization of the service owner"));
        assert!(valid_reason(&"я".repeat(REASON_MAX_CHARS)));
        for refused in ["", " \t\n", &"я".repeat(REASON_MAX_CHARS + 1)] {
            assert!(!valid_reason(refused), "{refused:?}");
        }
    }
}
