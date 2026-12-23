//! Rows a restored copy may bring back: live sessions, unconsumed tokens of
//! every kind, pending email changes and addresses of old invitations.
//! Written by the fixture's superuser, read back the same way.

use sqlx::PgPool;
use uuid::Uuid;

fn hash() -> Vec<u8> {
    [Uuid::new_v4().into_bytes(), Uuid::new_v4().into_bytes()].concat()
}

pub async fn user(db: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Restore') RETURNING id",
    )
    .bind(format!("restore-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user")
}

/// An organization owned by `owner`: the owner check runs at COMMIT.
pub async fn organization(db: &PgPool, owner: Uuid) -> Uuid {
    let mut tx = db.begin().await.expect("seed tx");
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Restore',$1,true) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    id
}

/// A session; `revoked` is the reason of an earlier revoke, kept as it was.
pub async fn session(db: &PgPool, user: Uuid, revoked: Option<&str>) {
    sqlx::query(
        "INSERT INTO public.auth_session (id_hash,user_id,idle_expires_at,absolute_expires_at,device_label,revoked_at,revoke_reason) \
         VALUES ($1,$2,now()+interval '1 day',now()+interval '30 days','Restore',CASE WHEN $3::text IS NULL THEN NULL ELSE now()-interval '1 hour' END,$3)",
    )
    .bind(hash())
    .bind(user)
    .bind(revoked)
    .execute(db)
    .await
    .expect("session");
}

#[derive(Clone, Copy)]
pub enum Source {
    User(Uuid),
    Invitation(Uuid),
    Registration(Uuid),
}

/// A token expiring in a day; `consumed` marks it used an hour ago.
pub async fn token(db: &PgPool, kind: &str, source: Source, consumed: bool) -> Uuid {
    let (user, invitation, registration) = match source {
        Source::User(id) => (Some(id), None, None),
        Source::Invitation(id) => (None, Some(id), None),
        Source::Registration(id) => (None, None, Some(id)),
    };
    let new_email = (kind == "email_change").then_some("next@example.test");
    sqlx::query_scalar(
        "INSERT INTO public.one_time_token (kind,user_id,invitation_id,registration_request_id,token_hash,expires_at,consumed_at,new_email,new_email_canonical,email_change_seq) \
         VALUES ($1,$2,$3,$4,$5,now()+interval '1 day',CASE WHEN $6 THEN now()-interval '1 hour' END,$7,$7,CASE WHEN $7::text IS NULL THEN NULL ELSE 0 END) RETURNING id",
    )
    .bind(kind)
    .bind(user)
    .bind(invitation)
    .bind(registration)
    .bind(hash())
    .bind(consumed)
    .bind(new_email)
    .fetch_one(db)
    .await
    .expect("token")
}

pub async fn registration(db: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.registration_request (email,email_canonical) VALUES ('signup@example.test','signup@example.test') RETURNING id",
    )
    .fetch_one(db)
    .await
    .expect("registration request")
}

/// An invitation with an address; `closed_days_ago` closes it as expired.
pub async fn invitation(db: &PgPool, org: Uuid, by: Uuid, closed_days_ago: Option<i32>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.invitation (organization_id,email,email_canonical,role,state,invited_by,closed_at) \
         VALUES ($1,'guest@example.test','guest@example.test','viewer',CASE WHEN $3::int IS NULL THEN 'pending' ELSE 'expired' END,$2,now()-make_interval(days => $3)) RETURNING id",
    )
    .bind(org)
    .bind(by)
    .bind(closed_days_ago)
    .fetch_one(db)
    .await
    .expect("invitation")
}

pub async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.expect(sql)
}

pub async fn invitation_address(db: &PgPool, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT email FROM public.invitation WHERE id=$1")
        .bind(id)
        .fetch_one(db)
        .await
        .expect("invitation address")
}

/// `(details, actor_kind)` of every operator event of one action, oldest first.
pub async fn audit(db: &PgPool, action: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT details::text,actor_kind FROM public.operator_event WHERE action=$1 ORDER BY at,id",
    )
    .bind(action)
    .fetch_all(db)
    .await
    .expect("operator events")
}
