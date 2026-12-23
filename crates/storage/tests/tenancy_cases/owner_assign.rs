//! `metrilark owner assign` (ADR-0003 п. 5 шаг 6) through the real
//! cp_operator_cli identity: one transaction or nothing.
use super::super::{Person, World, hold_seq, settings};
use metrilark_control::authz::Role;
use metrilark_storage::operator::{OwnerAssignError, PgOperator};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

const UNKNOWN: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0105);

fn operator() -> PgOperator {
    PgOperator::new(&settings("cp_operator_cli")).expect("operator")
}

/// What reconcile can leave behind: an organization whose owner rows rolled
/// back. The owner triggers would refuse that, so the fixture skips them.
async fn ownerless(w: &World, members: &[(&Person, Role)], state: &str) -> Uuid {
    let founder = w.person("oa-founder").await;
    let org = w.organization(&founder).await;
    for (person, role) in members {
        w.join(org, person, *role).await;
    }
    let mut tx = w.db.begin().await.expect("fixture tx");
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .expect("skip triggers");
    let drop = "DELETE FROM public.membership WHERE organization_id=$1 AND role='owner'";
    let drop = sqlx::query(drop).bind(org);
    drop.execute(&mut *tx).await.expect("drop owners");
    let set = "UPDATE public.organization SET lifecycle_state=$2 WHERE id=$1";
    let set = sqlx::query(set).bind(org).bind(state);
    set.execute(&mut *tx).await.expect("state");
    tx.commit().await.expect("ownerless");
    org
}

async fn journal(db: &PgPool, org: Uuid) -> Vec<(String, String, serde_json::Value)> {
    let sql = "SELECT action,actor_kind,details FROM public.operator_event WHERE target_type='organization' AND target_id=$1";
    let rows = sqlx::query_as(sql).bind(org).fetch_all(db).await;
    rows.expect("operator journal")
}

async fn owner_letters(db: &PgPool, org: Uuid) -> Vec<(Uuid, Option<String>, String)> {
    let sql = "SELECT user_id,recipient,state FROM public.notification_outbox WHERE organization_id=$1 AND kind='organization.owner_assigned' ORDER BY user_id";
    let rows = sqlx::query_as(sql).bind(org).fetch_all(db).await;
    rows.expect("letters")
}

