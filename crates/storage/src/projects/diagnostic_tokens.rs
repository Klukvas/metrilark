//! Diagnostic token issuance for ticket 3-06 S4.
use super::{PgProjects, ProjectError, environments::environment_id, guard};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Duration, Utc};
use metrilark_control::{
    authz::Rule,
    diagnostic_token::{self, HOURLY_LIMIT, Issued, MAX_EVENTS},
};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

pub use metrilark_control::diagnostic_token::Input as DiagnosticTokenInput;

#[derive(Debug, Clone)]
pub struct DiagnosticTokenView {
    pub environment: String,
    pub source_class: String,
    pub expires_at: DateTime<Utc>,
    pub max_events: i32,
}
pub struct DiagnosticTokenCreated {
    pub view: DiagnosticTokenView,
    pub token: String,
}
impl std::fmt::Debug for DiagnosticTokenCreated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiagnosticTokenCreated")
            .field("view", &self.view)
            .finish_non_exhaustive()
    }
}

impl PgProjects {
    pub async fn create_diagnostic_token(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        input: &DiagnosticTokenInput,
    ) -> Result<DiagnosticTokenCreated, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        // Project row lock (FOR UPDATE) serializes hourly limit + single-active replace.
        guard::project(&mut tx, org, project).await?;
        input.validate()?;
        auth.step_up(rule)?;
        if super::diag_shared::reports_paused(&mut tx).await? {
            return Err(ProjectError::ReportsRestoring);
        }
        let environment = environment_id(&mut tx, project, &input.environment).await?;
        let now = super::diag_shared::server_now(&mut tx).await?;
        // Explicit project lock for the rate-limit critical section (same row as guard::project).
        sqlx::query!(
            "/*cp:projects_diag_token_lock*/ SELECT id FROM public.project WHERE id=$1 FOR UPDATE",
            project
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        enforce_hourly_limit(&mut tx, project, now).await?;
        sqlx::query!(
            "/*cp:projects_diag_token_replace*/ UPDATE public.diagnostic_token SET replaced_at=now() WHERE project_id=$1 AND environment_id=$2 AND source_class=$3 AND replaced_at IS NULL",
            project,
            environment,
            input.source_class
        )
        .execute(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let issued = Issued::generate(&input.environment).ok_or(ProjectError::Unavailable)?;
        let expires_at = diagnostic_token::expires_at(now);
        let row = match sqlx::query!(
            "/*cp:projects_diag_token_insert*/ INSERT INTO public.diagnostic_token (project_id,environment_id,source_class,token_hash,expires_at,created_by) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id,expires_at",
            project,
            environment,
            input.source_class,
            issued.hash.as_slice(),
            expires_at,
            auth.caller
        )
        .fetch_one(&mut *tx)
        .await
        {
            Ok(row) => row,
            Err(error) if error.as_database_error().is_some_and(|e| e.is_unique_violation()) => {
                // Partial unique diagnostic_token_active_uniq: closed 409, not 503.
                return Err(ProjectError::AlreadyExists);
            }
            Err(error) => return Err(ProjectError::db(error)),
        };
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(DiagnosticTokenCreated {
            view: DiagnosticTokenView {
                environment: input.environment.clone(),
                source_class: input.source_class.clone(),
                expires_at: row.expires_at,
                max_events: MAX_EVENTS,
            },
            token: issued.into_token(),
        })
    }
}

async fn enforce_hourly_limit(
    tx: &mut Tx<'_>,
    project: Uuid,
    now: DateTime<Utc>,
) -> Result<(), ProjectError> {
    let hour_ago = now - Duration::hours(1);
    let recent = sqlx::query!(
        "/*cp:projects_diag_token_hourly*/ SELECT created_at FROM public.diagnostic_token WHERE project_id=$1 AND created_at>$2 ORDER BY created_at DESC LIMIT $3",
        project,
        hour_ago,
        HOURLY_LIMIT
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    if recent.len() as i64 >= HOURLY_LIMIT {
        let oldest = recent
            .last()
            .map(|row| row.created_at)
            .ok_or(ProjectError::Unavailable)?;
        let frees = oldest + Duration::hours(1);
        return Err(ProjectError::RateLimited {
            retry_after: (frees - now).num_seconds().clamp(1, 3_600) as u64,
            scope: "project",
        });
    }
    Ok(())
}
