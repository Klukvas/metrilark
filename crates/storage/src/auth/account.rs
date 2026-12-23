use super::transaction;
use super::{AuthError, PgAuth, SecurityEvent, SessionItem, SessionView, UserView};
use chrono::{DateTime, Utc};
use metrilark_identity::{EmailForms, SessionDigest};
use uuid::Uuid;
impl PgAuth {
    pub async fn session(
        &self,
        digest: &SessionDigest,
        touch: bool,
    ) -> Result<Option<SessionView>, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let row=sqlx::query!("/*cp:auth_session_view*/ SELECT public.auth_session.public_id,public.auth_session.user_id,public.auth_session.created_at,public.auth_session.idle_expires_at,public.auth_session.absolute_expires_at,public.auth_session.reauth_at,public.user.email,public.user.name,public.user.created_at AS user_created_at,public.user.authz_version,public.user.trial_used_at,public.user.email_change_seq FROM public.auth_session JOIN public.user ON public.user.id=public.auth_session.user_id LEFT JOIN public.registry_hold ON public.registry_hold.user_id=public.user.id AND public.registry_hold.kind='user' AND public.registry_hold.confirmed_at IS NULL AND public.registry_hold.voided_at IS NULL WHERE public.auth_session.id_hash=$1 AND public.auth_session.revoked_at IS NULL AND public.auth_session.idle_expires_at>now() AND public.auth_session.absolute_expires_at>now() AND public.user.state='active' AND public.registry_hold.user_id IS NULL",digest.as_bytes().as_slice()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        let Some(row) = row else { return Ok(None) };
        let user = UserView {
            id: row.user_id,
            email: EmailForms::parse(row.email.as_deref().ok_or(AuthError::Unavailable)?)
                .map_err(|_| AuthError::stored())?,
            name: row.name,
            created_at: row.user_created_at,
            authz_version: row.authz_version,
            trial_available: row.trial_used_at.is_none(),
            email_change_pending: transaction::email_change_pending(
                &mut tx,
                row.user_id,
                row.email_change_seq,
            )
            .await?,
        };
        if touch {
            sqlx::query!("/*cp:auth_session_touch*/ UPDATE public.auth_session SET last_seen_at=now(),idle_expires_at=least(now()+interval '7 days',absolute_expires_at) WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now() AND last_seen_at<now()-interval '1 hour'",digest.as_bytes().as_slice()).execute(&mut *tx).await.map_err(AuthError::db)?;
        }
        // Freshness on the clock that wrote `reauth_at`: this transaction's.
        let server_now = transaction::now(&mut tx).await?;
        let result = SessionView {
            user,
            public_id: row.public_id,
            created_at: row.created_at,
            idle_expires_at: row.idle_expires_at,
            absolute_expires_at: row.absolute_expires_at,
            reauthenticated_until: transaction::fresh_until(row.reauth_at, server_now),
        };
        tx.commit().await.map_err(AuthError::db)?;
        Ok(Some(result))
    }
    pub async fn update_name(
        &self,
        digest: &SessionDigest,
        name: Option<&str>,
    ) -> Result<UserView, AuthError> {
        if name.is_some_and(|n| {
            n.is_empty() || n.chars().count() > 100 || n.chars().any(char::is_control)
        }) {
            return Err(AuthError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let mut owner = transaction::session_locked(&mut tx, digest, false).await?;
        sqlx::query!(
            "/*cp:auth_name_update*/ UPDATE public.user SET name=$2 WHERE id=$1",
            owner.id,
            name
        )
        .execute(&mut *tx)
        .await
        .map_err(AuthError::db)?;
        owner.name = name.map(str::to_owned);
        tx.commit().await.map_err(AuthError::db)?;
        Ok(owner)
    }
    pub async fn logout(&self, digest: &SessionDigest) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, false).await?;
        sqlx::query!("/*cp:auth_logout*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='logout' WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice()).execute(&mut *tx).await.map_err(AuthError::db)?;
        transaction::event(&mut tx, owner.id, "logout").await?;
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn sessions(&self, digest: &SessionDigest) -> Result<Vec<SessionItem>, AuthError> {
        let current = self
            .session(digest, false)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        let rows=sqlx::query!("/*cp:auth_sessions_list*/ SELECT public_id,device_label,created_at,last_seen_at FROM public.auth_session WHERE user_id=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now() ORDER BY created_at DESC,public_id DESC LIMIT 100",current.user.id).fetch_all(&self.pool).await.map_err(AuthError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| SessionItem {
                public_id: r.public_id,
                device_label: r.device_label,
                created_at: r.created_at,
                last_active_on: r.last_seen_at.date_naive(),
                current: r.public_id == current.public_id,
            })
            .collect())
    }
    pub async fn revoke_session(&self, digest: &SessionDigest, id: Uuid) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, false).await?;
        let n=sqlx::query!("/*cp:auth_session_revoke_public*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='user' WHERE user_id=$1 AND public_id=$2 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",owner.id,id).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        if n == 0 {
            return Err(AuthError::NotFound);
        }
        transaction::event(&mut tx, owner.id, "session.revoked").await?;
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn revoke_others(&self, digest: &SessionDigest) -> Result<(), AuthError> {
        let current = self
            .session(digest, false)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, false).await?;
        sqlx::query!("/*cp:auth_sessions_revoke_others*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='user' WHERE user_id=$1 AND public_id<>$2 AND revoked_at IS NULL",owner.id,current.public_id).execute(&mut *tx).await.map_err(AuthError::db)?;
        transaction::event(&mut tx, owner.id, "sessions.revoked_others").await?;
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn security_events(
        &self,
        digest: &SessionDigest,
        cursor: Option<(DateTime<Utc>, Uuid)>,
        limit: u32,
    ) -> Result<Vec<SecurityEvent>, AuthError> {
        let current = self
            .session(digest, false)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        let before = cursor.map(|c| c.0).unwrap_or(DateTime::<Utc>::MAX_UTC);
        let before_id = cursor.map(|c| c.1).unwrap_or(Uuid::max());
        let rows=sqlx::query!("/*cp:auth_security_events*/ SELECT id,at,action,count,first_at,last_at FROM public.account_event WHERE user_id=$1 AND (at,id)<($2,$3) ORDER BY at DESC,id DESC LIMIT $4",current.user.id,before,before_id,i64::from(limit.clamp(1,101))).fetch_all(&self.pool).await.map_err(AuthError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| SecurityEvent {
                id: r.id,
                at: r.at,
                kind: r.action,
                device_label: None,
                count: r.count,
                first_at: r.first_at,
                last_at: r.last_at,
            })
            .collect())
    }
}
