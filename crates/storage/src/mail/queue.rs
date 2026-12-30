use super::{MailAlert, MailPoll, PgMail, smtp, templates};
use crate::auth::{
    AuthError,
    transaction::{self, Tx},
};
use chrono::{DateTime, Utc};
use metrilark_identity::{EmailForms, RawToken};
use sqlx::Connection;
use uuid::Uuid;

pub(super) struct Candidate {
    pub id: Uuid,
    user_id: Option<Uuid>,
    request_id: Option<Uuid>,
    pub invitation_id: Option<Uuid>,
}
struct Source {
    email: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    email_change_seq: Option<i64>,
    /// The user deleted their account: only `account.deleted` may still go,
    /// to the old address kept in its row (ADR-0003 п. 16).
    deleted: bool,
}
/// Kinds whose row carries the address: it is not the user's current one.
const ROW_ADDRESSED: [&str; 4] = [
    "email_change.confirm",
    "email_change.taken",
    "email_change.notice",
    "account.deleted",
];
pub(super) struct Claim {
    pub id: Uuid,
    pub kind: String,
    pub recipient: EmailForms,
    pub attempt: i16,
    pub token: Option<RawToken>,
    pub context: templates::Context,
    /// The invitation whose `delivery` the outcome updates.
    pub invitation: Option<Uuid>,
}
/// What one claim attempt left: a letter to send, nothing (the row was
/// finished or is not due), or a row parked as `deferred` that must not keep
/// the letters queued after it waiting.
pub(super) enum Claimed {
    Ready(Box<Claim>),
    Skipped,
    Deferred,
}

