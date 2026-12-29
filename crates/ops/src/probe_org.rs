//! Provision the one production SLO probe (ADR-0004 §2a).
//! The internal plan is the durable identity, independent of mutable labels
//! and the audit log's retention. A second owner cannot claim an existing probe.

use metrilark_control::public_id;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// The reserved UUIDv7 of the SLO probe organization. Written as an integer
/// so no macro or parse step can fail; the test pins its text form.
const PROBE: Uuid = Uuid::from_u128(0x01a2_8b3f_776b_796e_916e_be7e_a588_6469);

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("probe_owner_not_active")]
    OwnerNotActive,
    #[error("probe_organization_conflict")]
    Conflict,
    #[error("probe_identifier_unavailable")]
    Identifier,
    #[error("probe_database_error")]
    Database,
}

impl From<sqlx::Error> for ProbeError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

#[derive(PartialEq, Eq)]
pub struct Probe {
    pub organization: Uuid,
    pub project: Uuid,
    pub environment: Uuid,
    pub public_id: String,
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Probe").finish_non_exhaustive()
    }
}

pub async fn internal_create(pool: &PgPool, owner: Uuid) -> Result<Probe, ProbeError> {
    let mut tx = pool.begin().await?;
    let user = sqlx::query!(
        "/*cp:probe_owner*/ SELECT id FROM public.user WHERE id=$1 AND state='active' FOR NO KEY UPDATE",
        owner
    )
    .fetch_optional(&mut *tx)
    .await?;
    if user.is_none() {
        return Err(ProbeError::OwnerNotActive);
    }
    // A reserved UUIDv7 for this service makes the primary key the
    // serialization point, even when two operators supply different owners.
    // Do not adopt a colliding row without the exact plan and ownership.
    let inserted = sqlx::query!(
        "/*cp:probe_create_organization*/ INSERT INTO public.organization (id,name,created_by,trial_eligible) VALUES ($1,'SLO probe',$2,$3) ON CONFLICT (id) DO NOTHING RETURNING created_at",
        PROBE,
        owner,
        false
    )
    .fetch_optional(&mut *tx)
    .await?;
    // Check *all* versions for this tenant, including pending quota changes.
    // Also reject any other organization created as internal: its first
    // version is. One moved there by `org set-plan` keeps its earlier version
    // and is not a second probe.
    let plans = sqlx::query!(
        "/*cp:probe_plans*/ SELECT organization_id,plan_id,version,effective_from,limits_effective_at,trusted_stop_pct,now() AS server_now FROM public.plan_version WHERE organization_id=$1 OR (plan_id='internal' AND version=1) LIMIT 2",
        PROBE
    )
    .fetch_all(&mut *tx)
    .await?;
    let probe = match (inserted, plans.as_slice()) {
        // Both created_at defaults use this transaction's now(), even across UTC midnight.
        (Some(created), []) => {
            create(&mut tx, PROBE, owner, created.created_at.date_naive()).await?
        }
        (None, [row])
            if row.organization_id == PROBE
                && row.plan_id == "internal"
                && row.version == 1
                && row.trusted_stop_pct.is_none()
                && row.server_now.is_some_and(|now| {
                    row.effective_from <= now && row.limits_effective_at <= now
                }) =>
        {
            existing(&mut tx, PROBE, owner).await?
        }
        _ => return Err(ProbeError::Conflict),
    };
    tx.commit().await?;
    Ok(probe)
}

// Missing or ambiguous resources require operator inspection. Never create
// a second unlimited tenant or silently transfer ownership on a retry.
async fn existing(
    db: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization: Uuid,
    owner: Uuid,
) -> Result<Probe, ProbeError> {
    sqlx::query!(
        "/*cp:probe_organization*/ SELECT id FROM public.organization WHERE id=$1 AND created_by=$2 AND lifecycle_state='active' AND NOT trial_eligible AND trial_started_at IS NULL",
        organization,
        owner
    )
    .fetch_optional(&mut **db)
    .await?
    .ok_or(ProbeError::Conflict)?;
    sqlx::query!(
        "/*cp:probe_membership*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND user_id=$2 AND role='owner'",
        organization,
        owner
    )
    .fetch_optional(&mut **db)
    .await?
    .ok_or(ProbeError::Conflict)?;
    let projects = sqlx::query!(
        "/*cp:probe_project*/ SELECT id FROM public.project WHERE organization_id=$1 AND lifecycle_state='active' LIMIT 2",
        organization
    )
    .fetch_all(&mut **db)
    .await?;
    let [project] = projects.as_slice() else {
        return Err(ProbeError::Conflict);
    };
    let (environment, public_id) =
        existing_environment(db, project.id, "production", "mlk_prod_pk_").await?;
    existing_environment(db, project.id, "staging", "mlk_stg_pk_").await?;
    Ok(Probe {
        organization,
        project: project.id,
        environment,
        public_id,
    })
}