/// The longest-standing admin becomes owner: membership, version, both
/// journals and a letter to every member by `user_id` without an address.
pub(crate) async fn assigns(w: &World) {
    let admin = w.person("oa-admin").await;
    let viewer = w.person("oa-viewer").await;
    let org = ownerless(
        w,
        &[(&admin, Role::Admin), (&viewer, Role::Viewer)],
        "active",
    )
    .await;
    let (admin_v, viewer_v) = (
        w.authz_version(admin.id).await,
        w.authz_version(viewer.id).await,
    );
    let letters = operator()
        .assign_owner(org, admin.id)
        .await
        .expect("assign");
    assert_eq!(letters, 2);
    assert_eq!(w.role_of(org, admin.id).await.as_deref(), Some("owner"));
    assert_eq!(w.authz_version(admin.id).await, admin_v + 1);
    assert_eq!(
        w.authz_version(viewer.id).await,
        viewer_v,
        "only the new owner's rights changed"
    );
    let audit = w.audit(org).await;
    assert_eq!(
        audit.last(),
        Some(&("operator.owner_assigned".into(), json!({})))
    );
    let sql = "SELECT actor_kind,actor_user_id,target_type,target_id FROM public.audit_event WHERE organization_id=$1 AND action='operator.owner_assigned'";
    let row: (String, Option<Uuid>, String, Option<Uuid>) = sqlx::query_as(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("audit row");
    assert_eq!(
        row,
        ("operator".into(), None, "user".into(), Some(admin.id))
    );
    let entry = (
        "owner.assign".into(),
        "operator".into(),
        json!({"user_id": admin.id.to_string()}),
    );
    assert_eq!(journal(&w.db, org).await, [entry]);
    let mut expected: Vec<_> = [admin.id, viewer.id]
        .into_iter()
        .map(|id| (id, None, "pending".to_owned()))
        .collect();
    expected.sort();
    assert_eq!(owner_letters(&w.db, org).await, expected);
}

/// A non-member named in a written request is inserted as owner.
pub(crate) async fn assigns_non_member(w: &World) {
    let viewer = w.person("oa-nm-viewer").await;
    let outsider = w.person("oa-nm-outsider").await;
    let org = ownerless(w, &[(&viewer, Role::Viewer)], "active").await;
    operator()
        .assign_owner(org, outsider.id)
        .await
        .expect("assign");
    assert_eq!(w.role_of(org, outsider.id).await.as_deref(), Some("owner"));
    assert_eq!(owner_letters(&w.db, org).await.len(), 2);
}

/// Every refusal leaves the organization, the user and both journals as they were.
pub(crate) async fn refusals(w: &World) {
    let admin = w.person("oa-ref-admin").await;
    let org = ownerless(w, &[(&admin, Role::Admin)], "active").await;
    let owned_by = w.person("oa-ref-owner").await;
    let owned = w.organization(&owned_by).await;
    let fenced = ownerless(w, &[(&admin, Role::Admin)], "deleting.fenced").await;
    let deleted = w.person("oa-ref-deleted").await;
    let scrub = "UPDATE public.user SET state='deleted',deleted_at=now(),email=NULL,email_canonical=NULL,name=NULL WHERE id=$1";
    sqlx::query(scrub)
        .bind(deleted.id)
        .execute(&w.db)
        .await
        .expect("deleted user");
    let held = w.person("oa-ref-held").await;
    let hold = "INSERT INTO public.registry_hold (registry_seq,kind,user_id) VALUES ($1,'user',$2)";
    let hold = sqlx::query(hold).bind(hold_seq()).bind(held.id);
    hold.execute(&w.db).await.expect("hold");
    let before = w.authz_version(admin.id).await;
    for (target, user, expected) in [
        (owned, admin.id, "owner_exists"),
        (owned, owned_by.id, "owner_exists"),
        (UNKNOWN, admin.id, "organization_not_found"),
        (fenced, admin.id, "organization_not_active"),
        (org, UNKNOWN, "user_not_found"),
        (org, deleted.id, "user_not_active"),
        (org, held.id, "user_held"),
        (Uuid::nil(), admin.id, "invalid_input"),
    ] {
        let error = operator()
            .assign_owner(target, user)
            .await
            .expect_err(expected);
        let code = match &error {
            OwnerAssignError::Storage(inner) => inner.to_string(),
            other => other.to_string(),
        };
        assert_eq!(code, expected, "{target} {user}");
    }
    assert_eq!(w.authz_version(admin.id).await, before);
    assert_eq!(w.role_of(org, admin.id).await.as_deref(), Some("admin"));
    for untouched in [org, owned, fenced] {
        assert!(journal(&w.db, untouched).await.is_empty());
        assert!(owner_letters(&w.db, untouched).await.is_empty());
    }
    assert!(w.role_of(org, held.id).await.is_none());
}

/// Two operators racing for the same organization: exactly one owner.
pub(crate) async fn concurrent(w: &World) {
    let first = w.person("oa-race-a").await;
    let second = w.person("oa-race-b").await;
    let org = ownerless(
        w,
        &[(&first, Role::Admin), (&second, Role::Admin)],
        "active",
    )
    .await;
    let (a, b) = (operator(), operator());
    let (left, right) = tokio::join!(
        a.assign_owner(org, first.id),
        b.assign_owner(org, second.id)
    );
    let refused = [&left, &right]
        .into_iter()
        .filter(|r| matches!(r, Err(OwnerAssignError::OwnerExists)))
        .count();
    assert!(left.is_ok() != right.is_ok(), "{left:?} {right:?}");
    assert_eq!(refused, 1);
    let sql = "SELECT count(*) FROM public.membership WHERE organization_id=$1 AND role='owner'";
    let owners: i64 = sqlx::query_scalar(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("owners");
    assert_eq!(owners, 1);
    assert_eq!(journal(&w.db, org).await.len(), 1);
}

/// Additional memberships without exercising the separate creation budget.
async fn bulk_memberships(w: &World, user: Uuid, count: i32) {
    let founder = w.person("oa-bulk-founder").await;
    let sql = "WITH made AS (INSERT INTO public.organization (name,created_by) SELECT 'Bulk',$2 FROM generate_series(1,$3) RETURNING id), owners AS (INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$2,'owner' FROM made) INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$1,'viewer' FROM made";
    sqlx::query(sql)
        .bind(user)
        .bind(founder.id)
        .bind(count)
        .execute(&w.db)
        .await
        .expect("bulk memberships");
}

async fn membership_count(w: &World, user: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.membership WHERE user_id=$1")
        .bind(user)
        .fetch_one(&w.db)
        .await
        .expect("memberships")
}

/// The 100th membership fits; a 101st rolls the whole assignment back.
pub(crate) async fn membership_limit(w: &World) {
    let user = w.person("oa-limit-user").await;
    bulk_memberships(w, user.id, 99).await;
    let last = ownerless(w, &[], "active").await;
    operator().assign_owner(last, user.id).await.expect("100th");
    assert_eq!(membership_count(w, user.id).await, 100);
    let over = ownerless(w, &[], "active").await;
    let version = w.authz_version(user.id).await;
    let audit = w.audit(over).await;
    let result = operator().assign_owner(over, user.id).await;
    assert!(
        matches!(result, Err(OwnerAssignError::MembershipLimit)),
        "{result:?}"
    );
    assert_eq!(w.authz_version(user.id).await, version);
    assert!(w.role_of(over, user.id).await.is_none());
    assert_eq!(w.audit(over).await, audit);
    assert!(journal(&w.db, over).await.is_empty());
    assert!(owner_letters(&w.db, over).await.is_empty());
}

/// Promoting an existing member at the cap adds no organization.
pub(crate) async fn promotion_at_membership_limit(w: &World) {
    let user = w.person("oa-promotion-user").await;
    bulk_memberships(w, user.id, 99).await;
    let org = ownerless(w, &[(&user, Role::Viewer)], "active").await;
    assert_eq!(membership_count(w, user.id).await, 100);
    operator()
        .assign_owner(org, user.id)
        .await
        .expect("promotion");
    assert_eq!(w.role_of(org, user.id).await.as_deref(), Some("owner"));
    assert_eq!(membership_count(w, user.id).await, 100);
}

/// Two different ownerless organizations compete for the same last place.
pub(crate) async fn concurrent_membership_limit(w: &World) {
    let user = w.person("oa-cap-race").await;
    bulk_memberships(w, user.id, 99).await;
    let first = ownerless(w, &[], "active").await;
    let second = ownerless(w, &[], "active").await;
    let version = w.authz_version(user.id).await;
    let (a, b) = (operator(), operator());
    let (left, right) = tokio::join!(
        a.assign_owner(first, user.id),
        b.assign_owner(second, user.id)
    );
    assert!(left.is_ok() != right.is_ok(), "{left:?} {right:?}");
    let refused = [&left, &right]
        .into_iter()
        .filter(|result| matches!(result, Err(OwnerAssignError::MembershipLimit)))
        .count();
    assert_eq!(refused, 1, "{left:?} {right:?}");
    assert_eq!(membership_count(w, user.id).await, 100);
    assert_eq!(w.authz_version(user.id).await, version + 1);
    let loser = if left.is_err() { first } else { second };
    assert!(w.role_of(loser, user.id).await.is_none());
    assert!(journal(&w.db, loser).await.is_empty());
    assert!(owner_letters(&w.db, loser).await.is_empty());
}

/// Only cp_operator_cli runs it: the facade refuses other identities and the
/// operator journal refuses their writes.
pub(crate) async fn only_operator() {
    for role in ["cp_api", "cp_janitor", "cp_readonly"] {
        assert!(PgOperator::new(&settings(role)).is_err(), "{role}");
        let pool = super::super::role_pool(role).await;
        let sql = "INSERT INTO public.operator_event (actor_kind,target_type,target_id,action) VALUES ('operator','organization',$1,'owner.assign')";
        let denied = sqlx::query(sql).bind(UNKNOWN).execute(&pool).await;
        match denied {
            Err(sqlx::Error::Database(e)) => assert_eq!(e.code().as_deref(), Some("42501")),
            other => panic!("{role} wrote the operator journal: {other:?}"),
        }
        pool.close().await;
    }
}
