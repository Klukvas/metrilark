use super::transaction::{self, Tx};
use super::{AuthError, PgAuth};
use chrono::{DateTime, Duration, Utc};
use metrilark_identity::{EmailForms, SessionDigest};

impl PgAuth {
    pub async fn registration(&self, email: &EmailForms, mac: [u8; 32]) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        transaction::lock_budget(&mut tx, &mac, 10401).await?;
        let existing=sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        if let Some(owner) = &existing
            && transaction::held(&mut tx, owner.id).await?
        {
            return Ok(());
        }
        if !address_budget(&mut tx, mac, "anonymous", 10).await? {
            return Ok(());
        }
        if let Some(owner) = existing {
            transaction::notify(&mut tx, owner.id, "registration.exists", mac).await?;
        } else {
            let request=sqlx::query!("/*cp:auth_registration_reuse*/ SELECT id FROM public.registration_request WHERE email_canonical=$1 AND expires_at>now() ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
            let request_id = if let Some(r) = request {
                r.id
            } else {
                sqlx::query!("/*cp:auth_registration_insert*/ INSERT INTO public.registration_request (email,email_canonical) VALUES ($1,$2) RETURNING id",email.raw(),email.canonical()).fetch_one(&mut *tx).await.map_err(AuthError::db)?.id
            };
            sqlx::query!("/*cp:auth_registration_mail*/ INSERT INTO public.notification_outbox (kind,registration_request_id,recipient,recipient_limit_hmac) VALUES ('registration', $1,$2,$3)",request_id,email.raw(),mac.as_slice()).execute(&mut *tx).await.map_err(AuthError::db)?;
        }
        tx.commit().await.map_err(AuthError::db)
    }
    /// API callers enqueue this entire transaction for both address classes.
    /// Keep lookup, eligibility and outbox budget under the same advisory lock:
    /// separate API instances must share the exact three-per-hour budget.
    pub async fn recovery(&self, email: &EmailForms, mac: [u8; 32]) -> Result<(), AuthError> {
        #[cfg(feature = "test-hooks")]
        let begin = self.timing.phase("recovery_begin");
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        #[cfg(feature = "test-hooks")]
        drop(begin);
        #[cfg(feature = "test-hooks")]
        let lock = self.timing.phase("recovery_budget_lock");
        transaction::lock_budget(&mut tx, &mac, 10402).await?;
        #[cfg(feature = "test-hooks")]
        drop(lock);
        #[cfg(feature = "test-hooks")]
        let read = self.timing.phase("recovery_owner_read");
        let existing=sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        #[cfg(feature = "test-hooks")]
        drop(read);
        if let Some(owner) = existing {
            // This helper includes FOR UPDATE, hold and pending-email reads.
            #[cfg(feature = "test-hooks")]
            let user = self.timing.phase("recovery_user_lock_and_reads");
            let owner = transaction::user(&mut tx, owner.id).await;
            #[cfg(feature = "test-hooks")]
            drop(user);
            let owner = match owner {
                Ok(owner) => owner,
                Err(AuthError::Unauthorized) => return Ok(()),
                Err(e) => return Err(e),
            };
            #[cfg(feature = "test-hooks")]
            let budget = self.timing.phase("recovery_budget_read");
            let available = address_budget(&mut tx, mac, "recovery", u32::MAX).await?;
            #[cfg(feature = "test-hooks")]
            drop(budget);
            if available {
                #[cfg(feature = "test-hooks")]
                let _write = self.timing.phase("recovery_outbox_write");
                transaction::notify(&mut tx, owner.id, "recovery", mac).await?;
            }
        }
        #[cfg(feature = "test-hooks")]
        let _commit = self.timing.phase("recovery_commit");
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn request_email_change(
        &self,
        digest: &SessionDigest,
        email: &EmailForms,
        mac: [u8; 32],
    ) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, true).await?;
        // User-row lock serializes the exact all-state per-user budget.
        let rows=sqlx::query!("/*cp:auth_email_user_budget*/ SELECT created_at FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.confirm' AND created_at>now()-interval '1 day' ORDER BY created_at",owner.id).fetch_all(&mut *tx).await.map_err(AuthError::db)?;
        if let Some(retry_after) = budget_retry(
            rows.into_iter().map(|r| r.created_at).collect(),
            10,
            transaction::now(&mut tx).await?,
        ) {
            return Err(AuthError::UserRateLimited { retry_after });
        }
        transaction::lock_budget(&mut tx, &mac, 10403).await?;
        cancel_email(&mut tx, owner.id).await?;
        let seq = sqlx::query!(
            "/*cp:auth_email_seq_read*/ SELECT email_change_seq FROM public.user WHERE id=$1",
            owner.id
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(AuthError::db)?
        .email_change_seq;
        let available = address_budget(&mut tx, mac, "email_change", 5).await?;
        let taken=sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut *tx).await.map_err(AuthError::db)?.is_some();
        let state = if available && !taken {
            "pending"
        } else {
            "cancelled"
        };
        sqlx::query!("/*cp:auth_email_confirm_mail*/ INSERT INTO public.notification_outbox (kind,user_id,email_change_seq,recipient,recipient_limit_hmac,state) VALUES ('email_change.confirm',$1,$2,$3,$4,$5)",owner.id,seq,email.raw(),mac.as_slice(),state).execute(&mut *tx).await.map_err(AuthError::db)?;
        if available && taken {
            sqlx::query!("/*cp:auth_email_taken_mail*/ INSERT INTO public.notification_outbox (kind,user_id,recipient,recipient_limit_hmac) VALUES ('email_change.taken',$1,$2,$3)",owner.id,email.raw(),mac.as_slice()).execute(&mut *tx).await.map_err(AuthError::db)?;
        }
        tx.commit().await.map_err(AuthError::db)
    }
    pub async fn cancel_email_change(&self, digest: &SessionDigest) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let owner = transaction::session_locked(&mut tx, digest, false).await?;
        cancel_email(&mut tx, owner.id).await?;
        tx.commit().await.map_err(AuthError::db)
    }
}
pub(crate) async fn cancel_email(tx: &mut Tx<'_>, id: uuid::Uuid) -> Result<(), AuthError> {
    sqlx::query!("/*cp:auth_email_seq_increment*/ UPDATE public.user SET email_change_seq=email_change_seq+1 WHERE id=$1",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!("/*cp:auth_email_tokens_cancel*/ UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE user_id=$1 AND kind='email_change' AND consumed_at IS NULL",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    sqlx::query!("/*cp:auth_email_outbox_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND kind='email_change.confirm' AND state IN ('pending','deferred','sending')",id).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(())
}
async fn address_budget(
    tx: &mut Tx<'_>,
    mac: [u8; 32],
    category: &str,
    daily: u32,
) -> Result<bool, AuthError> {
    let rows=sqlx::query!("/*cp:auth_address_budget*/ SELECT kind,created_at FROM public.notification_outbox WHERE recipient_limit_hmac=$1 AND state NOT IN ('cancelled','failed') AND created_at>now()-interval '1 day'",mac.as_slice()).fetch_all(&mut **tx).await.map_err(AuthError::db)?;
    let times = rows
        .into_iter()
        .filter(|r| match category {
            "recovery" => r.kind == "recovery",
            "email_change" => matches!(
                r.kind.as_str(),
                "email_change.confirm" | "email_change.taken"
            ),
            _ => matches!(r.kind.as_str(), "registration" | "registration.exists"),
        })
        .map(|r| r.created_at)
        .collect();
    Ok(budget_retry(times, daily, transaction::now(tx).await?).is_none())
}
fn budget_retry(times: Vec<DateTime<Utc>>, daily: u32, now: DateTime<Utc>) -> Option<u64> {
    let hour: Vec<_> = times
        .iter()
        .filter(|at| **at > now - Duration::hours(1))
        .collect();
    if hour.len() >= 3 {
        return hour
            .into_iter()
            .min()
            .map(|at| ((*at + Duration::hours(1) - now).num_seconds().max(0) + 1) as u64);
    }
    if times.len() >= daily as usize {
        return times
            .into_iter()
            .min()
            .map(|at| ((at + Duration::days(1) - now).num_seconds().max(0) + 1) as u64);
    }
    None
}
