//! Concurrent membership changes: the owner-row lock serializes them, and no
//! interleaving leaves an organization without an owner.
use super::super::{World, rule};
use metrilark_control::authz::{Denial, Role};
use metrilark_storage::tenancy::TenancyError;
use uuid::Uuid;

async fn owners(w: &World, org: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id")
        .bind(org)
        .fetch_all(&w.db)
        .await
        .expect("owners")
}

/// Two owners remove each other, then two owners demote each other, at once.
pub(crate) async fn concurrent_owners(w: &World) {
    for round in 0..10 {
        let p = w.person("race-p").await;
        let q = w.person("race-q").await;
        let org = w.organization(&p).await;
        w.join(org, &q, Role::Owner).await;
        let t = &w.tenancy;
        let (first, second) = if round % 2 == 0 {
            tokio::join!(
                t.remove_member(&p.digest, rule("removeMember"), org, q.id),
                t.remove_member(&q.digest, rule("removeMember"), org, p.id),
            )
        } else {
            let grant = rule("updateMemberRole");
            let (a, b) = tokio::join!(
                t.change_role(&p.digest, grant, org, q.id, Role::Admin),
                t.change_role(&q.digest, grant, org, p.id, Role::Admin),
            );
            (a.map(|_| ()), b.map(|_| ()))
        };
        let wins = [&first, &second].iter().filter(|r| r.is_ok()).count();
        assert_eq!(wins, 1, "round {round}: {first:?} / {second:?}");
        for loser in [first, second].into_iter().filter_map(Result::err) {
            assert!(
                matches!(
                    loser,
                    TenancyError::LastOwner
                        | TenancyError::Denied(Denial::NotMember)
                        | TenancyError::Denied(Denial::InsufficientRole(Role::Owner))
                ),
                "round {round}: {loser:?}"
            );
        }
        assert_eq!(owners(w, org).await.len(), 1, "round {round}");
    }
}

/// One owner sends ownership to two members at once: exactly one transfer lands.
pub(crate) async fn concurrent_transfer(w: &World) {
    let p = w.person("transfer-p").await;
    let b = w.person("transfer-b").await;
    let c = w.person("transfer-c").await;
    let org = w.organization(&p).await;
    w.join(org, &b, Role::Admin).await;
    w.join(org, &c, Role::Viewer).await;
    w.step_up(&p).await;
    let t = &w.tenancy;
    let transfer = rule("transferOwnership");
    let (to_b, to_c) = tokio::join!(
        t.transfer_ownership(&p.digest, transfer, org, b.id, false),
        t.transfer_ownership(&p.digest, transfer, org, c.id, false),
    );
    let landed: Vec<Uuid> = [(to_b.is_ok(), b.id), (to_c.is_ok(), c.id)]
        .into_iter()
        .filter_map(|(ok, id)| ok.then_some(id))
        .collect();
    assert_eq!(landed.len(), 1, "{:?} / {:?}", to_b.err(), to_c.err());
    assert_eq!(owners(w, org).await, landed);
    assert_eq!(w.role_of(org, p.id).await.as_deref(), Some("admin"));
    let transfers = w
        .audit(org)
        .await
        .into_iter()
        .filter(|(action, _)| action == "ownership.transferred")
        .count();
    assert_eq!(transfers, 1);
    let list = match (to_b, to_c) {
        (Ok(list), _) | (_, Ok(list)) => list,
        _ => unreachable!("one landed"),
    };
    assert!(
        list.iter()
            .any(|m| m.user_id == landed[0] && m.role == Role::Owner)
    );
}
