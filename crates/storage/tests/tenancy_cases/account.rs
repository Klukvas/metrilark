//! Account deletion (ADR-0003 п. 16) through `account_delete_request`.
use super::super::{Person, World, rule};
use metrilark_control::authz::Role;
use metrilark_storage::tenancy::TenancyError;
use uuid::Uuid;

/// A project with one environment so exports have somewhere to belong.
async fn project(w: &World, org: Uuid) -> Uuid {
    let sql = "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id";
    sqlx::query_scalar(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("project")
}

async fn exports(w: &World, org: Uuid, user: &Person) {
    let project = project(w, org).await;
    let sql = "INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) VALUES ($1,$2,1,$3,$4,'{}',$5,$6)";
    for (state, key) in [
        ("queued", None),
        ("running", Some(vec![1u8; 32])),
        ("ready", Some(vec![2u8; 32])),
        ("failed", None),
    ] {
        let expires = (state == "ready").then(|| chrono::Utc::now() + chrono::Duration::days(7));
        let insert = sqlx::query(sql)
            .bind(org)
            .bind(project)
            .bind(user.id)
            .bind(state)
            .bind(key)
            .bind(expires);
        insert.execute(&w.db).await.expect("export");
    }
}

/// The only owner is refused with the blocking organization; a co-owner
/// unblocks it. The deletion then clears the user in one transaction.
pub(crate) async fn delete_account(w: &World) {
    let leaving = w.person("acc-leaving").await;
    let partner = w.person("acc-partner").await;
    let org = w.organization(&leaving).await;
    exports(w, org, &leaving).await;
    let pending = "INSERT INTO public.notification_outbox (kind,user_id,recipient_limit_hmac) VALUES ('password.changed',$1,decode(repeat('ab',32),'hex'))";
    sqlx::query(pending)
        .bind(leaving.id)
        .execute(&w.db)
        .await
        .expect("pending letter");
    assert!(matches!(
        w.tenancy.delete_account(&leaving.digest).await,
        Err(TenancyError::ReauthenticationRequired)
    ));
    w.step_up(&leaving).await;
    match w.tenancy.delete_account(&leaving.digest).await {
        Err(TenancyError::SoleOwner(orgs)) => assert_eq!(orgs, [org]),
        other => panic!("expected sole_owner, got {other:?}"),
    }
    w.join(org, &partner, Role::Owner).await;
    w.tenancy
        .delete_account(&leaving.digest)
        .await
        .expect("delete");
    let (state, email, name): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT state,email,name FROM public.user WHERE id=$1")
            .bind(leaving.id)
            .fetch_one(&w.db)
            .await
            .expect("user");
    assert_eq!((state.as_str(), email, name), ("deleted", None, None));
    let gone: i64 = w.scalar("SELECT (SELECT count(*) FROM public.membership WHERE user_id=$1)+(SELECT count(*) FROM public.auth_session WHERE user_id=$1)+(SELECT count(*) FROM public.authenticator WHERE user_id=$1)", leaving.id).await;
    assert_eq!(gone, 0);
    exports_closed(w, &leaving).await;
    letters_and_registry(w, &leaving, org).await;
    assert!(matches!(
        w.tenancy.delete_account(&leaving.digest).await,
        Err(TenancyError::Unauthorized)
    ));
}

/// Unfinished jobs fail with account_deleted, a ready one expires, no key stays.
async fn exports_closed(w: &World, leaving: &Person) {
    let states: Vec<(String, Option<String>, bool)> = sqlx::query_as("SELECT state,error_code,enc_identity IS NULL FROM public.export WHERE requested_by=$1 ORDER BY created_at,id").bind(leaving.id).fetch_all(&w.db).await.expect("exports");
    let expected = [
        ("failed", Some("account_deleted")),
        ("failed", Some("account_deleted")),
        ("expired", None),
        ("failed", None),
    ];
    for ((state, code, shredded), (want, want_code)) in states.iter().zip(expected) {
        assert_eq!(
            (state.as_str(), code.as_deref(), *shredded),
            (want, want_code, true)
        );
    }
}

async fn letters_and_registry(w: &World, leaving: &Person, org: Uuid) {
    let letters: Vec<(String, String, Option<String>)> = sqlx::query_as("SELECT kind,state,recipient FROM public.notification_outbox WHERE user_id=$1 ORDER BY created_at,id").bind(leaving.id).fetch_all(&w.db).await.expect("letters");
    let deleted = letters
        .iter()
        .find(|(k, ..)| k == "account.deleted")
        .expect("account.deleted queued");
    assert_eq!(
        (deleted.1.as_str(), deleted.2.as_deref()),
        ("pending", Some(leaving.email.raw()))
    );
    let other = letters
        .iter()
        .find(|(k, ..)| k == "password.changed")
        .expect("other letter");
    assert_eq!(other.1, "cancelled");
    let registry: i64 = w
        .scalar(
            "SELECT count(*) FROM public.deletion_registry WHERE kind='user' AND user_id=$1",
            leaving.id,
        )
        .await;
    assert_eq!(registry, 1);
    let removed: Vec<(String, serde_json::Value)> = w
        .audit(org)
        .await
        .into_iter()
        .filter(|(a, _)| a == "member.removed")
        .collect();
    assert_eq!(
        removed,
        [(
            "member.removed".to_owned(),
            serde_json::json!({"reason": "account_deleted"})
        )]
    );
}

/// A repeated call of the function on a deleted user changes nothing.
pub(crate) async fn idempotent(w: &World, api: &sqlx::PgPool) {
    let user = w.person("acc-twice").await;
    let call = "SELECT public.account_delete_request($1)";
    for _ in 0..2 {
        sqlx::query(call)
            .bind(user.id)
            .execute(api)
            .await
            .expect("delete");
    }
    let registry: i64 = w
        .scalar(
            "SELECT count(*) FROM public.deletion_registry WHERE kind='user' AND user_id=$1",
            user.id,
        )
        .await;
    assert_eq!(registry, 1, "the second call is a no-op");
}

/// Account deletion against concurrent role changes and a deletion request in
/// the user's organizations: the shared lock order never deadlocks.
pub(crate) async fn lock_order(w: &World) {
    for round in 0..10 {
        let user = w.person("lock-user").await;
        let peer = w.person("lock-peer").await;
        let shared = w.organization(&peer).await;
        let other = w.organization(&peer).await;
        w.join(shared, &user, Role::Owner).await;
        w.join(other, &user, Role::Admin).await;
        w.step_up(&user).await;
        w.step_up(&peer).await;
        let t = &w.tenancy;
        let (deleted, demoted, requested) = tokio::join!(
            t.delete_account(&user.digest),
            t.change_role(
                &peer.digest,
                rule("updateMemberRole"),
                other,
                user.id,
                Role::Viewer
            ),
            w.request(&peer, shared),
        );
        for (name, failed) in [
            ("delete", deleted.err()),
            ("demote", demoted.err()),
            ("request", requested.err()),
        ] {
            if let Some(error) = failed {
                assert!(
                    !matches!(error, TenancyError::Unavailable),
                    "round {round}: {name} hit {error:?}"
                );
            }
        }
    }
}
