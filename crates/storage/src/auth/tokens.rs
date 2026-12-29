use super::transaction::{self, SignInMethod, Tx};
use super::{AuthError, NewSession, PgAuth, SessionView, TokenKind};
use metrilark_identity::{EmailForms, ExposeSecret, SessionDigest, StoredPassword, TokenDigest};
use sqlx::Acquire;
use uuid::Uuid;

struct Token {
    user_id: Option<Uuid>,
    registration_request_id: Option<Uuid>,
    new_email: Option<String>,
    email_change_seq: Option<i64>,
}
impl PgAuth {
    pub async fn preflight(
        &self,
        digest: &TokenDigest,
        kind: TokenKind,
    ) -> Result<Option<EmailForms>, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let token = match lookup(&mut tx, digest, kind).await {
            Ok(t) => t,
            Err(AuthError::TokenInvalid) => return Ok(None),
            Err(e) => return Err(e),
        };
        if kind == TokenKind::Registration {
            let id = token
                .registration_request_id
                .ok_or(AuthError::TokenInvalid)?;
            let row=sqlx::query!("/*cp:auth_registration_preflight*/ SELECT email FROM public.registration_request WHERE id=$1 AND expires_at>now()",id).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
            return row
                .and_then(|r| r.email)
                .map(|email| EmailForms::parse(&email).map_err(|_| AuthError::stored()))
                .transpose();
        }
        let id = token.user_id.ok_or(AuthError::TokenInvalid)?;
        let owner = match transaction::user(&mut tx, id).await {
            Ok(owner) => owner,
            Err(AuthError::Unauthorized) => return Ok(None),
            Err(e) => return Err(e),
        };
        if kind == TokenKind::EmailChange {
            let seq = sqlx::query!(
                "/*cp:auth_email_seq_read*/ SELECT email_change_seq FROM public.user WHERE id=$1",
                id
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(AuthError::db)?
            .email_change_seq;
            if token.email_change_seq != Some(seq) {
                return Ok(None);
            }
        }
        Ok(Some(owner.email))
    }
    pub async fn confirm_registration(
        &self,
        digest: &TokenDigest,
        password: &StoredPassword,
        name: Option<&str>,
        new: &NewSession,
    ) -> Result<SessionView, AuthError> {
        if name.is_some_and(|s| {
            s.is_empty() || s.chars().count() > 100 || s.chars().any(char::is_control)
        }) {
            return Err(AuthError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let token = lookup(&mut tx, digest, TokenKind::Registration).await?;
        let request = token
            .registration_request_id
            .ok_or(AuthError::TokenInvalid)?;
        let row=sqlx::query!("/*cp:auth_registration_lock*/ SELECT email,email_canonical FROM public.registration_request WHERE id=$1 AND expires_at>now() FOR UPDATE",request).fetch_optional(&mut *tx).await.map_err(AuthError::db)?.ok_or(AuthError::TokenInvalid)?;
        let email = row.email.ok_or(AuthError::TokenInvalid)?;
        let canonical = row.email_canonical.ok_or(AuthError::TokenInvalid)?;
        consume(&mut tx, digest, TokenKind::Registration).await?;
        let Some(id) = new_user(&mut tx, &email, &canonical, name, password).await? else {
            scrub_registration(&mut tx, request).await?;
            tx.commit().await.map_err(AuthError::db)?;
            return Err(AuthError::AlreadyExists);
        };
        scrub_registration(&mut tx, request).await?;
        let owner = transaction::user(&mut tx, id).await?;
        transaction::event(&mut tx, owner.id, "login.succeeded").await?;
        let session =
            transaction::create_session(&mut tx, owner, new, SignInMethod::Password).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(session)
    }
    pub async fn confirm_recovery(
        &self,
        digest: &TokenDigest,
        password: &StoredPassword,
        new: &NewSession,
        mac: [u8; 32],
    ) -> Result<SessionView, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let token = lookup(&mut tx, digest, TokenKind::Recovery).await?;
        let owner =
            transaction::user(&mut tx, token.user_id.ok_or(AuthError::TokenInvalid)?).await?;
        consume(&mut tx, digest, TokenKind::Recovery).await?;
        super::credentials::replace_password(&mut tx, owner.id, password).await?;
        transaction::invalidate_tokens(&mut tx, owner.id).await?;
        let owner = super::UserView {
            email_change_pending: false,
            ..owner
        };
        super::requests::cancel_email(&mut tx, owner.id).await?;
        transaction::revoke_all(&mut tx, owner.id, "recovery").await?;
        // The database drops the link on `recovery.completed` whichever binary
        // writes it (ADR-0014); here it also leaves an event and a letter.
        super::google::unlink(&mut tx, owner.id, mac).await?;
        transaction::event(&mut tx, owner.id, "recovery.completed").await?;
        transaction::notify(&mut tx, owner.id, "password.changed", mac).await?;
        let session =
            transaction::create_session(&mut tx, owner, new, SignInMethod::Password).await?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(session)
    }
    pub async fn confirm_email_change(
        &self,
        digest: &TokenDigest,
        caller: Option<&SessionDigest>,
        new: &NewSession,
        old_mac: [u8; 32],
    ) -> Result<Option<SessionView>, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let preliminary = lookup(&mut tx, digest, TokenKind::EmailChange).await?;
        let id = preliminary.user_id.ok_or(AuthError::TokenInvalid)?;
        let owner = transaction::user(&mut tx, id).await?;
        let token = lookup(&mut tx, digest, TokenKind::EmailChange).await?;
        let seq = sqlx::query!(
            "/*cp:auth_email_seq_read*/ SELECT email_change_seq FROM public.user WHERE id=$1",
            id
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(AuthError::db)?
        .email_change_seq;
        if token.email_change_seq != Some(seq) {
            return Err(AuthError::TokenInvalid);
        }
        let email = EmailForms::parse(token.new_email.as_deref().ok_or(AuthError::TokenInvalid)?)
            .map_err(|_| AuthError::TokenInvalid)?;
        // Lock the canonical target across concurrent confirmations before its UNIQUE check.
        sqlx::query!("/*cp:auth_email_unique_lock*/ SELECT pg_advisory_xact_lock(hashtextextended($1,10404))",email.canonical()).execute(&mut *tx).await.map_err(AuthError::db)?;
        consume(&mut tx, digest, TokenKind::EmailChange).await?;
        super::requests::cancel_email(&mut tx, id).await?;
        let taken=sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?.is_some();
        if taken {
            tx.commit().await.map_err(AuthError::db)?;
            return Err(AuthError::AlreadyExists);
        }
        // A registration can race the advisory lock; savepoint preserves consumption on UNIQUE failure.
        let mut savepoint = tx.begin().await.map_err(AuthError::db)?;
        let updated=sqlx::query!("/*cp:auth_email_update*/ UPDATE public.user SET email=$2,email_canonical=$3 WHERE id=$1",id,email.raw(),email.canonical()).execute(&mut *savepoint).await;
        match updated {
            Ok(_) => savepoint.commit().await.map_err(AuthError::db)?,
            Err(error) => {
                let unique = error
                    .as_database_error()
                    .is_some_and(|e| e.is_unique_violation());
                savepoint.rollback().await.map_err(AuthError::db)?;
                if unique {
                    tx.commit().await.map_err(AuthError::db)?;
                    return Err(AuthError::AlreadyExists);
                }
                return Err(AuthError::db(error));
            }
        }
        // The caller's session is replaced, not begun again: it keeps its method.
        let rotated = if let Some(caller) = caller {
            sqlx::query!("/*cp:auth_session_owner*/ SELECT user_id,amr FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",caller.as_bytes().as_slice()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?.filter(|row|row.user_id==id).map(|row|SignInMethod::of(&row.amr))
        } else {
            None
        };
        transaction::invalidate_tokens(&mut tx, id).await?;
        transaction::revoke_all(&mut tx, id, "email_changed").await?;
        transaction::event(&mut tx, id, "email.changed").await?;
        sqlx::query!("/*cp:auth_email_notice*/ INSERT INTO public.notification_outbox (kind,user_id,recipient,recipient_limit_hmac) VALUES ('email_change.notice',$1,$2,$3)",id,owner.email.raw(),old_mac.as_slice()).execute(&mut *tx).await.map_err(AuthError::db)?;
        let result = if let Some(method) = rotated {
            let updated_owner = transaction::user(&mut tx, id).await?;
            Some(transaction::create_session(&mut tx, updated_owner, new, method).await?)
        } else {
            None
        };
        tx.commit().await.map_err(AuthError::db)?;
        Ok(result)
    }
}
/// A confirmed user with a password: the link that brought them proved the
/// address (ADR-0003 п. 9). None when the address already has an account.
pub(crate) async fn new_user(
    tx: &mut Tx<'_>,
    email: &str,
    canonical: &str,
    name: Option<&str>,
    password: &StoredPassword,
) -> Result<Option<Uuid>, AuthError> {
    let Some(id) = insert_user(tx, email, canonical, name).await? else {
        return Ok(None);
    };
    let kid = i16::try_from(password.pepper_kid).map_err(|_| AuthError::InvalidInput)?;
    sqlx::query!("/*cp:auth_password_insert*/ INSERT INTO public.authenticator (user_id,kind,secret,pepper_kid) VALUES ($1,'password',$2,$3)",id,password.phc.expose_secret(),kid).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(Some(id))
}
/// The user row alone; the caller adds its password row in the same transaction.
pub(crate) async fn insert_user(
    tx: &mut Tx<'_>,
    email: &str,
    canonical: &str,
    name: Option<&str>,
) -> Result<Option<Uuid>, AuthError> {
    let row=sqlx::query!("/*cp:auth_user_insert*/ INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$2,$3) ON CONFLICT (email_canonical) DO NOTHING RETURNING id",email,canonical,name).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    Ok(row.map(|row| row.id))
}
async fn lookup(
    tx: &mut Tx<'_>,
    digest: &TokenDigest,
    kind: TokenKind,
) -> Result<Token, AuthError> {
    let row=sqlx::query!("/*cp:auth_token_lookup*/ SELECT kind,user_id,registration_request_id,new_email,email_change_seq FROM public.one_time_token WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.ok_or(AuthError::TokenInvalid)?;
    if row.kind != kind.as_str() {
        return Err(AuthError::TokenInvalid);
    }
    Ok(Token {
        user_id: row.user_id,
        registration_request_id: row.registration_request_id,
        new_email: row.new_email,
        email_change_seq: row.email_change_seq,
    })
}
async fn consume(tx: &mut Tx<'_>, digest: &TokenDigest, kind: TokenKind) -> Result<(), AuthError> {
    let row=sqlx::query!("/*cp:auth_token_consume*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now() AND kind=$2 RETURNING id",digest.as_bytes().as_slice(),kind.as_str()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    row.ok_or(AuthError::TokenInvalid).map(|_| ())
}
async fn scrub_registration(tx: &mut Tx<'_>, id: Uuid) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_registration_scrub*/ UPDATE public.registration_request SET email=NULL,email_canonical=NULL WHERE id=$1",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!("/*cp:auth_registration_outbox_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE registration_request_id=$1 AND state IN ('pending','deferred','sending')",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
