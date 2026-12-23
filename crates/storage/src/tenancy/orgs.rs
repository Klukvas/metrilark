//! Organizations: the caller's list, creation with its limits and trial, view, rename.
use super::audit::{self, Action};
use super::guard::{self, bump, commit, enter};
use super::{
    DeletionSummary, OrganizationSummary, OrganizationView, PgTenancy, RateScope, TenancyError,
    stored_role,
};
use crate::auth::transaction::{self, Tx};
use crate::billing::{ProviderFacts, provider_facts};
use chrono::Duration;
use metrilark_control::authz::Rule;
use metrilark_control::invitation::MEMBERSHIPS_PER_USER;
use metrilark_control::plan::{PlanInterface, Standing};
use metrilark_identity::SessionDigest;
use std::collections::HashMap;
use uuid::Uuid;

/// ADR-0003 п. 8: three creations a day per user, ten organizations owned.
const CREATIONS_PER_DAY: usize = 3;
const OWNED_LIMIT: usize = 10;
/// OpenAPI `OrganizationSummaryList.maxItems`; joins stop there (`memberships_room`).
const LIST_LIMIT: i64 = MEMBERSHIPS_PER_USER as i64;

impl PgTenancy {
    /// Organizations where the user is a member, `deleted` ones excluded.
    pub async fn organizations(
        &self,
        user: Uuid,
    ) -> Result<Vec<OrganizationSummary>, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let memberships=sqlx::query!("/*cp:tenancy_my_memberships*/ SELECT organization_id,role,joined_at FROM public.membership WHERE user_id=$1 ORDER BY joined_at,organization_id LIMIT $2",user,LIST_LIMIT).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
        let ids: Vec<Uuid> = memberships.iter().map(|m| m.organization_id).collect();
        let orgs: HashMap<Uuid, (Option<String>, String)>=sqlx::query!("/*cp:tenancy_orgs_by_id*/ SELECT id,name,lifecycle_state FROM public.organization WHERE id=ANY($1) AND lifecycle_state<>'deleted'",&ids).fetch_all(&mut *tx).await.map_err(TenancyError::db)?.into_iter().map(|r| (r.id, (r.name, r.lifecycle_state))).collect();
        let deletions: HashMap<Uuid, DeletionSummary>=sqlx::query!("/*cp:tenancy_org_deletions*/ SELECT organization_id,requested_at,purge_after,cancel_pending_at FROM public.deletion_job WHERE kind='organization' AND organization_id=ANY($1) AND state NOT IN ('deleted','cancelled')",&ids).fetch_all(&mut *tx).await.map_err(TenancyError::db)?.into_iter().map(|r| (r.organization_id, DeletionSummary { requested_at: r.requested_at, purge_after: r.purge_after, cancel_pending_at: r.cancel_pending_at })).collect();
        let holds: HashMap<Uuid, chrono::DateTime<chrono::Utc>>=sqlx::query!("/*cp:tenancy_org_holds*/ SELECT organization_id,held_at FROM public.registry_hold WHERE kind='organization' AND organization_id=ANY($1) AND confirmed_at IS NULL AND voided_at IS NULL",&ids).fetch_all(&mut *tx).await.map_err(TenancyError::db)?.into_iter().filter_map(|r| r.organization_id.map(|id| (id, r.held_at))).collect();
        tx.commit().await.map_err(TenancyError::db)?;
        let mut items = Vec::with_capacity(memberships.len());
        for m in memberships {
            let Some((Some(name), lifecycle_state)) = orgs.get(&m.organization_id).cloned() else {
                continue;
            };
            let deletion = if lifecycle_state == "active" {
                None
            } else {
                deletions.get(&m.organization_id).cloned()
            };
            items.push(OrganizationSummary {
                id: m.organization_id,
                name,
                role: stored_role(&m.role)?,
                lifecycle_state,
                deletion,
                held_at: holds.get(&m.organization_id).copied(),
            });
        }
        Ok(items)
    }

    /// The creator becomes owner. `name` is already sanitized (control::name).
    pub async fn create_organization(
        &self,
        digest: &SessionDigest,
        name: &str,
        plan: &dyn PlanInterface,
    ) -> Result<OrganizationView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let (creator, _) = guard::session(&mut tx, digest).await?;
        // The creator's row lock serializes the limits and the one trial.
        let trial_used_at=sqlx::query!("/*cp:tenancy_creator_lock*/ SELECT trial_used_at FROM public.user WHERE id=$1 FOR UPDATE",creator).fetch_one(&mut *tx).await.map_err(TenancyError::db)?.trial_used_at;
        // Account deletion may have committed while the creator lock waited.
        // Recheck both the user state and the presented session under that lock.
        let (checked_creator, _) = guard::session(&mut tx, digest).await?;
        if checked_creator != creator {
            return Err(TenancyError::Unauthorized);
        }
        creation_limits(&mut tx, creator).await?;
        let standing = plan.standing_for_new_organization(trial_used_at.is_some());
        let trial = standing == Standing::Trial;
        let row=sqlx::query!("/*cp:tenancy_org_insert*/ INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ($1,$2,$3) RETURNING id,lifecycle_state,created_at",name,creator,trial).fetch_one(&mut *tx).await.map_err(TenancyError::db)?;
        if trial {
            sqlx::query!(
                "/*cp:tenancy_trial_spend*/ UPDATE public.user SET trial_used_at=now() WHERE id=$1",
                creator
            )
            .execute(&mut *tx)
            .await
            .map_err(TenancyError::db)?;
        }
        sqlx::query!("/*cp:tenancy_owner_insert*/ INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",row.id,creator).execute(&mut *tx).await.map_err(TenancyError::db)?;
        bump(&mut tx, &[creator]).await?;
        audit::record(
            &mut tx,
            row.id,
            creator,
            Action::OrganizationCreated,
            row.id,
        )
        .await?;
        commit(tx).await?;
        Ok(OrganizationView {
            id: row.id,
            name: name.to_owned(),
            lifecycle_state: row.lifecycle_state,
            created_at: row.created_at,
        })
    }

    /// Caller already admitted.
    pub async fn organization(&self, organization: Uuid) -> Result<OrganizationView, TenancyError> {
        let row=sqlx::query!("/*cp:tenancy_org_view*/ SELECT name,lifecycle_state,created_at FROM public.organization WHERE id=$1",organization).fetch_optional(&self.pool).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
        Ok(OrganizationView {
            id: organization,
            name: row.name.ok_or(TenancyError::NotFound)?,
            lifecycle_state: row.lifecycle_state,
            created_at: row.created_at,
        })
    }

    pub async fn rename_organization(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        name: &str,
    ) -> Result<OrganizationView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        guard.step_up(rule.needs_step_up(None, None))?;
        let before=sqlx::query!("/*cp:tenancy_org_view*/ SELECT name,lifecycle_state,created_at FROM public.organization WHERE id=$1",organization).fetch_one(&mut *tx).await.map_err(TenancyError::db)?;
        if before.name.as_deref() != Some(name) {
            sqlx::query!(
                "/*cp:tenancy_org_rename*/ UPDATE public.organization SET name=$2 WHERE id=$1",
                organization,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(TenancyError::db)?;
            audit::record(
                &mut tx,
                organization,
                guard.caller,
                Action::OrganizationRenamed,
                organization,
            )
            .await?;
        }
        commit(tx).await?;
        Ok(OrganizationView {
            id: organization,
            name: name.to_owned(),
            lifecycle_state: before.lifecycle_state,
            created_at: before.created_at,
        })
    }
}