impl PgMail {
    pub(super) async fn poll_inner(&self) -> Result<MailPoll, AuthError> {
        // Detaching plus the shared semaphore bounds this dedicated connection to one.
        // PgConnection is dropped/closed on every return, timeout, abort or task cancellation:
        // a session advisory lease can never be returned to the pool still locked.
        let mut connection = self.pool.acquire().await.map_err(AuthError::db)?.detach();
        // Deferred rows wait for a budget or a hold; they go last so they never
        // starve letters that can leave now.
        let candidates=sqlx::query!("/*cp:mail_candidates*/ SELECT id,user_id,registration_request_id,invitation_id FROM public.notification_outbox WHERE state IN ('pending','deferred','sending') AND kind IN ('registration','registration.exists','google.linked','google.unlinked','recovery','email_change.confirm','email_change.taken','email_change.notice','password.changed','password.disabled','membership.demoted','membership.removed','invitation','account.deleted','organization.deletion_scheduled','organization.deletion_cancelled','organization.owner_assigned','organization.auto_deletion_warning','organization.auto_deletion_scheduled','project.deletion_scheduled','project.deletion_cancelled','project.deleted','organization.deleted','quota.reached_80','quota.reached_100','quota.stopped','quota.trial_stopped','quota.anomaly','quota.upgrade_suggest','registry.property_key_auto_denied','registry.property_key_probable_identifier','registry.event_name_probable_identifier','registry.event_names_over_daily_limit','maintenance.planned','sdk.deprecation','restore.owner_notice','restore.user_notice','project.deletion_rescheduled','organization.deletion_rescheduled') AND (attempts=0 OR created_at<=now()-CASE attempts WHEN 1 THEN interval '1 minute' WHEN 2 THEN interval '6 minutes' WHEN 3 THEN interval '36 minutes' WHEN 4 THEN interval '396 minutes' ELSE interval '24 hours' END) ORDER BY state='deferred',created_at,id LIMIT 10").fetch_all(&mut connection).await.map_err(AuthError::db)?;
        for row in candidates {
            let candidate = Candidate {
                id: row.id,
                user_id: row.user_id,
                request_id: row.registration_request_id,
                invitation_id: row.invitation_id,
            };
            let lease = i64::from_be_bytes(
                candidate.id.as_bytes()[..8]
                    .try_into()
                    .map_err(|_| AuthError::InvalidInput)?,
            );
            let locked = sqlx::query!(
                "/*cp:mail_lease*/ SELECT pg_try_advisory_lock($1) AS acquired",
                lease
            )
            .fetch_one(&mut connection)
            .await
            .map_err(AuthError::db)?
            .acquired
            .unwrap_or(false);
            if !locked {
                continue;
            }
            let mut tx = connection.begin().await.map_err(AuthError::db)?;
            let claim = match self.claim_any(&mut tx, &candidate).await {
                Err(AuthError::StoredDataInvalid) => {
                    // One unreadable row must not block every letter queued after it.
                    drop(tx);
                    let mut tx = connection.begin().await.map_err(AuthError::db)?;
                    fail(&mut tx, candidate.id).await?;
                    tx.commit().await.map_err(AuthError::db)?;
                    continue;
                }
                other => other?,
            };
            tx.commit().await.map_err(AuthError::db)?;
            let claim = match claim {
                Claimed::Ready(claim) => *claim,
                Claimed::Deferred => continue,
                Claimed::Skipped => return Ok(MailPoll::Idle),
            };
            let mut tx = connection.begin().await.map_err(AuthError::db)?;
            let valid = pre_smtp(&mut tx, &candidate, &claim).await?;
            tx.commit().await.map_err(AuthError::db)?;
            if !valid {
                return Ok(MailPoll::Cancelled);
            }
            let body = templates::render(
                &self.config,
                &claim.kind,
                claim.recipient.raw(),
                claim.token.as_ref(),
                &claim.context,
            )?;
            // ADR-0003 п. 17: mail goes to the `email` form, the local part as typed.
            let result = smtp::send(&self.config, claim.recipient.raw(), &body).await;
            let mut tx = connection.begin().await.map_err(AuthError::db)?;
            let result = self.finish(&mut tx, &claim, result).await?;
            tx.commit().await.map_err(AuthError::db)?;
            return Ok(result);
        }
        Ok(MailPoll::Idle)
    }
    async fn claim_any(
        &self,
        tx: &mut Tx<'_>,
        candidate: &Candidate,
    ) -> Result<Claimed, AuthError> {
        if candidate.invitation_id.is_some() {
            return self.claim_invitation(tx, candidate).await;
        }
        Ok(match self.claim(tx, candidate).await? {
            Some(claim) => Claimed::Ready(Box::new(claim)),
            None => Claimed::Skipped,
        })
    }
    async fn claim(
        &self,
        tx: &mut Tx<'_>,
        candidate: &Candidate,
    ) -> Result<Option<Claim>, AuthError> {
        // G5 lock order is always request row, then the stable outbox id.
        let source = source(tx, candidate).await?;
        if let Some(request) = candidate.request_id {
            sqlx::query!("/*cp:mail_registration_outbox_locks*/ SELECT id FROM public.notification_outbox WHERE registration_request_id=$1 ORDER BY id FOR UPDATE",request).fetch_all(&mut **tx).await.map_err(AuthError::db)?;
        }
        let row=sqlx::query!("/*cp:mail_outbox_lock*/ SELECT kind,recipient,attempts,created_at,email_change_seq,organization_id,project_id,deletion_job_id,state,now() AS server_now FROM public.notification_outbox WHERE id=$1 FOR UPDATE",candidate.id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
        let Some(row) = row else { return Ok(None) };
        if !matches!(row.state.as_str(), "pending" | "deferred" | "sending") {
            return Ok(None);
        }
        let Some(source) = source else {
            cancel(tx, candidate.id).await?;
            return Ok(None);
        };
        if (row.kind == "account.deleted") != source.deleted
            || (row.kind == "email_change.confirm"
                && row.email_change_seq != source.email_change_seq)
        {
            cancel(tx, candidate.id).await?;
            return Ok(None);
        }
        let now = row.server_now.ok_or(AuthError::Unavailable)?;
        if row.kind == "email_change.confirm" && now >= row.created_at + chrono::Duration::hours(1)
        {
            cancel(tx, candidate.id).await?;
            return Ok(None);
        }
        if row.attempts >= 5 || now >= row.created_at + chrono::Duration::hours(24) {
            fail(tx, candidate.id).await?;
            record_cancel_window_letter_failed(&row.kind);
            return Ok(None);
        }
        let schedules = [0, 60, 360, 2160, 23760];
        if now < row.created_at + chrono::Duration::seconds(schedules[row.attempts as usize]) {
            return Ok(None);
        }
        let email = if ROW_ADDRESSED.contains(&row.kind.as_str()) {
            row.recipient
        } else {
            source.email.or(row.recipient)
        };
        let Some(email) = email else {
            cancel(tx, candidate.id).await?;
            return Ok(None);
        };
        let email = EmailForms::parse(&email).map_err(|_| AuthError::stored())?;
        if recipient_held(tx, &email).await? {
            cancel(tx, candidate.id).await?;
            return Ok(None);
        }
        let suppression = self.keys.suppression_mac(email.limit());
        if sqlx::query!("/*cp:mail_suppression_lookup*/ SELECT expires_at FROM public.email_suppression WHERE address_hmac=$1 AND expires_at>now()",suppression.as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_some(){fail(tx,candidate.id).await?;record_cancel_window_letter_failed(&row.kind);return Ok(None)}
        // The versions are read now, like the address: a letter whose
        // organization no longer sends a version near its end goes nowhere.
        let sdk_versions = if row.kind == "sdk.deprecation" {
            let versions = crate::sdk_deprecation::versions_in_use(tx, row.organization_id)
                .await
                .map_err(AuthError::db)?;
            if versions.is_empty() {
                cancel(tx, candidate.id).await?;
                return Ok(None);
            }
            versions
        } else {
            Vec::new()
        };
        let attempt = row.attempts + 1;
        sqlx::query!("/*cp:mail_attempt_claim*/ UPDATE public.notification_outbox SET state='sending',attempts=$2 WHERE id=$1 AND state IN ('pending','deferred','sending') AND attempts=$3",candidate.id,attempt,row.attempts).execute(&mut **tx).await.map_err(AuthError::db)?;
        let token = if matches!(
            row.kind.as_str(),
            "registration" | "recovery" | "email_change.confirm"
        ) {
            let token = RawToken::generate().map_err(|_| AuthError::Unavailable)?;
            let digest = token.digest();
            if row.kind == "registration" {
                sqlx::query!("/*cp:mail_registration_older_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE registration_request_id=$1 AND kind='registration' AND (created_at,id)<($2,$3) AND state IN ('pending','deferred','sending')",candidate.request_id,row.created_at,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
                sqlx::query!("/*cp:mail_registration_token_invalidate*/ UPDATE public.one_time_token SET consumed_at=now() WHERE registration_request_id=$1 AND kind='registration' AND consumed_at IS NULL AND (outbox_id<>$2 OR outbox_id IS NULL)",candidate.request_id,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
                sqlx::query!("/*cp:mail_registration_token_insert*/ INSERT INTO public.one_time_token (kind,registration_request_id,token_hash,expires_at,outbox_id) VALUES ('registration',$1,$2,least(now()+interval '24 hours',$3),$4)",candidate.request_id,digest.as_bytes().as_slice(),source.expires_at,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
            } else {
                sqlx::query!("/*cp:mail_user_older_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND kind=$2 AND (created_at,id)<($3,$4) AND state IN ('pending','deferred','sending')",candidate.user_id,row.kind,row.created_at,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
                let kind = if row.kind == "recovery" {
                    "recovery"
                } else {
                    "email_change"
                };
                sqlx::query!("/*cp:mail_user_token_invalidate*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE user_id=$1 AND kind=$2 AND consumed_at IS NULL AND (outbox_id<>$3 OR outbox_id IS NULL)",candidate.user_id,kind,candidate.id).execute(&mut **tx).await.map_err(AuthError::db)?;
                let expires = if kind == "recovery" {
                    now + chrono::Duration::minutes(30)
                } else {
                    row.created_at + chrono::Duration::hours(1)
                };
                let new_email = (kind == "email_change").then_some(email.raw());
                let new_canonical = (kind == "email_change").then_some(email.canonical());
                let seq = (kind == "email_change")
                    .then_some(row.email_change_seq)
                    .flatten();
                sqlx::query!("/*cp:mail_user_token_insert*/ INSERT INTO public.one_time_token (kind,user_id,token_hash,expires_at,outbox_id,new_email,new_email_canonical,email_change_seq) VALUES ($1,$2,$3,CASE WHEN $1='email_change' THEN least(now()+interval '1 hour',$4) ELSE $4 END,$5,$6,$7,$8)",kind,candidate.user_id,digest.as_bytes().as_slice(),expires,candidate.id,new_email,new_canonical,seq).execute(&mut **tx).await.map_err(AuthError::db)?;
            }
            Some(token)
        } else {
            None
        };
        let mut context = match row.deletion_job_id {
            Some(job) => deleted_context(tx, job, row.created_at).await?,
            None => {
                let organization = organization_name(tx, row.organization_id).await?;
                let mut context = templates::Context::at(row.created_at, organization);
                if let Some(project) = row.project_id {
                    context.project_name = sqlx::query!(
                        "/*cp:mail_project_name*/ SELECT name FROM public.project WHERE id=$1",
                        project
                    )
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(AuthError::db)?
                    .and_then(|row| row.name);
                }
                context
            }
        };
        context.sdk_versions = sdk_versions;
        Ok(Some(Claim {
            id: candidate.id,
            kind: row.kind,
            recipient: email,
            attempt,
            token,
            context,
            invitation: None,
        }))
    }
    async fn finish(
        &self,
        tx: &mut Tx<'_>,
        claim: &Claim,
        outcome: smtp::Outcome,
    ) -> Result<MailPoll, AuthError> {
        if let Some(kind) = failure_kind(outcome) {
            metrics::counter!("email_smtp_failures_total", "kind" => kind).increment(1);
        }
        if let smtp::Outcome::SenderRejected(failure) = outcome {
            return release(tx, claim, failure).await;
        }
        if let smtp::Outcome::Transient(failure) = outcome {
            report_transient(failure);
        }
        let (state, code) = match outcome {
            smtp::Outcome::SenderRejected(_) => unreachable!("released above"),
            smtp::Outcome::Sent => ("sent", Some(250i16)),
            smtp::Outcome::Transient(failure) if claim.attempt < 5 => ("pending", failure.code),
            smtp::Outcome::Transient(failure) | smtp::Outcome::Rejected { failure, .. } => {
                ("failed", failure.code)
            }
        };
        let n=sqlx::query!("/*cp:mail_outcome_cas*/ UPDATE public.notification_outbox SET state=$3,smtp_code=$4,sent_at=CASE WHEN $3='sent' THEN now() ELSE sent_at END WHERE id=$1 AND state='sending' AND attempts=$2",claim.id,claim.attempt,state,code).execute(&mut **tx).await.map_err(AuthError::db)?.rows_affected();
        if n == 0 {
            return Ok(MailPoll::Cancelled);
        }
        if state == "failed" {
            record_cancel_window_letter_failed(&claim.kind);
        }
        if let Some(invitation) = claim.invitation {
            super::invitation::delivered(tx, invitation, state).await?;
        }
        match outcome {
            smtp::Outcome::Sent => Ok(MailPoll::Sent),
            smtp::Outcome::SenderRejected(failure) => {
                Ok(MailPoll::Alert(MailAlert::SmtpSender(failure)))
            }
            smtp::Outcome::Transient(_) => Ok(if state == "pending" {
                MailPoll::Retried
            } else {
                MailPoll::Failed
            }),
            smtp::Outcome::Rejected {
                failure,
                suppress: false,
            } => Ok(MailPoll::Alert(MailAlert::SmtpConfiguration(failure))),
            smtp::Outcome::Rejected { suppress: true, .. } => {
                if !self.allow_suppression().await {
                    return Ok(MailPoll::Alert(MailAlert::SuppressionGuard));
                }
                let mac = self.keys.suppression_mac(claim.recipient.limit());
                sqlx::query!("/*cp:mail_suppression_upsert*/ INSERT INTO public.email_suppression (address_hmac,reason) VALUES ($1,'hard_bounce') ON CONFLICT (address_hmac) DO UPDATE SET created_at=now(),expires_at=now()+interval '13 months',reason='hard_bounce'",mac.as_slice()).execute(&mut **tx).await.map_err(AuthError::db)?;
                Ok(MailPoll::Failed)
            }
        }
    }
}
async fn source(tx: &mut Tx<'_>, candidate: &Candidate) -> Result<Option<Source>, AuthError> {
    if let Some(id) = candidate.request_id {
        let row=sqlx::query!("/*cp:mail_registration_source*/ SELECT email,expires_at,now() AS server_now FROM public.registration_request WHERE id=$1 FOR UPDATE",id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
        let Some(row) = row else { return Ok(None) };
        if row.expires_at <= row.server_now.ok_or(AuthError::Unavailable)? {
            return Ok(None);
        }
        let Some(raw) = row.email else {
            return Ok(None);
        };
        let email = EmailForms::parse(&raw).map_err(|_| AuthError::stored())?;
        // An older queued signup must not send to an account that now exists,
        // including one placed on restore hold after the request was queued.
        if sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_some(){return Ok(None)}
        return Ok(Some(Source {
            email: Some(raw),
            expires_at: Some(row.expires_at),
            email_change_seq: None,
            deleted: false,
        }));
    }
    if let Some(id) = candidate.user_id {
        let user = match transaction::user(tx, id).await {
            Ok(u) => u,
            Err(AuthError::Unauthorized) => return deleted_source(tx, id).await,
            Err(e) => return Err(e),
        };
        let seq = sqlx::query!(
            "/*cp:auth_email_seq_read*/ SELECT email_change_seq FROM public.user WHERE id=$1",
            id
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AuthError::db)?
        .email_change_seq;
        return Ok(Some(Source {
            email: Some(user.email.raw().to_owned()),
            expires_at: None,
            email_change_seq: Some(seq),
            deleted: false,
        }));
    }
    Ok(None)
}
/// A user that is gone, not merely held or missing, still has a source for
/// the one letter that says so.
async fn deleted_source(tx: &mut Tx<'_>, id: Uuid) -> Result<Option<Source>, AuthError> {
    let state = sqlx::query!(
        "/*cp:tenancy_user_state*/ SELECT state FROM public.user WHERE id=$1",
        id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    Ok(state.filter(|r| r.state == "deleted").map(|_| Source {
        email: None,
        expires_at: None,
        email_change_seq: None,
        deleted: true,
    }))
}
async fn pre_smtp(
    tx: &mut Tx<'_>,
    candidate: &Candidate,
    claim: &Claim,
) -> Result<bool, AuthError> {
    if let Some(invitation) = candidate.invitation_id {
        return super::invitation::pre_smtp(tx, candidate.id, invitation, claim).await;
    }
    let source = source(tx, candidate).await?;
    let row=sqlx::query!("/*cp:mail_before_smtp*/ SELECT state,attempts,kind,email_change_seq,created_at,now() AS server_now FROM public.notification_outbox WHERE id=$1 FOR UPDATE",candidate.id).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    let Some(row) = row else { return Ok(false) };
    if row.state != "sending" || row.attempts != claim.attempt {
        return Ok(false);
    }
    if row.kind == "email_change.confirm"
        && row.server_now.ok_or(AuthError::Unavailable)?
            >= row.created_at + chrono::Duration::hours(1)
    {
        cancel(tx, candidate.id).await?;
        return Ok(false);
    }
    if source.as_ref().is_none_or(|source| {
        (row.kind == "account.deleted") != source.deleted
            || (row.kind == "email_change.confirm"
                && row.email_change_seq != source.email_change_seq)
    }) {
        cancel(tx, candidate.id).await?;
        return Ok(false);
    }
    if !ROW_ADDRESSED.contains(&claim.kind.as_str())
        && source
            .as_ref()
            .and_then(|s| s.email.as_deref())
            .and_then(|s| EmailForms::parse(s).ok())
            .is_none_or(|email| email.canonical() != claim.recipient.canonical())
    {
        cancel(tx, candidate.id).await?;
        return Ok(false);
    }
    if recipient_held(tx, &claim.recipient).await? {
        cancel(tx, candidate.id).await?;
        return Ok(false);
    }
    if let Some(token) = &claim.token {
        let digest = token.digest();
        if sqlx::query!("/*cp:mail_token_before_smtp*/ SELECT id FROM public.one_time_token WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?.is_none(){cancel(tx,candidate.id).await?;return Ok(false)}
    }
    Ok(true)
}
/// Letters that tell the owner about the cancellation window of a deletion.
fn is_cancel_window_kind(kind: &str) -> bool {
    kind.ends_with(".deletion_scheduled")
        || kind.ends_with(".deletion_rescheduled")
        || kind.starts_with("organization.auto_deletion_")
}

/// A cancel-window letter was given up on (failed state or suppressed
/// address). Unlabelled: the alert only needs to know it happened.
fn record_cancel_window_letter_failed(kind: &str) {
    if is_cancel_window_kind(kind) {
        metrics::counter!("email_cancel_window_letters_failed_total").increment(1);
    }
}

/// A failure the queue retries raises no alert, so this is its only trace.
fn report_transient(failure: smtp::SmtpFailure) {
    tracing::warn!(
        code = "auth_mail_transient",
        reason = failure.stage.as_str(),
        status = failure.code,
        "auth mail delivery failed"
    );
}

/// The closed `kind` of `email_smtp_failures_total`. `sender` is a permanent
/// failure of our relay or configuration (connect, STARTTLS, AUTH, MAIL FROM);
/// `refused` is a 5xx at RCPT or DATA for a reason other than the address
/// (quota, policy, message); `transient` is an attempt the queue retries or,
/// after the last one, gives up on.
fn failure_kind(outcome: smtp::Outcome) -> Option<&'static str> {
    match outcome {
        smtp::Outcome::SenderRejected(_) => Some("sender"),
        smtp::Outcome::Rejected {
            suppress: false, ..
        } => Some("refused"),
        smtp::Outcome::Transient(_) => Some("transient"),
        smtp::Outcome::Sent | smtp::Outcome::Rejected { suppress: true, .. } => None,
    }
}
/// Our side failed (connect, STARTTLS, AUTH, MAIL FROM or local config), not the
/// recipient: give the claim back without spending an attempt and void the token
/// it minted, which was never delivered. The letter waits for a working sender.
async fn release(
    tx: &mut Tx<'_>,
    claim: &Claim,
    failure: smtp::SmtpFailure,
) -> Result<MailPoll, AuthError> {
    let released = sqlx::query!("/*cp:mail_claim_release*/ UPDATE public.notification_outbox SET state='pending',attempts=attempts-1 WHERE id=$1 AND state='sending' AND attempts=$2",claim.id,claim.attempt).execute(&mut **tx).await.map_err(AuthError::db)?.rows_affected();
    sqlx::query!("/*cp:mail_claim_token_void*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE outbox_id=$1 AND consumed_at IS NULL",claim.id).execute(&mut **tx).await.map_err(AuthError::db)?;
    if released == 0 {
        // Cancelled while SMTP ran (expiry, newer request): nothing to give back.
        return Ok(MailPoll::Cancelled);
    }
    Ok(MailPoll::Alert(MailAlert::SmtpSender(failure)))
}
pub(super) async fn cancel(tx: &mut Tx<'_>, id: Uuid) -> Result<(), AuthError> {
    sqlx::query!("/*cp:mail_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE id=$1 AND state IN ('pending','deferred','sending')",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
pub(super) async fn fail(tx: &mut Tx<'_>, id: Uuid) -> Result<(), AuthError> {
    sqlx::query!("/*cp:mail_fail*/ UPDATE public.notification_outbox SET state='failed' WHERE id=$1 AND state IN ('pending','deferred','sending')",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}

/// The organization a membership letter is about; its name is read at send
/// time, like the address, so a rename or deletion is respected.
pub(super) async fn organization_name(
    tx: &mut Tx<'_>,
    organization: Option<Uuid>,
) -> Result<Option<String>, AuthError> {
    let Some(id) = organization else {
        return Ok(None);
    };
    Ok(sqlx::query!(
        "/*cp:mail_organization_name*/ SELECT name FROM public.organization WHERE id=$1",
        id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(AuthError::db)?
    .and_then(|r| r.name))
}

/// The "deleted" letters (ADR-0007 п. 12): the entity's name is the one fixed
/// on the deletion job at the fence, since `control_plane_purge` has cleared
/// it on the tombstone; a project letter also names its organization as it is
/// now (none once that one is purged too).
async fn deleted_context(
    tx: &mut Tx<'_>,
    job: Uuid,
    at: DateTime<Utc>,
) -> Result<templates::Context, AuthError> {
    let target = sqlx::query!(
        "/*cp:mail_deletion_target*/ SELECT kind,organization_id,target_name FROM public.deletion_job WHERE id=$1",
        job
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AuthError::db)?;
    if target.kind == "organization" {
        return Ok(templates::Context::at(at, target.target_name));
    }
    let organization = organization_name(tx, Some(target.organization_id)).await?;
    let mut context = templates::Context::at(at, organization);
    context.project_name = target.target_name;
    Ok(context)
}

pub(super) async fn recipient_held(tx: &mut Tx<'_>, email: &EmailForms) -> Result<bool, AuthError> {
    let owner=sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut **tx).await.map_err(AuthError::db)?;
    match owner {
        Some(owner) => transaction::held(tx, owner.id).await,
        None => Ok(false),
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests;

#[cfg(test)]
mod cancel_window_tests {
    use super::record_cancel_window_letter_failed;

    #[test]
    fn only_the_cancel_window_kinds_move_the_counter() {
        let recorded = metrilark_testkit::recorder::Recorded::default();
        let series = "email_cancel_window_letters_failed_total";
        metrics::with_local_recorder(&recorded, || {
            for kind in [
                "registration",
                "recovery",
                "organization.deletion_cancelled",
                "project.deletion_cancelled",
                "project.deleted",
                "organization.deleted",
                "quota.stopped",
            ] {
                record_cancel_window_letter_failed(kind);
            }
        });
        assert_eq!(recorded.counter(series), 0);
        let mut expected = 0;
        for kind in [
            "organization.deletion_scheduled",
            "project.deletion_scheduled",
            "organization.deletion_rescheduled",
            "project.deletion_rescheduled",
            "organization.auto_deletion_warning",
            "organization.auto_deletion_scheduled",
        ] {
            expected += 1;
            metrics::with_local_recorder(&recorded, || record_cancel_window_letter_failed(kind));
            assert_eq!(recorded.counter(series), expected, "{kind}");
        }
    }
}

#[cfg(test)]
mod failure_kind_tests {
    use super::{
        failure_kind,
        smtp::{Outcome, SmtpFailure, SmtpStage},
    };

    #[test]
    fn every_failure_not_about_the_address_has_a_kind() {
        let failure = SmtpFailure {
            stage: SmtpStage::Data,
            code: Some(552),
        };
        let rejected = |suppress| Outcome::Rejected { failure, suppress };
        assert_eq!(
            failure_kind(Outcome::SenderRejected(failure)),
            Some("sender")
        );
        assert_eq!(failure_kind(rejected(false)), Some("refused"));
        assert_eq!(failure_kind(rejected(true)), None);
        assert_eq!(failure_kind(Outcome::Transient(failure)), Some("transient"));
        assert_eq!(failure_kind(Outcome::Sent), None);
    }
}
