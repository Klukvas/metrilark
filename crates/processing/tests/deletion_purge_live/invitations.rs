//! An organization that invited people can be purged: the invitations' tokens
//! and letters (`ON DELETE RESTRICT` children) go with them in the purge's
//! own transaction, not after the janitor's 48 h / 7 day periods, which are
//! longer than the purge deadline. Found on the stand 2026-12-20: SQLSTATE
//! 23001 on every attempt until the job ran out of attempts.
use crate::fixture::Database;
use crate::lifecycle::{organization, request};
use crate::seed::{due_now, fence};
use crate::support::runner_pool;
use crate::{open_job, purging};
use metrilark_processing::deletion::purge::ControlPlanePurge;
use metrilark_processing::deletion::steps::{Step, StepOutcome};
use sqlx::PgPool;
use uuid::Uuid;

/// The invitation shapes a purge meets: `(invitation state, invitation
/// expired, letter state, token consumed)`.
pub(crate) const SHAPES: [(&str, bool, &str, bool); 4] = [
    // Pending, its letter queued and its token live.
    ("pending", false, "pending", false),
    // Revoked at the request after its letter went out.
    ("revoked", false, "sent", true),
    // Accepted: the token was used.
    ("accepted", false, "sent", true),
    // Expired but not yet swept by the janitor.
    ("pending", true, "deferred", false),
];

/// One invitation of `organization` with its letter and the token it carried.
pub(crate) async fn invitation(
    db: &PgPool,
    organization: Uuid,
    inviter: Uuid,
    shape: (&str, bool, &str, bool),
) -> Uuid {
    let (state, expired, letter, consumed) = shape;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.invitation (organization_id,email,email_canonical,role,state,invited_by,expires_at,closed_at) \
         VALUES ($1,$5,$5,'viewer',$2,$3,\
                 CASE WHEN $4 THEN now()-interval '1 hour' ELSE now()+interval '7 days' END,\
                 CASE WHEN $2 IN ('accepted','revoked') THEN now() END) RETURNING id",
    )
    .bind(organization)
    .bind(state)
    .bind(inviter)
    .bind(expired)
    .bind(format!("invitee-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("invitation");
    let outbox: Uuid = sqlx::query_scalar(
        "INSERT INTO public.notification_outbox (kind,invitation_id,organization_id,recipient_limit_hmac,state,attempts,sent_at) \
         VALUES ('invitation',$1,$2,public.gen_random_bytes(32),$3,CASE WHEN $3='pending' THEN 0 ELSE 1 END,\
                 CASE WHEN $3='sent' THEN now() END) RETURNING id",
    )
    .bind(id)
    .bind(organization)
    .bind(letter)
    .fetch_one(db)
    .await
    .expect("invitation letter");
    sqlx::query(
        "INSERT INTO public.one_time_token (kind,invitation_id,token_hash,expires_at,consumed_at,outbox_id) \
         VALUES ('invitation',$1,public.gen_random_bytes(32),now()+interval '7 days',CASE WHEN $2 THEN now() END,$3)",
    )
    .bind(id)
    .bind(consumed)
    .bind(outbox)
    .execute(db)
    .await
    .expect("invitation token");
    id
}

/// Invitations, letters and tokens still present for these invitations.
pub(crate) async fn left(db: &PgPool, invitations: &[Uuid]) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.invitation WHERE id=ANY($1)),\
                (SELECT count(*) FROM public.notification_outbox WHERE invitation_id=ANY($1)),\
                (SELECT count(*) FROM public.one_time_token WHERE invitation_id=ANY($1))",
    )
    .bind(invitations)
    .fetch_one(db)
    .await
    .expect("invitation rows")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn organization_purge_removes_invitations_with_their_tokens_and_letters() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let kept = organization(db).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    purging(db, job).await;
    let mut purged = Vec::new();
    for shape in SHAPES {
        purged.push(invitation(db, org.id, org.owner, shape).await);
    }
    let neighbour = [invitation(db, kept.id, kept.owner, SHAPES[0]).await];
    let pool = runner_pool(db).await;
    let step = ControlPlanePurge::new(pool.clone());
    let job = open_job(&pool, job).await;

    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    assert_eq!(left(db, &purged).await, (0, 0, 0));
    assert_eq!(
        left(db, &neighbour).await,
        (1, 1, 1),
        "another organization's invitation stays"
    );
    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done), "idempotent");
}

/// Stands in for a letter written for an invitation between the removal of
/// its letters and the delete of the invitation: the delete meets a fresh
/// `ON DELETE RESTRICT` child (SQLSTATE 23001).
const LATE_LETTER: &str = "
CREATE FUNCTION public.test_late_letter() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
BEGIN
  INSERT INTO public.notification_outbox (kind,invitation_id,organization_id,recipient_limit_hmac)
  VALUES ('invitation',OLD.id,OLD.organization_id,public.gen_random_bytes(32));
  RETURN OLD;
END $$;
CREATE TRIGGER test_late_letter BEFORE DELETE ON public.invitation
FOR EACH ROW EXECUTE FUNCTION public.test_late_letter();";

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn organization_purge_waits_one_cycle_for_a_late_invitation_letter() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    purging(db, job).await;
    let invited = [invitation(db, org.id, org.owner, SHAPES[0]).await];
    sqlx::raw_sql(LATE_LETTER)
        .execute(db)
        .await
        .expect("late letter trigger");
    let pool = runner_pool(db).await;
    let step = ControlPlanePurge::new(pool.clone());
    let job = open_job(&pool, job).await;

    assert_eq!(step.run(&job).await, Ok(StepOutcome::Pending));
    assert_eq!(
        left(db, &invited).await,
        (1, 1, 1),
        "the savepoint rolled back"
    );
    sqlx::raw_sql("DROP TRIGGER test_late_letter ON public.invitation")
        .execute(db)
        .await
        .expect("drop the trigger");
    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    assert_eq!(left(db, &invited).await, (0, 0, 0));
}
