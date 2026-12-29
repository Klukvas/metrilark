use super::{AuthError, NewSession, SessionView, UserView};
use chrono::{DateTime, Utc};
use metrilark_identity::{EmailForms, SessionDigest};
use uuid::Uuid;

/// What proved the user when the session began (`auth_session.amr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignInMethod {
    Password,
    Google,
}
impl SignInMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Google => "google",
        }
    }
    /// The method a stored session began with.
    pub(crate) fn of(amr: &[String]) -> Self {
        if amr.iter().any(|method| method == Self::Google.as_str()) {
            Self::Google
        } else {
            Self::Password
        }
    }
}

pub(crate) type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

pub(crate) async fn user(tx: &mut Tx<'_>, id: Uuid) -> Result<UserView, AuthError> {
    let row=sqlx::query!("/*cp:auth_user_lock*/ SELECT id,email,name,created_at,authz_version,state,trial_used_at,email_change_seq FROM public.user WHERE id=$1 FOR UPDATE",id)
        .fetch_optional(&mut **tx).await.map_err(AuthError::db)?.ok_or(AuthError::Unauthorized)?;
    if row.state != "active" || held(tx, id).await? {
        return Err(AuthError::Unauthorized);
    }
    Ok(UserView {
        id: row.id,
        email: EmailForms::parse(row.email.as_deref().ok_or(AuthError::Unauthorized)?)
            .map_err(|_| AuthError::stored())?,
        name: row.name,
        created_at: row.created_at,
        authz_version: row.authz_version,
        trial_available: row.trial_used_at.is_none(),
        email_change_pending: email_change_pending(tx, row.id, row.email_change_seq).await?,
    })
}
// Accepted requests remain observable regardless of delivery or token issuance.
// One hour from acceptance for every delivery outcome (консилиум 1-17Б-2).
pub(crate) async fn email_change_pending(
    tx: &mut Tx<'_>,
    id: Uuid,
    seq: i64,
) -> Result<bool, AuthError> {
    Ok(sqlx::query!("/*cp:auth_email_change_pending*/ SELECT id FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.confirm' AND email_change_seq=$2 AND created_at+interval '1 hour'>now() LIMIT 1", id, seq)
        .fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_some())
}

