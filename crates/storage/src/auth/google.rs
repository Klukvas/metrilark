//! The link between an account and its Google identity (ADR-0014).
//!
//! Google's answer was checked outside any transaction, so everything it may
//! change is read again here under the user row lock: a flow finished after a
//! recovery, a hold or a sign-out changes nothing.
use super::transaction::{self, SignInMethod, Tx};
use super::{AuthError, NewSession, PgAuth, SessionView, UserView, credentials};
use chrono::{DateTime, Utc};
use metrilark_identity::google::GoogleSubject;
use metrilark_identity::{EmailForms, ExposeSecret, SessionDigest, StoredPassword};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum GoogleError {
    /// The identity opens nothing here; the caller is not told why.
    #[error("google_sign_in_failed")]
    Refused,
    #[error("google_account_conflict")]
    Conflict,
    /// Only a password may do this for the account, or it must have one first.
    #[error("password_required")]
    PasswordRequired,
    #[error(transparent)]
    Auth(#[from] AuthError),
}

/// The password row of an account. `NeverSet` is an account made by Google
/// whose owner has not chosen a password; `Disabled` was locked by failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordState {
    Working,
    Disabled,
    NeverSet,
}

#[derive(Debug, Clone, Copy)]
pub struct SignInMethods {
    pub password: PasswordState,
    pub google_connected_at: Option<DateTime<Utc>>,
}

/// What a password change does with the Google link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoogleLink {
    Remove,
    Keep,
}

/// The session a Google sign-in opens, and the one it replaces.
#[derive(Debug)]
pub struct GoogleLogin<'a> {
    pub new: &'a NewSession,
    pub presented: Option<&'a SessionDigest>,
}

