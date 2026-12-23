use super::{
    ActorRef, BackendKeyInput, PgProjects, ProjectError,
    audit::{self, Action},
    environments::environment_id,
    guard,
};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Duration, Utc};
use metrilark_control::{
    authz::Rule,
    backend_key::{ACTIVE_LIMIT, Issued},
};
use metrilark_identity::SessionDigest;
use serde_json::json;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BackendKeyView {
    pub id: Uuid,
    pub environment: String,
    pub name: String,
    pub prefix: String,
    pub display_suffix: String,
    pub scopes: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<ActorRef>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub browser_use_seen_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub unused_90d: bool,
}
pub struct BackendKeyCreated {
    pub key: BackendKeyView,
    pub secret: String,
}
impl std::fmt::Debug for BackendKeyCreated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendKeyCreated")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}
impl PgProjects {
    pub async fn list_backend_keys(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: Option<&str>,
    ) -> Result<Vec<BackendKeyView>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let result = views(&mut tx, project, environment, None).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
    pub async fn create_backend_key(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        input: &BackendKeyInput,
    ) -> Result<BackendKeyCreated, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        // The project lock serializes issuance and revocation for both environments.
        guard::project(&mut tx, org, project).await?;
        input.validate()?;
        let environment = environment_id(&mut tx, project, &input.environment).await?;
        auth.step_up(rule)?;
        let now = sqlx::query!("/*cp:projects_keys_now*/ SELECT now() AS server_now")
            .fetch_one(&mut *tx)
            .await
            .map_err(ProjectError::db)?
            .server_now
            .ok_or(ProjectError::Unavailable)?;
        validate_expiry(input.expires_at, now)?;
        let active = sqlx::query!("/*cp:projects_keys_active*/ SELECT id FROM public.backend_key WHERE environment_id=$1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())",environment).fetch_all(&mut *tx).await.map_err(ProjectError::db)?;
        if active.len() as i64 >= ACTIVE_LIMIT {
            return Err(ProjectError::LimitExceeded);
        }
        let issued = Issued::generate(&input.environment).ok_or(ProjectError::Unavailable)?;
        let row = sqlx::query!("/*cp:projects_key_insert*/ INSERT INTO public.backend_key (environment_id,name,prefix,secret_hash,display_suffix,created_by,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id",environment,input.name,issued.prefix,issued.hash.as_slice(),issued.display_suffix,auth.caller,input.expires_at).fetch_one(&mut *tx).await.map_err(ProjectError::db)?;
        audit::record(&mut tx,org,auth.caller,Action::KeyCreated(json!({"environment":input.environment,"scopes":["ingest:write"],"display_suffix":issued.display_suffix,"expires_at":input.expires_at})),row.id).await?;
        let key = views(&mut tx, project, None, Some(row.id))
            .await?
            .pop()
            .ok_or(ProjectError::Unavailable)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(BackendKeyCreated {
            key,
            secret: issued.into_secret(),
        })
    }
    pub async fn revoke_backend_key(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        key: Uuid,
    ) -> Result<(), ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        // Lookup is bound to this project's environments, before step-up or mutation.
        views(&mut tx, project, None, Some(key))
            .await?
            .pop()
            .ok_or(ProjectError::NotFound)?;
        auth.step_up(rule)?;
        let result = sqlx::query!("/*cp:projects_key_revoke*/ UPDATE public.backend_key SET revoked_at=now(),revoke_reason='user' WHERE id=$1 AND revoked_at IS NULL",key).execute(&mut *tx).await.map_err(ProjectError::db)?;
        if result.rows_affected() == 1 {
            audit::record(&mut tx, org, auth.caller, Action::KeyRevoked, key).await?;
        }
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(())
    }
}

