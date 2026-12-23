//! Invitation letters in the worker (ADR-0003 п. 8, 9).
//!
//! The source row is the invitation, locked before its outbox row. The token is
//! made here, at send time, and replaces the tokens of earlier letters of the
//! same invitation. Two things park a letter as `deferred` instead of refusing:
//! the recipient budget (3 an hour, 5 a day across organizations, counted by
//! `sent_at`) and a registry hold on the address, which `registry_void` lifts.
use super::queue::{Candidate, Claim, Claimed, cancel, fail, organization_name, recipient_held};
use super::{PgMail, templates};
use crate::auth::{
    AuthError,
    transaction::{self, Tx},
};
use chrono::{DateTime, Utc};
use metrilark_control::invitation::recipient_has_room;
use metrilark_identity::{EmailForms, RawToken};
use uuid::Uuid;

/// Advisory-lock namespace of the recipient budget (1-04 uses 10401..10404).
const RECIPIENT_LOCK: i32 = 10502;
const RETRY_SECONDS: [i64; 5] = [0, 60, 360, 2160, 23760];

struct Source {
    organization: Uuid,
    email: EmailForms,
    role: String,
    expires_at: DateTime<Utc>,
    invited_by: Uuid,
}

/// The invitation row, locked; None once it is closed, expired or addressless.
async fn source(tx: &mut Tx<'_>, invitation: Uuid) -> Result<Option<Source>, AuthError> {
    let row=sqlx::query!("/*cp:mail_invitation_source*/ SELECT organization_id,email,role,state,expires_at,invited_by,now() AS server_now FROM public.invitation WHERE id=$1 FOR UPDATE",invitation).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    let Some(row) = row else { return Ok(None) };
    let now = row.server_now.ok_or(AuthError::Unavailable)?;
    let (true, Some(raw)) = (row.state == "pending" && row.expires_at > now, row.email) else {
        return Ok(None);
    };
    Ok(Some(Source {
        organization: row.organization_id,
        email: EmailForms::parse(&raw).map_err(|_| AuthError::stored())?,
        role: row.role,
        expires_at: row.expires_at,
        invited_by: row.invited_by,
    }))
}

