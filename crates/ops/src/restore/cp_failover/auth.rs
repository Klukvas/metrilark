//! `metrilark auth revoke-all` and `metrilark auth expire-tokens` (ADR-0003
//! п. 5, ADR-0008 п. 14 step 5): on any control-plane restore, not only a
//! promote, because a restored copy brings back sessions, tokens and
//! addresses that were already revoked or scrubbed.

use super::FailoverError;
use serde_json::json;
use sqlx::PgPool;

/// What `expire-tokens` changed. A repeat finds no live token; the two
/// scrubs match the same rows again and leave them NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokensExpired {
    /// Unconsumed tokens of every kind whose expiry moved to now.
    pub tokens: u64,
    /// `email_change` tokens whose `new_email`/`new_email_canonical` are NULL.
    pub email_change_tokens: u64,
    /// Invitations closed more than 30 days ago whose address is NULL.
    pub invitation_addresses: u64,
}

/// Revokes every live session and read token with reason `restore`: users
/// sign in again and issue new tokens. Google links go too: a copy brings
/// back links their users have already removed (ADR-0014). The journal counts
/// sessions only.
pub(super) async fn revoke_all(pool: &PgPool) -> Result<u64, FailoverError> {
    let mut tx = pool.begin().await?;
    let sessions = sqlx::query!(
        "/*cp:failover_sessions_revoke_all*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='restore' WHERE revoked_at IS NULL"
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query!(
        "/*cp:failover_read_tokens_revoke_all*/ UPDATE public.api_read_token SET revoked_at=now(),revoke_reason='restore' WHERE revoked_at IS NULL"
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("/*cp:failover_identities_delete_all*/ DELETE FROM public.user_identity")
        .execute(&mut *tx)
        .await?;
    let details = json!({"sessions": sessions});
    sqlx::query!(
        "/*cp:failover_revoke_all_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','auth.revoke_all',$1)",
        details
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(sessions)
}

/// Expires every unconsumed token, clears both pending-address columns of
/// email-change tokens, and clears the address of invitations closed more
/// than 30 days ago (the retention term of ADR-0008, which a restored copy
/// may predate).
pub(super) async fn expire_tokens(pool: &PgPool) -> Result<TokensExpired, FailoverError> {
    let mut tx = pool.begin().await?;
    let tokens = sqlx::query!(
        "/*cp:failover_tokens_expire*/ UPDATE public.one_time_token SET expires_at=now() WHERE consumed_at IS NULL AND expires_at>now()"
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let email_change_tokens = sqlx::query!(
        "/*cp:failover_tokens_new_email_clear*/ UPDATE public.one_time_token SET new_email=NULL,new_email_canonical=NULL WHERE kind='email_change'"
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let invitation_addresses = sqlx::query!(
        "/*cp:failover_invitation_addresses_clear*/ UPDATE public.invitation SET email=NULL,email_canonical=NULL WHERE state IN ('accepted','expired','revoked') AND closed_at<=now()-interval '30 days'"
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let expired = TokensExpired {
        tokens,
        email_change_tokens,
        invitation_addresses,
    };
    audit_expire_tokens(&mut tx, expired).await?;
    tx.commit().await?;
    Ok(expired)
}

async fn audit_expire_tokens(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    expired: TokensExpired,
) -> Result<(), FailoverError> {
    let details = json!({
        "tokens": expired.tokens,
        "email_change_tokens": expired.email_change_tokens,
        "invitation_addresses": expired.invitation_addresses,
    });
    sqlx::query!(
        "/*cp:failover_expire_tokens_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','auth.expire_tokens',$1)",
        details
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}
