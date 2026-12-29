use super::google::{self, GoogleLink, PasswordState};
use super::transaction::{self, SignInMethod, Tx};
use super::{AuthError, NewSession, PasswordCandidate, PgAuth, SessionView};
use metrilark_identity::{EmailForms, ExposeSecret, SecretString, SessionDigest, StoredPassword};

impl PgAuth {
    pub async fn password_candidate(
        &self,
        email: &EmailForms,
    ) -> Result<Option<PasswordCandidate>, AuthError> {
        #[cfg(feature = "test-hooks")]
        let _phase = self.timing.phase("credentials");
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let row=sqlx::query!("/*cp:auth_candidate_user*/ SELECT id,now() AS server_now FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        let user_id = row.as_ref().map(|row| row.id);
        // NULL uses the same query forms and round trips for an unknown address.
        // No sentinel user and no persistence for that address are introduced.
        if transaction::held_nullable(&mut tx, user_id).await? {
            return Ok(None);
        }
        let credential=sqlx::query!("/*cp:auth_candidate_password*/ SELECT id,secret,pepper_kid,updated_at FROM public.authenticator WHERE user_id=$1 AND kind='password' AND disabled_at IS NULL",user_id).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        let Some(row) = row else { return Ok(None) };
        let observed_at = row.server_now.ok_or(AuthError::Unavailable)?;
        Ok(credential.map(|p| PasswordCandidate {
            user_id: row.id,
            authenticator_id: p.id,
            updated_at: p.updated_at,
            observed_at,
            password: StoredPassword {
                phc: SecretString::from(p.secret),
                pepper_kid: p.pepper_kid as u32,
            },
        }))
    }
    pub async fn finish_login(
        &self,
        candidate: &PasswordCandidate,
        verified: bool,
        rehash: Option<&StoredPassword>,
        new: &NewSession,
        presented: Option<&SessionDigest>,
        limit_mac: [u8; 32],
    ) -> Result<Option<SessionView>, AuthError> {
        if !verified {
            self.record_login_failure(candidate, limit_mac).await?;
            return Ok(None);
        }
        #[cfg(feature = "test-hooks")]
        let begin = self.timing.phase("finish_begin");
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        #[cfg(feature = "test-hooks")]
        drop(begin);
        #[cfg(feature = "test-hooks")]
        let reads = self.timing.phase("finish_reads");
        let owner = transaction::user(&mut tx, candidate.user_id).await?;
        if !credential_matches(&mut tx, candidate).await? {
            return Ok(None);
        }
        #[cfg(feature = "test-hooks")]
        drop(reads);
        success(&mut tx, candidate, rehash).await?;
        transaction::event(&mut tx, owner.id, "login.succeeded").await?;
        if let Some(digest) = presented {
            rotate_presented(&mut tx, owner.id, digest).await?;
        }
        let session =
            transaction::create_session(&mut tx, owner, new, SignInMethod::Password).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(Some(session))
    }
    /// The same snapshot checks, locks and durable commit as a synchronous
    /// failed login. Only the API's scheduling of this transaction changes.
    pub async fn record_login_failure(
        &self,
        candidate: &PasswordCandidate,
        limit_mac: [u8; 32],
    ) -> Result<(), AuthError> {
        #[cfg(feature = "test-hooks")]
        let begin = self.timing.phase("finish_begin");
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        #[cfg(feature = "test-hooks")]
        drop(begin);
        #[cfg(feature = "test-hooks")]
        let reads = self.timing.phase("finish_reads");
        let _owner = transaction::user(&mut tx, candidate.user_id).await?;
        if !credential_matches(&mut tx, candidate).await? {
            return Ok(());
        }
        #[cfg(feature = "test-hooks")]
        drop(reads);
        #[cfg(feature = "test-hooks")]
        let writes = self.timing.phase("failure_queries");
        failure(&mut tx, candidate, "login.failed", limit_mac).await?;
        #[cfg(feature = "test-hooks")]
        drop(writes);
        #[cfg(feature = "test-hooks")]
        let _commit = self.timing.phase("commit");
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn reauthenticate(
        &self,
        digest: &SessionDigest,
        candidate: &PasswordCandidate,
        verified: bool,
        rehash: Option<&StoredPassword>,
        limit_mac: [u8; 32],
    ) -> Result<bool, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, false).await?;
        if owner.id != candidate.user_id || !credential_matches(&mut tx, candidate).await? {
            return Ok(false);
        }
        if !verified {
            failure(&mut tx, candidate, "reauth.failed", limit_mac).await?;
            tx.commit().await.map_err(AuthError::db)?;
            return Ok(false);
        }
        success(&mut tx, candidate, rehash).await?;
        mark_reauthenticated(&mut tx, owner.id, digest).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(true)
    }
    /// A changed password also drops the Google link unless the user asks to
    /// keep it: whoever held the account before may have added it (ADR-0014).
    /// The first password of an account made by Google adds a way in and
    /// takes none away.
    pub async fn change_password(
        &self,
        digest: &SessionDigest,
        password: &StoredPassword,
        new: &NewSession,
        limit_mac: [u8; 32],
        link: GoogleLink,
    ) -> Result<SessionView, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, true).await?;
        let first = google::password_state(&mut tx, owner.id).await? == PasswordState::NeverSet;
        if link == GoogleLink::Remove && !first {
            google::unlink(&mut tx, owner.id, limit_mac).await?;
        }
        replace_password(&mut tx, owner.id, password).await?;
        transaction::invalidate_tokens(&mut tx, owner.id).await?;
        // Invalidating tokens alone does not cancel an accepted email request.
        // Re-read its request window, independent of token invalidation.
        let owner = transaction::user(&mut tx, owner.id).await?;
        transaction::revoke_all(&mut tx, owner.id, "password_changed").await?;
        transaction::event(&mut tx, owner.id, "password.changed").await?;
        transaction::notify(&mut tx, owner.id, "password.changed", limit_mac).await?;
        let session =
            transaction::create_session(&mut tx, owner, new, SignInMethod::Password).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(session)
    }
}
/// The browser's earlier session of the same user ends when it signs in again.
pub(crate) async fn rotate_presented(
    tx: &mut Tx<'_>,
    user: uuid::Uuid,
    digest: &SessionDigest,
) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_login_rotate*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='login' WHERE id_hash=$1 AND user_id=$2 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice(),user).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
pub(crate) async fn mark_reauthenticated(
    tx: &mut Tx<'_>,
    user: uuid::Uuid,
    digest: &SessionDigest,
) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_session_reauthenticate*/ UPDATE public.auth_session SET reauth_at=now() WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice()).execute(&mut **tx).await.map_err(AuthError::db)?;
    transaction::event(tx, user, "reauth.succeeded").await
}
async fn credential_matches(
    tx: &mut Tx<'_>,
    candidate: &PasswordCandidate,
) -> Result<bool, AuthError> {
    let row=sqlx::query!("/*cp:auth_password_snapshot*/ SELECT id,secret,pepper_kid,updated_at FROM public.authenticator WHERE user_id=$1 AND kind='password' AND disabled_at IS NULL FOR UPDATE",candidate.user_id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    Ok(row.is_some_and(|row| {
        row.id == candidate.authenticator_id
            && row.updated_at == candidate.updated_at
            && row.secret == candidate.password.phc.expose_secret()
            && row.pepper_kid as u32 == candidate.password.pepper_kid
    }))
}
async fn success(
    tx: &mut Tx<'_>,
    candidate: &PasswordCandidate,
    rehash: Option<&StoredPassword>,
) -> Result<(), AuthError> {
    sqlx::query!(
        "/*cp:auth_failed_reset*/ UPDATE public.user SET failed_streak=0 WHERE id=$1",
        candidate.user_id
    )
    .execute(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    if let Some(password) = rehash {
        replace_password(tx, candidate.user_id, password).await?;
    }
    Ok(())
}
pub(crate) async fn replace_password(
    tx: &mut Tx<'_>,
    id: uuid::Uuid,
    password: &StoredPassword,
) -> Result<(), AuthError> {
    let kid = i16::try_from(password.pepper_kid).map_err(|_| AuthError::InvalidInput)?;
    sqlx::query!("/*cp:auth_password_replace*/ UPDATE public.authenticator SET secret=$2,pepper_kid=$3,disabled_at=NULL,updated_at=now() WHERE user_id=$1 AND kind='password'",id,password.phc.expose_secret(),kid).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!(
        "/*cp:auth_failed_reset*/ UPDATE public.user SET failed_streak=0 WHERE id=$1",
        id
    )
    .execute(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    Ok(())
}
async fn failure(
    tx: &mut Tx<'_>,
    candidate: &PasswordCandidate,
    action: &str,
    limit_mac: [u8; 32],
) -> Result<(), AuthError> {
    let id = candidate.user_id;
    // Under the user lock, a separate READ COMMITTED statement sees completed
    // resets newer than this attempt, including revoked sessions. A success
    // whose transaction began before the attempt can still leave a streak of 1.
    let reset=sqlx::query!("/*cp:auth_failure_success_since*/ SELECT public_id FROM public.auth_session WHERE user_id=$1 AND (created_at>$2 OR reauth_at>$2) LIMIT 1",id,candidate.observed_at).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    let row = if reset.is_none() {
        Some(sqlx::query!("/*cp:auth_failure_increment*/ UPDATE public.user SET failed_streak=least(failed_streak+1,100) WHERE id=$1 RETURNING failed_streak",id).fetch_one(&mut **tx).await.map_err(AuthError::db)?)
    } else {
        None
    };
    sqlx::query!("/*cp:auth_failure_aggregate*/ INSERT INTO public.account_event (user_id,action,hour_utc) VALUES ($1,$2,date_trunc('hour',now())) ON CONFLICT (user_id,action,hour_utc) WHERE action IN ('login.failed','reauth.failed') DO UPDATE SET count=account_event.count+1,last_at=now()",id,action).execute(&mut **tx).await.map_err(AuthError::db)?;
    if row.is_some_and(|row| row.failed_streak >= 100) {
        let disabled=sqlx::query!("/*cp:auth_password_disable*/ UPDATE public.authenticator SET disabled_at=now() WHERE user_id=$1 AND kind='password' AND disabled_at IS NULL",id).execute(&mut **tx).await.map_err(AuthError::db)?.rows_affected();
        if disabled > 0 {
            transaction::event(tx, id, "password.disabled").await?;
            transaction::notify(tx, id, "password.disabled", limit_mac).await?;
        }
    }
    Ok(())
}
