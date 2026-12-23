//! `deleteMe` (ADR-0003 п. 16): one transaction through `account_delete_request`.
//!
//! The function nulls the address, so the `account.deleted` letter to the old
//! address is captured first and the letter is queued after the function, in
//! the same transaction. Its budget HMAC needs the application key. Inserting
//! afterwards keeps its user FK lock out of the organization lock order.
use super::deletion::lifecycle_error;
use super::guard;
use super::{PgTenancy, TenancyError};
use crate::auth::AuthError;
use metrilark_identity::{EmailForms, SessionDigest};

/// Bound retries when memberships change between the function's guard and DELETE.
const DELETE_ATTEMPTS: usize = 3;

enum DeleteAttempt {
    Deleted,
    MembershipsChanged,
}

impl PgTenancy {
    /// Needs a fresh step-up. 409 `sole_owner` while the user is the only
    /// owner of an organization in `active` or `deleting.scheduled`.
    pub async fn delete_account(&self, digest: &SessionDigest) -> Result<(), TenancyError> {
        for _ in 0..DELETE_ATTEMPTS {
            match self.delete_account_attempt(digest).await? {
                DeleteAttempt::Deleted => return Ok(()),
                DeleteAttempt::MembershipsChanged => {}
            }
        }
        Err(TenancyError::LockTimeout)
    }

    async fn delete_account_attempt(
        &self,
        digest: &SessionDigest,
    ) -> Result<DeleteAttempt, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        guard::lifecycle_timeout(&mut tx).await?;
        let (user, fresh) = guard::session(&mut tx, digest).await?;
        if !fresh {
            return Err(TenancyError::ReauthenticationRequired);
        }
        let row = sqlx::query!(
            "/*cp:tenancy_member_address*/ SELECT email,state FROM public.user WHERE id=$1",
            user
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(TenancyError::db)?;
        let raw = row.email.ok_or(TenancyError::Unauthorized)?;
        let email = EmailForms::parse(&raw).map_err(|_| AuthError::stored())?;
        let mac = self.keys.limit_mac(email.limit());
        sqlx::query!(
            "/*cp:tenancy_account_delete*/ SELECT public.account_delete_request($1)",
            user
        )
        .execute(&mut *tx)
        .await
        .map_err(lifecycle_error)?;
        // The function locks U after DELETE membership. A creator holding U
        // may have committed a new owner meanwhile. Recheck under that lock;
        // no creator can pass it again before this transaction ends.
        // Roll back all deletion effects and let a fresh guard return sole_owner.
        // Locking U before the function would invert member -> org -> user.
        if super::orgs::membership_count_up_to(&mut tx, user, 1).await? != 0 {
            tx.rollback().await.map_err(TenancyError::db)?;
            return Ok(DeleteAttempt::MembershipsChanged);
        }
        sqlx::query!("/*cp:tenancy_account_deleted_letter*/ INSERT INTO public.notification_outbox (kind,user_id,recipient,recipient_limit_hmac) VALUES ('account.deleted',$1,$2,$3)",user,email.raw(),mac.as_slice()).execute(&mut *tx).await.map_err(TenancyError::db)?;
        match guard::commit(tx).await {
            Ok(()) => Ok(DeleteAttempt::Deleted),
            // Creation can also commit after the function's owner guard but
            // before DELETE sees its membership. The deferred owner check then
            // rolls COMMIT back; retry to report the authoritative sole_owner.
            Err(TenancyError::LastOwner) => Ok(DeleteAttempt::MembershipsChanged),
            Err(error) => Err(error),
        }
    }
}
