//! Invitation limits and letter budgets (ADR-0003 п. 8): 50 pending, 500
//! members plus pending invitations, 100 organizations per user, the
//! organization's daily letters from the plan and the sender's 30 a day.
use super::super::{Person, World, random_hex};
use super::invitations::address;
use metrilark_control::authz::Role;
use metrilark_control::plan::StubPlan;
use metrilark_storage::tenancy::{RateScope, TenancyError};
use uuid::Uuid;

/// Fixture users made in one statement, as members of `org` with `role`.
async fn bulk_members(w: &World, org: Uuid, count: i32) {
    let sql = "WITH made AS (INSERT INTO public.user (email,email_canonical) SELECT e,e FROM (SELECT 'tenancy105-bulk-'||$2||'-'||g||'@example.test' AS e FROM generate_series(1,$3) g) s RETURNING id) INSERT INTO public.membership (organization_id,user_id,role) SELECT $1,id,'viewer' FROM made";
    let insert = sqlx::query(sql).bind(org).bind(random_hex()).bind(count);
    insert.execute(&w.db).await.expect("bulk members");
}

fn limit_exceeded<T: std::fmt::Debug>(result: Result<T, TenancyError>, what: &str) {
    assert!(
        matches!(result, Err(TenancyError::LimitExceeded)),
        "{what}: {result:?}"
    );
}

pub(crate) async fn pending_and_seats(w: &World) {
    let owner = w.person("inv-limit-owner").await;
    let org = w.organization(&owner).await;
    // Forty-nine pending ones straight in the table: the daily letter budget
    // would stop the API long before fifty.
    let sql = "INSERT INTO public.invitation (organization_id,email,email_canonical,role,invited_by) SELECT $1,e,e,'viewer',$2 FROM (SELECT 'tenancy105-pending-'||g||'@example.test' AS e FROM generate_series(1,49) g) s";
    let insert = sqlx::query(sql).bind(org).bind(owner.id);
    insert.execute(&w.db).await.expect("pending invitations");
    let fiftieth = w
        .invite(&owner, org, &address("fiftieth"), Role::Viewer)
        .await;
    fiftieth.expect("the fiftieth pending invitation fits");
    let over = w.invite(&owner, org, &address("over"), Role::Viewer).await;
    limit_exceeded(over, "51st pending");
    seats(w).await;
}

/// 496 members and 3 pending invitations leave room for one more: 500 seats.
async fn seats(w: &World) {
    let owner = w.person("inv-seat-owner").await;
    let org = w.organization(&owner).await;
    bulk_members(w, org, 495).await;
    let mut last = Uuid::nil();
    for n in 0..4 {
        let email = address(&format!("seat{n}"));
        let invited = w.invite(&owner, org, &email, Role::Viewer).await;
        last = invited.expect("a free seat").id;
    }
    let full = w
        .invite(&owner, org, &address("seat-full"), Role::Viewer)
        .await;
    limit_exceeded(full, "500 seats");
    // Members alone fill the organization: acceptance is refused as well.
    bulk_members(w, org, 4).await;
    let token = w.mint(last).await;
    let accept = w.accept_new(&token.digest(), None).await;
    limit_exceeded(accept, "accept into a full organization");
    let lookup = w.tenancy.lookup_invitation(&token.digest()).await;
    assert!(lookup.is_ok(), "the refused acceptance kept the token");
}

/// 100 organizations per user: creating or joining a 101st is refused.
pub(crate) async fn memberships_per_user(w: &World) {
    let busy = w.person("inv-busy").await;
    let founder = w.person("inv-founder").await;
    let bulk_owner = w.person("inv-bulk-owner").await;
    let sql = "WITH made AS (INSERT INTO public.organization (name,created_by) SELECT 'Bulk',$2 FROM generate_series(1,100) RETURNING id), owners AS (INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$2,'owner' FROM made) INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$1,'viewer' FROM made";
    let insert = sqlx::query(sql).bind(busy.id).bind(bulk_owner.id);
    insert.execute(&w.db).await.expect("100 memberships");
    let listed = w.tenancy.organizations(busy.id).await.expect("list");
    assert_eq!(listed.len(), 100, "the whole list, uncut");
    let create = w
        .tenancy
        .create_organization(&busy.digest, "One more", &StubPlan)
        .await;
    limit_exceeded(create, "101st organization");
    let org = w.organization(&founder).await;
    let invited = w.invite(&founder, org, &busy.email, Role::Viewer).await;
    let token = w.mint(invited.expect("invitation").id).await;
    let accept = w
        .tenancy
        .accept_invitation(&token.digest(), &busy.digest)
        .await;
    limit_exceeded(accept, "joining a 101st organization");
    assert_eq!(w.role_of(org, busy.id).await, None);
}

fn rate_limited<T: std::fmt::Debug>(result: Result<T, TenancyError>, expected: RateScope) {
    match result {
        Err(TenancyError::RateLimited { retry_after, scope }) => {
            assert_eq!(scope, expected);
            assert!((1..=86_400).contains(&retry_after), "{retry_after}");
        }
        other => panic!("expected 429 {expected:?}, got {other:?}"),
    }
}

async fn invite_many(w: &World, sender: &Person, org: Uuid, count: usize) {
    for n in 0..count {
        let email = address(&format!("budget{n}"));
        let invited = w.invite(sender, org, &email, Role::Viewer).await;
        invited.expect("within the budgets");
    }
}

/// Ten letters a day for an organization without a subscription (plan stub),
/// thirty a day for one sender across organizations.
pub(crate) async fn letter_budgets(w: &World) {
    let sender = w.person("inv-sender").await;
    let first = w.organization(&sender).await;
    invite_many(w, &sender, first, 10).await;
    let over = w
        .invite(&sender, first, &address("org-over"), Role::Viewer)
        .await;
    rate_limited(over, RateScope::Organization);
    for _ in 0..2 {
        let org = w.organization(&sender).await;
        invite_many(w, &sender, org, 10).await;
    }
    let fourth = w.organization(&sender).await;
    let over = w
        .invite(&sender, fourth, &address("sender-over"), Role::Viewer)
        .await;
    rate_limited(over, RateScope::Sender);
    // Another owner of the same organization has their own sender budget.
    let partner = w.person("inv-partner").await;
    w.join(fourth, &partner, Role::Owner).await;
    let invited = w
        .invite(&partner, fourth, &address("partner"), Role::Viewer)
        .await;
    invited.expect("a different sender");
}