/// What the subscription screen (OpenAPI `Subscription`) is computed from:
/// the organization's marks, its row of `organization_billing_state` and the
/// provider side (4-04), read in one transaction. «Keep data» returns it too.
#[derive(Debug, Clone)]
pub struct KeptData {
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub trial_started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub data_kept_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The day-60 letter of the auto-deletion cycle (ADR-0007 п. 15).
    pub autodelete_warned_at: Option<chrono::DateTime<chrono::Utc>>,
    pub provider: ProviderFacts,
    pub billing: BillingState,
    /// The database clock the view compared its labels to.
    pub server_now: chrono::DateTime<chrono::Utc>,
}

/// One row of `public.organization_billing_state` (ADR-0004 п. 2а).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillingState {
    pub billing_state: String,
    pub ingest_allowed_from: Option<chrono::DateTime<chrono::Utc>>,
    pub ingest_stops_at: Option<chrono::DateTime<chrono::Utc>>,
    pub trial_available: bool,
    pub past_due_since: Option<chrono::DateTime<chrono::Utc>>,
    pub current_period_end: Option<chrono::DateTime<chrono::Utc>>,
    pub cancel_at_period_end: bool,
    pub canceled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub unpaid_since: Option<chrono::DateTime<chrono::Utc>>,
}

