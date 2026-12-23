//! Billing reads (4-04 S7): the catalog, the subscription screen and one
//! checkout. None of them asks the provider (D-7b): a GET answers while the
//! provider is down and while billing is read-only.
use crate::auth::transaction::Tx;
use crate::tenancy::orgs::{billing_state, stored};
use crate::tenancy::{KeptData, PgTenancy, TenancyError};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// `PlanList.maxItems`.
const CATALOG_LIMIT: i64 = 20;

/// `Money`: price columns of `plan`, NULL until the owner sets them (O-5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub amount_minor: i64,
    pub currency: String,
}

/// One `plan` row of the catalog (`internal` is never one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub included_events: Option<i64>,
    pub stop_point_pct: Option<i32>,
    pub trusted_stop_pct: Option<i32>,
    pub tolerance: Option<i64>,
    pub staging_limit: Option<i64>,
    pub self_serve: bool,
    pub price: Option<Price>,
}

/// One stored checkout with the database clock it was read at.
#[derive(Clone)]
pub struct CheckoutView {
    pub id: Uuid,
    pub plan_id: String,
    pub state: String,
    pub url: Option<String>,
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub server_now: DateTime<Utc>,
}

/// The URL is the provider's session page: it stays out of `Debug`.
impl std::fmt::Debug for CheckoutView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckoutView")
            .field("id", &self.id)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// What the provider side adds to a subscription screen: the stored row's
/// plans, a live `pending` checkout and the price of the shown plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderFacts {
    /// `subscription.plan_id`; none without a provider subscription row.
    pub subscription_plan_id: Option<String>,
    pub scheduled_plan_id: Option<String>,
    /// The plan of a `pending` checkout younger than its `expires_at`.
    pub live_checkout_plan_id: Option<String>,
    /// Price of the plan the screen shows: the live checkout's, else the
    /// subscription's.
    pub price: Option<Price>,
}

impl PgTenancy {
    /// `listPlans`: every tier but `internal`; trial first, then by Q.
    pub async fn plan_catalog(&self) -> Result<Vec<CatalogEntry>, TenancyError> {
        let rows=sqlx::query!("/*cp:billing_plan_catalog*/ SELECT id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve,price_minor,currency FROM public.plan WHERE id<>'internal' ORDER BY id='trial' DESC,included_events,id LIMIT $1",CATALOG_LIMIT).fetch_all(&self.pool).await.map_err(TenancyError::db)?;
        Ok(rows
            .into_iter()
            .map(|row| CatalogEntry {
                price: price(row.price_minor, row.currency),
                id: row.id,
                name: row.name,
                included_events: row.included_events,
                stop_point_pct: row.stop_point_pct,
                trusted_stop_pct: row.trusted_stop_pct,
                tolerance: row.tolerance,
                staging_limit: row.staging_limit,
                self_serve: row.self_serve,
            })
            .collect())
    }

    /// `getSubscription` of an admitted owner, in one read-only snapshot.
    pub async fn subscription_view(&self, organization: Uuid) -> Result<KeptData, TenancyError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(TenancyError::db)?;
        let org=sqlx::query!("/*cp:billing_subscription_organization*/ SELECT created_at,trial_started_at,data_kept_at,autodelete_warned_at FROM public.organization WHERE id=$1",organization).fetch_optional(&mut *tx).await.map_err(TenancyError::db)?.ok_or_else(stored)?;
        let (billing, server_now) = billing_state(&mut tx, organization).await?;
        let provider = provider_facts(&mut tx, organization).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(KeptData {
            created_at: org.created_at,
            trial_started_at: org.trial_started_at,
            data_kept_at: org.data_kept_at,
            autodelete_warned_at: org.autodelete_warned_at,
            provider,
            billing,
            server_now,
        })
    }

    /// `getCheckout`: a checkout of another organization is not found.
    pub async fn checkout(
        &self,
        organization: Uuid,
        checkout: Uuid,
    ) -> Result<CheckoutView, TenancyError> {
        let row=sqlx::query!("/*cp:billing_checkout_view*/ SELECT id,plan_id,state,url,error_code,created_at,expires_at,now() AS server_now FROM public.checkout WHERE id=$1 AND organization_id=$2",checkout,organization).fetch_optional(&self.pool).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
        Ok(CheckoutView {
            id: row.id,
            plan_id: row.plan_id,
            state: row.state,
            url: row.url,
            error_code: row.error_code,
            created_at: row.created_at,
            expires_at: row.expires_at,
            server_now: row.server_now.ok_or(TenancyError::Unavailable)?,
        })
    }
}

/// The provider side of a subscription screen, in the caller's transaction.
pub(crate) async fn provider_facts(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<ProviderFacts, TenancyError> {
    let row=sqlx::query!("/*cp:billing_subscription_row*/ SELECT plan_id,scheduled_plan_id FROM public.subscription WHERE organization_id=$1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    // The rule of `createCheckout`: `pending` and younger than `expires_at`.
    let live=sqlx::query!("/*cp:billing_live_checkout*/ SELECT plan_id FROM public.checkout WHERE organization_id=$1 AND state='pending' AND expires_at>now()",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let (subscription_plan_id, scheduled_plan_id) =
        row.map_or((None, None), |r| (Some(r.plan_id), r.scheduled_plan_id));
    let live_checkout_plan_id = live.map(|r| r.plan_id);
    let shown = live_checkout_plan_id
        .as_ref()
        .or(subscription_plan_id.as_ref());
    let price = match shown {
        Some(plan) => plan_price(tx, plan).await?,
        None => None,
    };
    Ok(ProviderFacts {
        subscription_plan_id,
        scheduled_plan_id,
        live_checkout_plan_id,
        price,
    })
}

pub(super) async fn plan_price(tx: &mut Tx<'_>, plan: &str) -> Result<Option<Price>, TenancyError> {
    let row = sqlx::query!(
        "/*cp:billing_plan_price*/ SELECT price_minor,currency FROM public.plan WHERE id=$1",
        plan
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    Ok(row.and_then(|r| price(r.price_minor, r.currency)))
}

/// The pair is NULL together (CHECK `plan_price_currency_pair`).
fn price(amount_minor: Option<i64>, currency: Option<String>) -> Option<Price> {
    Some(Price {
        amount_minor: amount_minor?,
        currency: currency?,
    })
}