async fn defer(tx: &mut Tx<'_>, id: Uuid) -> Result<Claimed, AuthError> {
    sqlx::query!("/*cp:mail_invitation_defer*/ UPDATE public.notification_outbox SET state='deferred' WHERE id=$1 AND state IN ('pending','deferred','sending')",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(Claimed::Deferred)
}

/// Whether the address may get one more invitation letter now. Letters in
/// flight count as sent this moment.
async fn recipient_room(tx: &mut Tx<'_>, id: Uuid, mac: &[u8]) -> Result<bool, AuthError> {
    let key: [u8; 32] = mac.try_into().map_err(|_| AuthError::stored())?;
    transaction::lock_budget(tx, &key, RECIPIENT_LOCK).await?;
    let now = transaction::now(tx).await?;
    let rows=sqlx::query!("/*cp:mail_invitation_recipient_budget*/ SELECT sent_at FROM public.notification_outbox WHERE recipient_limit_hmac=$1 AND kind='invitation' AND state IN ('sent','sending') AND id<>$2",mac,id).fetch_all(&mut **tx).await.map_err(AuthError::db)?;
    let sent: Vec<DateTime<Utc>> = rows.into_iter().map(|r| r.sent_at.unwrap_or(now)).collect();
    Ok(recipient_has_room(&sent, now))
}

/// The inviter's address shown next to the organization name; none for a
/// deleted or held inviter, whose address the API no longer shows either.
async fn inviter(tx: &mut Tx<'_>, user: Uuid) -> Result<Option<String>, AuthError> {
    let row = sqlx::query!(
        "/*cp:mail_invitation_inviter*/ SELECT email,state FROM public.user WHERE id=$1",
        user
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    let Some(email) = row.filter(|r| r.state == "active").and_then(|r| r.email) else {
        return Ok(None);
    };
    Ok((!transaction::held(tx, user).await?).then_some(email))
}

/// Mints the token of this letter and retires older letters and their tokens.
async fn mint(
    tx: &mut Tx<'_>,
    candidate: &Candidate,
    invitation: Uuid,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<RawToken, AuthError> {
    sqlx::query!("/*cp:mail_invitation_older_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE invitation_id=$1 AND kind='invitation' AND (created_at,id)<($2,$3) AND state IN ('pending','deferred','sending')",invitation,created_at,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!("/*cp:mail_invitation_token_invalidate*/ UPDATE public.one_time_token SET consumed_at=now() WHERE invitation_id=$1 AND kind='invitation' AND consumed_at IS NULL AND (outbox_id<>$2 OR outbox_id IS NULL)",invitation,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
    let token = RawToken::generate().map_err(|_| AuthError::Unavailable)?;
    let digest = token.digest();
    sqlx::query!("/*cp:mail_invitation_token_insert*/ INSERT INTO public.one_time_token (kind,invitation_id,token_hash,expires_at,outbox_id) VALUES ('invitation',$1,$2,$3,$4)",invitation,digest.as_bytes().as_slice(),expires_at,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(token)
}

async fn ready_claim(
    tx: &mut Tx<'_>,
    candidate: &Candidate,
    invitation: Uuid,
    previous_attempts: i16,
    created_at: DateTime<Utc>,
    source: Source,
) -> Result<Claimed, AuthError> {
    let attempt = previous_attempts + 1;
    let id = candidate.id;
    sqlx::query!("/*cp:mail_attempt_claim*/ UPDATE public.notification_outbox SET state='sending',attempts=$2 WHERE id=$1 AND state IN ('pending','deferred','sending') AND attempts=$3",id,attempt,previous_attempts).execute(&mut **tx).await.map_err(AuthError::db)?;
    let token = mint(tx, candidate, invitation, created_at, source.expires_at).await?;
    let mut context = templates::Context::at(
        created_at,
        organization_name(tx, Some(source.organization)).await?,
    );
    context.inviter = inviter(tx, source.invited_by).await?;
    context.role = Some(source.role);
    Ok(Claimed::Ready(Box::new(Claim {
        id,
        kind: "invitation".to_owned(),
        recipient: source.email,
        attempt,
        token: Some(token),
        context,
        invitation: Some(invitation),
    })))
}

impl PgMail {
    pub(super) async fn claim_invitation(
        &self,
        tx: &mut Tx<'_>,
        candidate: &Candidate,
    ) -> Result<Claimed, AuthError> {
        let invitation = candidate.invitation_id.ok_or_else(AuthError::stored)?;
        let source = source(tx, invitation).await?;
        let row=sqlx::query!("/*cp:mail_invitation_outbox_lock*/ SELECT attempts,created_at,state,recipient_limit_hmac,now() AS server_now FROM public.notification_outbox WHERE id=$1 FOR UPDATE",candidate.id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
        let Some(row) =
            row.filter(|r| matches!(r.state.as_str(), "pending" | "deferred" | "sending"))
        else {
            return Ok(Claimed::Skipped);
        };
        let Some(source) = source else {
            cancel(tx, candidate.id).await?;
            return Ok(Claimed::Skipped);
        };
        let now = row.server_now.ok_or(AuthError::Unavailable)?;
        let wait = RETRY_SECONDS.get(usize::try_from(row.attempts).unwrap_or(5));
        let Some(wait) = wait else {
            return self.give_up(tx, candidate.id, invitation).await;
        };
        if now < row.created_at + chrono::Duration::seconds(*wait) {
            return Ok(Claimed::Skipped);
        }
        // Nullable since 4-06 S1 for the «deleted» letters only; a CHECK keeps
        // it set on invitations, so a NULL here is a damaged row.
        let mac = row
            .recipient_limit_hmac
            .as_deref()
            .ok_or_else(AuthError::stored)?;
        if let Some(blocked) = self
            .blocked(tx, candidate.id, invitation, &source.email, mac)
            .await?
        {
            return Ok(blocked);
        }
        ready_claim(
            tx,
            candidate,
            invitation,
            row.attempts,
            row.created_at,
            source,
        )
        .await
    }

    /// A hold or a full recipient budget parks the letter; a suppressed
    /// address fails it. None when it may leave now.
    async fn blocked(
        &self,
        tx: &mut Tx<'_>,
        id: Uuid,
        invitation: Uuid,
        email: &EmailForms,
        mac: &[u8],
    ) -> Result<Option<Claimed>, AuthError> {
        if recipient_held(tx, email).await? {
            return defer(tx, id).await.map(Some);
        }
        let suppression = self.keys.suppression_mac(email.limit());
        if sqlx::query!("/*cp:mail_suppression_lookup*/ SELECT expires_at FROM public.email_suppression WHERE address_hmac=$1 AND expires_at>now()",suppression.as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_some(){return self.give_up(tx,id,invitation).await.map(Some)}
        if !recipient_room(tx, id, mac).await? {
            return defer(tx, id).await.map(Some);
        }
        Ok(None)
    }

    async fn give_up(
        &self,
        tx: &mut Tx<'_>,
        id: Uuid,
        invitation: Uuid,
    ) -> Result<Claimed, AuthError> {
        fail(tx, id).await?;
        delivered(tx, invitation, "failed").await?;
        Ok(Claimed::Skipped)
    }
}

/// Repeats the claim checks right before SMTP. A hold that arrived meanwhile
/// parks the letter again and voids the token it would have carried.
pub(super) async fn pre_smtp(
    tx: &mut Tx<'_>,
    id: Uuid,
    invitation: Uuid,
    claim: &Claim,
) -> Result<bool, AuthError> {
    let source = source(tx, invitation).await?;
    let row=sqlx::query!("/*cp:mail_invitation_before_smtp*/ SELECT state,attempts FROM public.notification_outbox WHERE id=$1 FOR UPDATE",id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    let Some(row) = row.filter(|r| r.state == "sending" && r.attempts == claim.attempt) else {
        return Ok(false);
    };
    let Some(source) = source.filter(|s| s.email.canonical() == claim.recipient.canonical()) else {
        cancel(tx, id).await?;
        return Ok(false);
    };
    let digest = claim.token.as_ref().ok_or_else(AuthError::stored)?.digest();
    let live = sqlx::query!("/*cp:mail_token_before_smtp*/ SELECT id FROM public.one_time_token WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_some();
    if !live {
        cancel(tx, id).await?;
        return Ok(false);
    }
    if recipient_held(tx, &source.email).await? {
        sqlx::query!("/*cp:mail_claim_token_void*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE outbox_id=$1 AND consumed_at IS NULL",id).execute(&mut **tx).await.map_err(AuthError::db)?;
        sqlx::query!("/*cp:mail_invitation_park*/ UPDATE public.notification_outbox SET state='deferred',attempts=attempts-1 WHERE id=$1 AND state='sending' AND attempts=$2",id,row.attempts).execute(&mut **tx).await.map_err(AuthError::db)?;
        return Ok(false);
    }
    Ok(true)
}

/// `Invitation.delivery` keeps the last outcome after the outbox row is gone.
pub(super) async fn delivered(
    tx: &mut Tx<'_>,
    invitation: Uuid,
    state: &str,
) -> Result<(), AuthError> {
    let delivery = match state {
        "sent" => "sent",
        "failed" => "failed",
        _ => return Ok(()),
    };
    sqlx::query!("/*cp:mail_invitation_delivery*/ UPDATE public.invitation SET delivery=$2,delivery_at=now() WHERE id=$1",invitation,delivery).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
