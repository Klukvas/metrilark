use super::audit::{self, Action};
use super::{EnvironmentView, PgProjects, PreviousPublicId, ProjectError, guard};
use crate::auth::transaction::Tx;
use metrilark_control::{authz::Rule, public_id};
use metrilark_identity::{RawToken, SessionDigest};
use uuid::Uuid;

impl PgProjects {
    pub async fn list_environments(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<EnvironmentView>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let mut items = Vec::with_capacity(2);
        for name in ["production", "staging"] {
            items.push(view(&mut tx, project, name).await?);
        }
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(items)
    }
    pub async fn get_environment(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: &str,
    ) -> Result<EnvironmentView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        let result = view(&mut tx, project, environment).await?;
        auth.step_up(rule)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
    pub async fn update_environment(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: &str,
        enabled: bool,
    ) -> Result<EnvironmentView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        let id = environment_id(&mut tx, project, environment).await?;
        auth.step_up(rule)?;
        let changed = sqlx::query!("/*cp:projects_environment_update*/ UPDATE public.environment SET hostname_filter_enabled=$2 WHERE id=$1 AND hostname_filter_enabled IS DISTINCT FROM $2 RETURNING id",id,enabled).fetch_optional(&mut *tx).await.map_err(ProjectError::db)?;
        if changed.is_some() {
            audit::record(&mut tx, org, auth.caller, Action::HostnameFilterChanged, id).await?;
        }
        let result = view(&mut tx, project, environment).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
    pub async fn rotate_public_id(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: &str,
    ) -> Result<EnvironmentView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        // This project lock also serializes rotations; environment cannot be
        // locked FOR UPDATE under the current least-privilege grants.
        guard::project(&mut tx, org, project).await?;
        let id = environment_id(&mut tx, project, environment).await?;
        auth.step_up(rule)?;
        sqlx::query!("/*cp:projects_public_expire_previous*/ UPDATE public.public_identifier SET valid_until=LEAST(valid_until,now()) WHERE environment_id=$1 AND rotated_at IS NOT NULL AND valid_until>now()",id).execute(&mut *tx).await.map_err(ProjectError::db)?;
        sqlx::query!("/*cp:projects_public_rotate*/ UPDATE public.public_identifier SET rotated_at=now(),valid_until=now()+interval '24 hours' WHERE environment_id=$1 AND rotated_at IS NULL",id).execute(&mut *tx).await.map_err(ProjectError::db)?;
        insert_identifier(&mut tx, id, environment).await?;
        audit::record(&mut tx, org, auth.caller, Action::PublicIdRotated, id).await?;
        let result = view(&mut tx, project, environment).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
}

pub(super) async fn environment_id(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: &str,
) -> Result<Uuid, ProjectError> {
    sqlx::query!("/*cp:projects_environment_id*/ SELECT id FROM public.environment WHERE project_id=$1 AND kind=$2",project,environment).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|r|r.id).ok_or(ProjectError::NotFound)
}
async fn view(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: &str,
) -> Result<EnvironmentView, ProjectError> {
    let row=sqlx::query!("/*cp:projects_environment_view*/ SELECT id,kind,hostname_filter_enabled FROM public.environment WHERE project_id=$1 AND kind=$2",project,environment).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
    let current=sqlx::query!("/*cp:projects_public_current*/ SELECT value FROM public.public_identifier WHERE environment_id=$1 AND rotated_at IS NULL",row.id).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::Unavailable)?;
    // Exactly the immediately preceding identifier can retain a grace period.
    let previous=sqlx::query!("/*cp:projects_public_previous*/ SELECT value,valid_until FROM public.public_identifier WHERE environment_id=$1 AND rotated_at IS NOT NULL AND valid_until>now() ORDER BY rotated_at DESC,created_at DESC,id DESC LIMIT 1",row.id).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?;
    let previous_public_id = previous
        .map(|r| {
            Ok::<_, ProjectError>(PreviousPublicId {
                public_id: r.value,
                valid_until: r.valid_until.ok_or(ProjectError::Unavailable)?,
            })
        })
        .transpose()?;
    Ok(EnvironmentView {
        name: row.kind,
        hostname_filter_enabled: row.hostname_filter_enabled,
        public_id: current.value,
        previous_public_id,
    })
}

pub(super) async fn insert_identifier(
    tx: &mut Tx<'_>,
    environment: Uuid,
    kind: &str,
) -> Result<(), ProjectError> {
    for _ in 0..5 {
        let entropy = RawToken::generate()
            .map_err(|_| ProjectError::Unavailable)?
            .digest();
        let bytes: [u8; 16] = entropy.as_bytes()[..16]
            .try_into()
            .map_err(|_| ProjectError::Unavailable)?;
        let value = public_id::encode(kind, &bytes).ok_or(ProjectError::Unavailable)?;
        let result=sqlx::query!("/*cp:projects_public_insert*/ INSERT INTO public.public_identifier (environment_id,value) VALUES ($1,$2) ON CONFLICT (value) DO NOTHING",environment,value).execute(&mut **tx).await.map_err(ProjectError::db)?;
        if result.rows_affected() == 1 {
            return Ok(());
        }
    }
    Err(ProjectError::Unavailable)
}