impl PgTenancy {
    /// Restarts the auto-deletion count (ADR-0004 п. 2а). Owner, no step-up;
    /// `deleting.*` answers 409 through the matrix.
    pub async fn keep_data(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
    ) -> Result<KeptData, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        guard.step_up(rule.needs_step_up(None, None))?;
        let row=sqlx::query!("/*cp:tenancy_keep_data*/ UPDATE public.organization SET data_kept_at=now() WHERE id=$1 RETURNING created_at,trial_eligible,trial_started_at,unpaid_since,data_kept_at,autodelete_warned_at",organization).fetch_one(&mut *tx).await.map_err(TenancyError::db)?;
        let action = Action::OrganizationDataKept;
        audit::record(&mut tx, organization, guard.caller, action, organization).await?;
        let billing = billing_state(&mut tx, organization).await?;
        let provider = provider_facts(&mut tx, organization).await?;
        commit(tx).await?;
        let (billing, server_now) = billing;
        Ok(KeptData {
            created_at: row.created_at,
            trial_started_at: row.trial_started_at,
            data_kept_at: row.data_kept_at,
            autodelete_warned_at: row.autodelete_warned_at,
            provider,
            billing,
            server_now,
        })
    }
}

/// The view row with the clock it was computed at. Every organization has a
/// row; a missing one or a NULL label the view always fills is corrupt data.
pub(crate) async fn billing_state(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<(BillingState, chrono::DateTime<chrono::Utc>), TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_billing_state*/ SELECT billing_state,ingest_allowed_from,ingest_stops_at,trial_available,past_due_since,current_period_end,cancel_at_period_end,canceled_at,unpaid_since,now() AS server_now FROM public.organization_billing_state WHERE organization_id=$1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let row = row.ok_or_else(stored)?;
    let state = BillingState {
        billing_state: row.billing_state.ok_or_else(stored)?,
        ingest_allowed_from: row.ingest_allowed_from,
        ingest_stops_at: row.ingest_stops_at,
        trial_available: row.trial_available.ok_or_else(stored)?,
        past_due_since: row.past_due_since,
        current_period_end: row.current_period_end,
        // No subscription row: the view's NULL means «not cancelled».
        cancel_at_period_end: row.cancel_at_period_end.unwrap_or(false),
        canceled_at: row.canceled_at,
        unpaid_since: row.unpaid_since,
    };
    Ok((state, row.server_now.ok_or(TenancyError::Unavailable)?))
}

pub(crate) fn stored() -> TenancyError {
    crate::auth::AuthError::stored().into()
}

/// 429 before 409: the daily creation budget, then the owned-organization cap.
async fn creation_limits(tx: &mut Tx<'_>, creator: Uuid) -> Result<(), TenancyError> {
    let recent=sqlx::query!("/*cp:tenancy_created_recent*/ SELECT created_at FROM public.organization WHERE created_by=$1 AND created_at>now()-interval '24 hours' ORDER BY created_at",creator).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    if recent.len() >= CREATIONS_PER_DAY {
        let now = transaction::now(tx).await?;
        let frees_at = recent[recent.len() - CREATIONS_PER_DAY].created_at + Duration::hours(24);
        let retry_after = (frees_at - now).num_seconds().clamp(1, 86_400) as u64;
        return Err(TenancyError::RateLimited {
            retry_after,
            scope: RateScope::User,
        });
    }
    // Memberships of a `deleted` organization are gone, so owner rows count
    // exactly the organizations not yet deleted.
    let owned=sqlx::query!("/*cp:tenancy_owned*/ SELECT organization_id FROM public.membership WHERE user_id=$1 AND role='owner'",creator).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    if owned.len() >= OWNED_LIMIT {
        return Err(TenancyError::LimitExceeded);
    }
    memberships_room(tx, creator).await
}

/// 409 `limit_exceeded` once the user belongs to 100 organizations, the
/// length of `listOrganizations` and `CurrentSession.organizations`. Callers
/// hold the user's row lock, so two joins cannot both take the last place.
pub(crate) async fn memberships_room(tx: &mut Tx<'_>, user: Uuid) -> Result<(), TenancyError> {
    let cap = i64::try_from(MEMBERSHIPS_PER_USER).map_err(|_| TenancyError::Unavailable)?;
    if membership_count_up_to(tx, user, cap).await? >= MEMBERSHIPS_PER_USER {
        return Err(TenancyError::LimitExceeded);
    }
    Ok(())
}

/// A bounded, nonlocking read, also used under deleteMe's user lock to detect
/// memberships committed after its earlier DELETE snapshot.
pub(crate) async fn membership_count_up_to(
    tx: &mut Tx<'_>,
    user: Uuid,
    cap: i64,
) -> Result<usize, TenancyError> {
    let joined=sqlx::query!("/*cp:tenancy_memberships_cap*/ SELECT organization_id FROM public.membership WHERE user_id=$1 LIMIT $2",user,cap).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(joined.len())
}