async fn views(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: Option<&str>,
    key: Option<Uuid>,
) -> Result<Vec<BackendKeyView>, ProjectError> {
    let environments = sqlx::query!("/*cp:projects_keys_environments*/ SELECT id,kind FROM public.environment WHERE project_id=$1",project).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    let ids: Vec<_> = environments
        .iter()
        .filter(|e| environment.is_none_or(|kind| kind == e.kind))
        .map(|e| e.id)
        .collect();
    let rows = sqlx::query!("/*cp:projects_keys_view*/ SELECT id,environment_id,name,prefix,display_suffix,scopes,created_at,created_by,expires_at,last_used_at,browser_use_seen_at,revoked_at,now() AS server_now FROM public.backend_key WHERE environment_id=ANY($1) AND (id=$2 OR $2 IS NULL) AND ($2 IS NOT NULL OR (revoked_at IS NULL AND (expires_at IS NULL OR expires_at>=now()-interval '30 days')) OR revoked_at>=now()-interval '30 days') ORDER BY (revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())) DESC,created_at DESC,id DESC LIMIT 100",&ids,key).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    let actors: Vec<_> = rows.iter().filter_map(|r| r.created_by).collect();
    let people = sqlx::query!(
        "/*cp:projects_key_actors*/ SELECT id,state,name FROM public.user WHERE id=ANY($1)",
        &actors
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let holds = sqlx::query!("/*cp:projects_key_actor_holds*/ SELECT user_id FROM public.registry_hold WHERE kind='user' AND user_id=ANY($1) AND confirmed_at IS NULL AND voided_at IS NULL",&actors).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    rows.into_iter()
        .map(|r| {
            let created_by = r
                .created_by
                .map(|id| {
                    let user = people
                        .iter()
                        .find(|u| u.id == id)
                        .ok_or(ProjectError::Unavailable)?;
                    let deleted =
                        user.state != "active" || holds.iter().any(|h| h.user_id == Some(id));
                    Ok::<_, ProjectError>(ActorRef {
                        id,
                        name: if deleted { None } else { user.name.clone() },
                        user_deleted: deleted,
                    })
                })
                .transpose()?;
            Ok(BackendKeyView {
                id: r.id,
                environment: environments
                    .iter()
                    .find(|e| e.id == r.environment_id)
                    .ok_or(ProjectError::Unavailable)?
                    .kind
                    .clone(),
                name: r.name.ok_or(ProjectError::Unavailable)?,
                prefix: r.prefix,
                display_suffix: r.display_suffix,
                scopes: r.scopes,
                created_at: r.created_at,
                created_by,
                expires_at: r.expires_at,
                last_used_at: r.last_used_at,
                browser_use_seen_at: r.browser_use_seen_at,
                revoked_at: r.revoked_at,
                // Never-used keys become stale 90 days after issuance.
                unused_90d: unused_90d(
                    r.revoked_at,
                    r.expires_at,
                    r.last_used_at,
                    r.created_at,
                    r.server_now.ok_or(ProjectError::Unavailable)?,
                ),
            })
        })
        .collect()
}

fn unused_90d(
    revoked_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    revoked_at.is_none()
        && expires_at.is_none_or(|expiry| expiry > now)
        && last_used_at.unwrap_or(created_at) <= now - Duration::days(90)
}

fn validate_expiry(
    expires_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), ProjectError> {
    if expires_at.is_some_and(|expiry| expiry <= now) {
        return Err(metrilark_control::project::Validation {
            path: "/expires_at".into(),
            code: "not_in_future",
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unused_boundary_is_inclusive_and_only_active_keys_are_flagged() {
        let now = Utc::now();
        let old = now - Duration::days(90);
        assert!(unused_90d(None, None, None, old, now));
        assert!(!unused_90d(None, None, None, old + Duration::hours(1), now));
        assert!(unused_90d(
            None,
            None,
            Some(now - Duration::days(91)),
            old,
            now
        ));
        assert!(!unused_90d(Some(now), None, None, old, now));
        assert!(!unused_90d(None, Some(now), None, old, now));
    }
    #[test]
    fn expiry_must_be_strictly_after_the_transaction_clock() {
        let now = Utc::now();
        for expiry in [now - Duration::nanoseconds(1), now] {
            assert!(
                matches!(validate_expiry(Some(expiry), now), Err(ProjectError::Validation { path, code: "not_in_future" }) if path == "/expires_at")
            );
        }
        assert!(validate_expiry(Some(now + Duration::nanoseconds(1)), now).is_ok());
        assert!(validate_expiry(None, now).is_ok());
    }
}
