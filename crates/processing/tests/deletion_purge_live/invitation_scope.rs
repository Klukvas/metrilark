//! `invitation_mail_purge(job)` deletes only the tokens and letters of the
//! invitations of an organization job in `deleting.purging`, and only for the
//! deletion runner: other states, project jobs and other callers are refused
//! without side effects, and a member's own tokens and mail stay.
use crate::fixture::Database;
use crate::invitations::{SHAPES, invitation, left};
use crate::lifecycle::{organization, request};
use crate::seed::{due_now, fence};
use crate::support::runner_pool;
use crate::{project_job, purging};
use sqlx::{Executor, PgPool};
use uuid::Uuid;

/// The function as `role` sees it: its result or the SQLSTATE of the refusal.
async fn call(pool: &PgPool, job: Uuid) -> Result<i32, String> {
    sqlx::query_scalar("SELECT public.invitation_mail_purge($1)")
        .bind(job)
        .fetch_one(pool)
        .await
        .map_err(|error| {
            error
                .as_database_error()
                .and_then(|error| error.code())
                .map(|code| code.into_owned())
                .expect("a database refusal")
        })
}

/// A login role without EXECUTE on the function.
async fn api_pool(admin: &PgPool) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                connection
                    .execute("SET SESSION AUTHORIZATION cp_api")
                    .await
                    .map(|_| ())
            })
        })
        .connect_with((*admin.connect_options()).clone())
        .await
        .expect("cp_api pool")
}

/// A member's recovery and e-mail change tokens and a letter about the
/// organization: none of them belongs to an invitation.
async fn member_mail(db: &PgPool, organization: Uuid, member: Uuid) -> [Uuid; 3] {
    let mut ids = [Uuid::nil(); 3];
    for (slot, kind) in ["recovery", "email_change"].into_iter().enumerate() {
        ids[slot] = sqlx::query_scalar(
            "INSERT INTO public.one_time_token (kind,user_id,token_hash,expires_at) \
             VALUES ($1,$2,public.gen_random_bytes(32),now()+interval '1 hour') RETURNING id",
        )
        .bind(kind)
        .bind(member)
        .fetch_one(db)
        .await
        .expect("member token");
    }
    ids[2] = sqlx::query_scalar(
        "INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) \
         VALUES ('organization.deletion_scheduled',$1,$2,public.gen_random_bytes(32)) RETURNING id",
    )
    .bind(member)
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("member letter");
    ids
}

async fn member_mail_left(db: &PgPool, ids: &[Uuid; 3]) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.one_time_token WHERE id=ANY($1)),\
                (SELECT count(*) FROM public.notification_outbox WHERE id=ANY($1))",
    )
    .bind(&ids[..])
    .fetch_one(db)
    .await
    .expect("member mail")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn invitation_mail_purge_refuses_other_states_kinds_and_callers() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    let invited = [invitation(db, org.id, org.owner, SHAPES[0]).await];
    let runner = runner_pool(db).await;

    assert_eq!(call(&runner, job).await, Err("22023".into()), "fenced");
    assert_eq!(left(db, &invited).await, (1, 1, 1), "nothing deleted");

    let (_, _, project) = project_job(db).await;
    fence(db, project).await.expect("fence the project");
    purging(db, project).await;
    assert_eq!(call(&runner, project).await, Err("22023".into()), "project");

    purging(db, job).await;
    let api = api_pool(db).await;
    assert_eq!(call(&api, job).await, Err("42501".into()), "cp_api");
    assert_eq!(left(db, &invited).await, (1, 1, 1), "nothing deleted");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn invitation_mail_purge_keeps_other_organizations_and_member_mail() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let other = organization(db).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    purging(db, job).await;
    let purged = [invitation(db, org.id, org.owner, SHAPES[0]).await];
    let kept = [invitation(db, other.id, other.owner, SHAPES[0]).await];
    let member = member_mail(db, org.id, org.owner).await;

    assert_eq!(call(&runner_pool(db).await, job).await, Ok(2));
    assert_eq!(
        left(db, &purged).await,
        (1, 0, 0),
        "the invitation itself is the purge's"
    );
    assert_eq!(left(db, &kept).await, (1, 1, 1), "another organization");
    assert_eq!(
        member_mail_left(db, &member).await,
        (2, 1),
        "member tokens and mail"
    );
}