async fn existing_environment(
    db: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    kind: &str,
    prefix: &str,
) -> Result<(Uuid, String), ProbeError> {
    let environment = sqlx::query!(
        "/*cp:probe_environment*/ SELECT id FROM public.environment WHERE project_id=$1 AND kind=$2 AND NOT hostname_filter_enabled",
        project, kind
    )
    .fetch_optional(&mut **db)
    .await?
    .ok_or(ProbeError::Conflict)?
    .id;
    let public_id = sqlx::query!(
        "/*cp:probe_identifier*/ SELECT value FROM public.public_identifier WHERE environment_id=$1 AND rotated_at IS NULL AND revoked_at IS NULL AND suspended_at IS NULL AND valid_until IS NULL",
        environment
    )
    .fetch_optional(&mut **db)
    .await?
    .ok_or(ProbeError::Conflict)?
    .value;
    if !public_id.starts_with(prefix)
        || public_id::normalize(&public_id).as_ref() != Some(&public_id)
    {
        return Err(ProbeError::Conflict);
    }
    Ok((environment, public_id))
}

async fn create(
    db: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization: Uuid,
    owner: Uuid,
    first_analytic_date: chrono::NaiveDate,
) -> Result<Probe, ProbeError> {
    sqlx::query!(
        "/*cp:probe_create_membership*/ INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
        organization,
        owner
    )
    .execute(&mut **db)
    .await?;
    sqlx::query!(
        "/*cp:probe_create_plan*/ INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id) VALUES ($1,1,date_trunc('hour',now(),'UTC'),date_trunc('hour',now(),'UTC'),'internal')",
        organization
    )
    .execute(&mut **db)
    .await?;
    let project = sqlx::query!(
        "/*cp:probe_create_project*/ INSERT INTO public.project (organization_id,name,timezone,first_analytic_date) VALUES ($1,'Ingestion probe','UTC',$2) RETURNING id",
        organization,
        first_analytic_date
    )
    .fetch_one(&mut **db)
    .await?
    .id;
    sqlx::query!(
        "/*cp:probe_default_settings*/ INSERT INTO public.project_settings (project_id) VALUES ($1)",
        project
    )
    .execute(&mut **db)
    .await?;
    let (environment, public_id) = create_environment(db, project, "production").await?;
    create_environment(db, project, "staging").await?;
    let details = json!({"owner":owner,"project_id":project,"environment_id":environment,"plan_id":"internal"});
    sqlx::query!(
        "/*cp:probe_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) VALUES ('operator','organization',$1,'org.internal_create',$2)",
        organization,
        details
    )
    .execute(&mut **db)
    .await?;
    Ok(Probe {
        organization,
        project,
        environment,
        public_id,
    })
}

async fn create_environment(
    db: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    kind: &str,
) -> Result<(Uuid, String), ProbeError> {
    let environment = sqlx::query!(
        "/*cp:probe_create_environment*/ INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,$2,$3) RETURNING id",
        project,
        kind,
        false
    )
    .fetch_one(&mut **db)
    .await?
    .id;
    let mut entropy = [0; 16];
    SystemRandom::new()
        .fill(&mut entropy)
        .map_err(|_| ProbeError::Identifier)?;
    let public_id = public_id::encode(kind, &entropy).ok_or(ProbeError::Identifier)?;
    sqlx::query!(
        "/*cp:probe_create_identifier*/ INSERT INTO public.public_identifier (environment_id,value) VALUES ($1,$2)",
        environment,
        public_id
    )
    .execute(&mut **db)
    .await?;
    Ok((environment, public_id))
}

#[cfg(test)]
mod tests {
    use super::PROBE;

    #[test]
    fn the_probe_organization_keeps_its_reserved_value() {
        assert_eq!(PROBE.to_string(), "01a28b3f-776b-796e-916e-be7ea5886469");
    }
}