impl PgAuth {
    /// Signs in the account linked to `subject`, or links the one that owns
    /// `mailbox`, an address the caller holds to be proven by Google. `None`
    /// when there is neither.
    pub async fn google_sign_in(
        &self,
        subject: &GoogleSubject,
        mailbox: Option<(&EmailForms, [u8; 32])>,
        login: &GoogleLogin<'_>,
    ) -> Result<Option<SessionView>, GoogleError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = if let Some(id) = linked_user(&mut tx, subject).await? {
            let owner = signed_out_user(&mut tx, id).await?;
            // The link may have gone while this transaction waited for the row.
            if linked_user(&mut tx, subject).await? != Some(id) {
                return Err(GoogleError::Refused);
            }
            owner
        } else {
            let Some((email, notice_mac)) = mailbox else {
                return Ok(None);
            };
            // An account on hold is found here too, and refused below: it must
            // not look like a free address.
            let Some(id) = mailbox_owner(&mut tx, email).await? else {
                return Ok(None);
            };
            let owner = signed_out_user(&mut tx, id).await?;
            if owner.email.canonical() != email.canonical() {
                return Err(GoogleError::Refused);
            }
            if link(&mut tx, owner.id, subject).await? {
                announce(&mut tx, owner.id, "google.linked", notice_mac).await?;
            }
            owner
        };
        let session = open_session(&mut tx, owner, login).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(Some(session))
    }

    /// A new account of a mailbox proven by Google. `None` when the address or
    /// the identity got an account in the meantime: sign in again then.
    /// `placeholder` is the hash of random bytes nobody keeps.
    pub async fn google_register(
        &self,
        subject: &GoogleSubject,
        email: &EmailForms,
        name: Option<&str>,
        placeholder: &StoredPassword,
        login: &GoogleLogin<'_>,
    ) -> Result<Option<SessionView>, GoogleError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let user = super::tokens::insert_user(&mut tx, email.raw(), email.canonical(), name);
        let Some(id) = user.await? else {
            return Ok(None);
        };
        let kid = i16::try_from(placeholder.pepper_kid).map_err(|_| AuthError::InvalidInput)?;
        // Disabled at the moment of its creation: `password_state` reads that
        // as "never set".
        sqlx::query!("/*cp:auth_password_insert_unset*/ INSERT INTO public.authenticator (user_id,kind,secret,pepper_kid,disabled_at) VALUES ($1,'password',$2,$3,now())",id,placeholder.phc.expose_secret(),kid).execute(&mut *tx).await.map_err(AuthError::db)?;
        match link(&mut tx, id, subject).await {
            Ok(_) => {}
            Err(GoogleError::Conflict) => return Ok(None),
            Err(error) => return Err(error),
        }
        transaction::event(&mut tx, id, "google.linked").await?;
        let owner = signed_out_user(&mut tx, id).await?;
        let session = open_session(&mut tx, owner, login).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(Some(session))
    }

    pub async fn google_link(
        &self,
        digest: &SessionDigest,
        subject: &GoogleSubject,
        notice_mac: [u8; 32],
    ) -> Result<(), GoogleError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = bound_session(&mut tx, digest, true).await?;
        if link(&mut tx, owner.id, subject).await? {
            announce(&mut tx, owner.id, "google.linked", notice_mac).await?;
        }
        tx.commit().await.map_err(AuthError::db)?;
        Ok(())
    }

    /// Only for an account that never had a password. A password, working or
    /// locked by failures, is the stronger proof and is never bypassed.
    pub async fn google_reauthenticate(
        &self,
        digest: &SessionDigest,
        subject: &GoogleSubject,
    ) -> Result<(), GoogleError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = bound_session(&mut tx, digest, false).await?;
        if linked_user(&mut tx, subject).await? != Some(owner.id) {
            return Err(GoogleError::Refused);
        }
        if password_state(&mut tx, owner.id).await? != PasswordState::NeverSet {
            return Err(GoogleError::PasswordRequired);
        }
        credentials::mark_reauthenticated(&mut tx, owner.id, digest).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(())
    }

    /// Ends the other sessions, which Google may have opened. Read tokens stay:
    /// they were issued after a step-up and are revoked one by one.
    pub async fn google_disconnect(
        &self,
        digest: &SessionDigest,
        notice_mac: [u8; 32],
    ) -> Result<(), GoogleError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, true).await?;
        if connected_at(&mut tx, owner.id).await?.is_none() {
            return Err(AuthError::NotFound.into());
        }
        if password_state(&mut tx, owner.id).await? != PasswordState::Working {
            return Err(GoogleError::PasswordRequired);
        }
        unlink(&mut tx, owner.id, notice_mac).await?;
        let current = sqlx::query!("/*cp:auth_session_public_id*/ SELECT public_id FROM public.auth_session WHERE id_hash=$1",digest.as_bytes().as_slice()).fetch_one(&mut *tx).await.map_err(AuthError::db)?;
        sqlx::query!("/*cp:auth_sessions_revoke_others*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='user' WHERE user_id=$1 AND public_id<>$2 AND revoked_at IS NULL",owner.id,current.public_id).execute(&mut *tx).await.map_err(AuthError::db)?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(())
    }

    pub async fn sign_in_methods(&self, user: Uuid) -> Result<SignInMethods, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let methods = SignInMethods {
            password: password_state(&mut tx, user).await?,
            google_connected_at: connected_at(&mut tx, user).await?,
        };
        tx.commit().await.map_err(AuthError::db)?;
        Ok(methods)
    }
}

/// Removes the link, if there is one, with its event and letter.
pub(crate) async fn unlink(
    tx: &mut Tx<'_>,
    user: Uuid,
    notice_mac: [u8; 32],
) -> Result<(), AuthError> {
    let removed = sqlx::query!("/*cp:auth_identity_delete*/ DELETE FROM public.user_identity WHERE user_id=$1 AND provider='google'",user).execute(&mut **tx).await.map_err(AuthError::db)?.rows_affected();
    if removed > 0 {
        announce(tx, user, "google.unlinked", notice_mac).await?;
    }
    Ok(())
}