pub(crate) async fn held(tx: &mut Tx<'_>, id: Uuid) -> Result<bool, AuthError> {
    held_nullable(tx, Some(id)).await
}
pub(crate) async fn held_nullable(tx: &mut Tx<'_>, id: Option<Uuid>) -> Result<bool, AuthError> {
    Ok(!sqlx::query!("/*cp:auth_hold_lookup*/ SELECT user_id FROM public.registry_hold WHERE kind='user' AND user_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",id).fetch_all(&mut **tx).await.map_err(AuthError::db)?.is_empty())
}
pub(crate) async fn session_locked(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    stepup: bool,
) -> Result<UserView, AuthError> {
    let row=sqlx::query!("/*cp:auth_session_lookup*/ SELECT user_id FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.ok_or(AuthError::Unauthorized)?;
    let owner = user(tx, row.user_id).await?;
    let row=sqlx::query!("/*cp:auth_session_lock*/ SELECT reauth_at,now() AS server_now FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now() FOR UPDATE",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.ok_or(AuthError::Unauthorized)?;
    if stepup
        && row.reauth_at + chrono::Duration::minutes(10)
            <= row.server_now.ok_or(AuthError::Unavailable)?
    {
        return Err(AuthError::ReauthenticationRequired);
    }
    Ok(owner)
}
pub(crate) async fn create_session(
    tx: &mut Tx<'_>,
    owner: UserView,
    new: &NewSession,
    method: SignInMethod,
) -> Result<SessionView, AuthError> {
    if new.device_label.chars().count() > 64 || new.device_label.chars().any(char::is_control) {
        return Err(AuthError::InvalidInput);
    }
    let amr = [method.as_str().to_owned()];
    let row=sqlx::query!("/*cp:auth_session_insert*/ INSERT INTO public.auth_session (id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '7 days',now()+interval '30 days',to_timestamp(0),$4,$3) RETURNING public_id,created_at,idle_expires_at,absolute_expires_at",new.digest.as_bytes().as_slice(),owner.id,new.device_label,&amr[..]).fetch_one(&mut **tx).await.map_err(AuthError::db)?;
    Ok(SessionView {
        user: owner,
        public_id: row.public_id,
        created_at: row.created_at,
        idle_expires_at: row.idle_expires_at,
        absolute_expires_at: row.absolute_expires_at,
        reauthenticated_until: None,
    })
}
pub(crate) async fn event(tx: &mut Tx<'_>, user_id: Uuid, action: &str) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_event_insert*/ INSERT INTO public.account_event (user_id,action,hour_utc) VALUES ($1,$2,date_trunc('hour',now()))",user_id,action).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
/// Everything that reads on the user's behalf ends together: sessions, and
/// their read tokens in every organization (ADR-0013). The caller holds the
/// user row, so no token is issued in between.
pub(crate) async fn revoke_all(tx: &mut Tx<'_>, id: Uuid, reason: &str) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_read_tokens_revoke_all*/ UPDATE public.api_read_token SET revoked_at=now(),revoke_reason=$2 WHERE user_id=$1 AND revoked_at IS NULL",id,reason).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!("/*cp:auth_sessions_revoke_all*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason=$2 WHERE user_id=$1 AND revoked_at IS NULL",id,reason).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
pub(crate) async fn invalidate_tokens(tx: &mut Tx<'_>, id: Uuid) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_tokens_invalidate*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE user_id=$1 AND consumed_at IS NULL",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
pub(crate) async fn notify(
    tx: &mut Tx<'_>,
    id: Uuid,
    kind: &str,
    mac: [u8; 32],
) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_notice_insert*/ INSERT INTO public.notification_outbox (kind,user_id,recipient_limit_hmac) VALUES ($1,$2,$3)",kind,id,mac.as_slice()).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
pub(crate) async fn lock_budget(
    tx: &mut Tx<'_>,
    key: &[u8; 32],
    namespace: i32,
) -> Result<(), AuthError> {
    let bucket = i32::from_be_bytes(key[..4].try_into().map_err(|_| AuthError::InvalidInput)?);
    sqlx::query!(
        "/*cp:auth_budget_lock*/ SELECT pg_advisory_xact_lock($1,$2)",
        namespace,
        bucket
    )
    .execute(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    Ok(())
}
/// The end of a step-up made at `at`, if it is still fresh at `server_now`.
/// Both moments are the database's: `reauth_at` is written with its
/// `now()`, so the API host's clock, which may run ahead of it, never
/// shortens or cancels a step-up (as in `session_locked`).
pub(crate) fn fresh_until(at: DateTime<Utc>, server_now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let until = at + chrono::Duration::minutes(10);
    (until > server_now).then_some(until)
}

pub(crate) async fn now(tx: &mut Tx<'_>) -> Result<DateTime<Utc>, AuthError> {
    sqlx::query!("/*cp:auth_clock*/ SELECT now() AS server_now")
        .fetch_one(&mut **tx)
        .await
        .map_err(AuthError::db)?
        .server_now
        .ok_or(AuthError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::fresh_until;
    use chrono::{Duration, Utc};

    #[test]
    fn step_up_freshness_is_judged_on_the_database_clock() {
        // A database clock an hour behind the host's: the step-up it just
        // wrote is fresh for ten minutes of its own time.
        let at = Utc::now() - Duration::hours(1);
        let until = at + Duration::minutes(10);
        assert_eq!(fresh_until(at, at), Some(until));
        assert_eq!(
            fresh_until(at, until - Duration::milliseconds(1)),
            Some(until)
        );
        assert_eq!(fresh_until(at, until), None);
    }
}