/// No column says "never set": a password row made by `google_register` is
/// disabled at its own creation and untouched since. A lockout disables later,
/// and every password anyone sets moves `updated_at`.
pub(crate) async fn password_state(
    tx: &mut Tx<'_>,
    user: Uuid,
) -> Result<PasswordState, AuthError> {
    let row = sqlx::query!("/*cp:auth_password_state*/ SELECT disabled_at,created_at,updated_at FROM public.authenticator WHERE user_id=$1 AND kind='password'",user).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    Ok(match row {
        Some(row) if row.disabled_at.is_none() => PasswordState::Working,
        Some(row)
            if row.disabled_at == Some(row.created_at) && row.updated_at == row.created_at =>
        {
            PasswordState::NeverSet
        }
        _ => PasswordState::Disabled,
    })
}

async fn linked_user(tx: &mut Tx<'_>, subject: &GoogleSubject) -> Result<Option<Uuid>, AuthError> {
    Ok(sqlx::query!("/*cp:auth_identity_owner*/ SELECT user_id FROM public.user_identity WHERE provider='google' AND subject=$1",subject.expose()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.map(|row| row.user_id))
}

async fn connected_at(tx: &mut Tx<'_>, user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError> {
    Ok(sqlx::query!("/*cp:auth_identity_connected*/ SELECT created_at FROM public.user_identity WHERE user_id=$1 AND provider='google'",user).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.map(|row| row.created_at))
}

async fn mailbox_owner(tx: &mut Tx<'_>, email: &EmailForms) -> Result<Option<Uuid>, AuthError> {
    Ok(sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.map(|row| row.id))
}

/// `true` for a new link, `false` when this very link existed. Either side
/// being taken by another is a conflict. The caller holds the user row, so only
/// the subject can still be taken meanwhile, by another account.
async fn link(tx: &mut Tx<'_>, user: Uuid, subject: &GoogleSubject) -> Result<bool, GoogleError> {
    if let Some(owner) = linked_user(tx, subject).await? {
        return if owner == user {
            Ok(false)
        } else {
            Err(GoogleError::Conflict)
        };
    }
    if connected_at(tx, user).await?.is_some() {
        return Err(GoogleError::Conflict);
    }
    let inserted = sqlx::query!("/*cp:auth_identity_insert*/ INSERT INTO public.user_identity (user_id,provider,subject) VALUES ($1,'google',$2) ON CONFLICT (provider,subject) DO NOTHING",user,subject.expose()).execute(&mut **tx).await.map_err(AuthError::db)?.rows_affected();
    if inserted == 0 {
        return Err(GoogleError::Conflict);
    }
    Ok(true)
}

async fn announce(
    tx: &mut Tx<'_>,
    user: Uuid,
    kind: &str,
    notice_mac: [u8; 32],
) -> Result<(), AuthError> {
    transaction::event(tx, user, kind).await?;
    transaction::notify(tx, user, kind, notice_mac).await
}

/// Locks the user row. There is no session yet, so a held or deleted account
/// answers like any identity that opens nothing.
async fn signed_out_user(tx: &mut Tx<'_>, id: Uuid) -> Result<UserView, GoogleError> {
    transaction::user(tx, id).await.map_err(refused)
}

/// The session a link or a step-up was started from, alive right now.
async fn bound_session(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    step_up: bool,
) -> Result<UserView, GoogleError> {
    transaction::session_locked(tx, digest, step_up)
        .await
        .map_err(refused)
}

fn refused(error: AuthError) -> GoogleError {
    match error {
        AuthError::Unauthorized => GoogleError::Refused,
        error => error.into(),
    }
}

async fn open_session(
    tx: &mut Tx<'_>,
    owner: UserView,
    login: &GoogleLogin<'_>,
) -> Result<SessionView, AuthError> {
    transaction::event(tx, owner.id, "login.succeeded").await?;
    if let Some(digest) = login.presented {
        credentials::rotate_presented(tx, owner.id, digest).await?;
    }
    transaction::create_session(tx, owner, login.new, SignInMethod::Google).await
}
