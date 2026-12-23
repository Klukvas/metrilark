//! 4-06 S5: the ready `lifecycle_advance` body on a live migrated control
//! plane (`scripts/ci.sh --only integration`): forward-only steps, the one way
//! back from verifying, and the deleted letters to the list fixed at the fence.
//! The runner's steps themselves are S14's and later; here only the database part.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../lifecycle_fence_live/seed.rs"]
mod seed;
mod steps;

use fixture::Database;
use lifecycle::{organization, request, schedule, session_as};
use seed::{INVALID_STATE, due_now, fence, member, project, property_keys, recipients, refused};
use steps::{
    BAD_TARGET, DELETED, NO_PROOF, NOT_ACKED, PURGING, VERIFYING, ack, advance, anonymise, entity,
    events, job, letters, prove, purge_organization, to_verifying,
};
use uuid::Uuid;

const PERMISSION_DENIED: &str = "42501";
/// Every product role but the runner: none of them may advance a deletion.
const FOREIGN_ROLES: [&str; 9] = [
    "cp_api",
    "cp_janitor",
    "cp_operator_cli",
    "cp_readonly",
    "cp_ingest",
    "cp_collector",
    "salt_rotator",
    "ledger_writer",
    "cp_failover",
];

async fn audit(db: &sqlx::PgPool, job: Uuid, action: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_event WHERE target_id=$1 AND action=$2 AND actor_kind='system'",
    )
    .bind(job)
    .bind(action)
    .fetch_one(db)
    .await
    .expect("audit")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn advance_forward_only_deleted_mail_to_fixed_recipients() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let co_owner = member(db, org, "owner").await;
    let leaver = member(db, org, "owner").await;
    let admin = member(db, org, "admin").await;
    let site = project(db, org, "Fixed name").await;
    let deletion = schedule(db, ("project", site), Some(admin))
        .await
        .expect("an admin requests the deletion");
    due_now(db, deletion).await;
    fence(db, deletion).await.expect("fence");
    let mut fixed = vec![org.owner, co_owner, leaver, admin];
    fixed.sort();
    assert_eq!(
        recipients(db, deletion).await,
        (Some(fixed), Some("Fixed name".to_owned()))
    );
    // After the fence: a new owner is not on the list, a deleted account
    // gets nothing, a rename does not change the letter's name.
    let late_owner = member(db, org, "owner").await;
    anonymise(db, leaver).await;

    for role in FOREIGN_ROLES {
        let mut tx = session_as(db, role).await;
        let error = sqlx::query_scalar::<_, i64>(steps::ADVANCE)
            .bind(deletion)
            .bind(PURGING)
            .fetch_one(&mut *tx)
            .await
            .expect_err(role);
        let code = error.as_database_error().and_then(|e| e.code());
        assert_eq!(code.as_deref(), Some(PERMISSION_DENIED), "{role}");
    }

    // No skipping, no purge before the journal has seen the entry.
    assert_eq!(advance(db, deletion, DELETED).await, refused(INVALID_STATE));
    assert_eq!(
        advance(db, deletion, VERIFYING).await,
        refused(INVALID_STATE)
    );
    assert_eq!(advance(db, deletion, PURGING).await, refused(NOT_ACKED));
    assert_eq!(
        advance(db, deletion, "deleting.fenced").await,
        refused(BAD_TARGET)
    );
    ack(db, deletion).await;
    let fenced_seq = advance(db, deletion, PURGING).await.expect("purging");
    assert_eq!(
        advance(db, deletion, PURGING).await,
        Ok(fenced_seq),
        "a repeat is a no-op"
    );
    assert_eq!(
        entity(db, "project", site).await,
        (PURGING.to_owned(), false)
    );
    assert_eq!(advance(db, deletion, DELETED).await, refused(INVALID_STATE));
    advance(db, deletion, VERIFYING).await.expect("verifying");
    assert_eq!(advance(db, deletion, DELETED).await, refused(NO_PROOF));
    prove(db, deletion).await;
    sqlx::query("UPDATE public.project SET name='Renamed' WHERE id=$1")
        .bind(site)
        .execute(db)
        .await
        .expect("rename");
    assert!(
        letters(db, deletion).await.is_empty(),
        "no letter before deleted"
    );

    let deleted_seq = advance(db, deletion, DELETED).await.expect("deleted");
    assert!(deleted_seq > fenced_seq);
    let mut expected: Vec<_> = [org.owner, co_owner, admin]
        .into_iter()
        .map(|user| (user, "project.deleted".to_owned(), "pending".to_owned()))
        .collect();
    expected.sort();
    assert_eq!(letters(db, deletion).await, expected);
    assert!(
        !expected
            .iter()
            .any(|row| row.0 == late_owner || row.0 == leaver)
    );
    assert_eq!(
        job(db, deletion).await,
        (
            DELETED.to_owned(),
            true,
            true,
            None,
            Some("Fixed name".to_owned()),
            None
        ),
        "list cleared, name kept for the sender"
    );
    assert_eq!(
        entity(db, "project", site).await,
        (DELETED.to_owned(), true)
    );
    assert_eq!(audit(db, deletion, "project.deleted").await, 1);
    let deleted_events: Vec<_> = events(db, deletion)
        .await
        .into_iter()
        .filter(|event| event.1 == DELETED)
        .collect();
    assert_eq!(deleted_events, [(deleted_seq, DELETED.to_owned(), true)]);

    // Repeating deleted changes nothing; nothing goes back from it.
    assert_eq!(advance(db, deletion, DELETED).await, Ok(deleted_seq));
    assert_eq!(letters(db, deletion).await.len(), 3);
    assert_eq!(audit(db, deletion, "project.deleted").await, 1);
    assert_eq!(advance(db, deletion, PURGING).await, refused(INVALID_STATE));
    assert_eq!(
        advance(db, Uuid::new_v4(), PURGING).await,
        refused(("P0002", "deletion job not found"))
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn deleted_letter_reaches_owners_without_memberships() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let co_owner = member(db, org, "owner").await;
    let viewer = member(db, org, "viewer").await;
    let deletion = request(db, org).await;
    due_now(db, deletion).await;
    fence(db, deletion).await.expect("fence");
    to_verifying(db, deletion).await;
    purge_organization(db, org.id).await;
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.membership WHERE organization_id=$1")
            .bind(org.id)
            .fetch_one(db)
            .await
            .expect("memberships");
    assert_eq!(members, 0, "control_plane_purge removed every membership");

    advance(db, deletion, DELETED).await.expect("deleted");
    let mut expected: Vec<_> = [org.owner, co_owner]
        .into_iter()
        .map(|user| {
            (
                user,
                "organization.deleted".to_owned(),
                "pending".to_owned(),
            )
        })
        .collect();
    expected.sort();
    assert_eq!(
        letters(db, deletion).await,
        expected,
        "owners, not the viewer {viewer}"
    );
    // The tombstone has no name any more; the sender reads the job's.
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM public.organization WHERE id=$1")
            .bind(org.id)
            .fetch_one(db)
            .await
            .expect("tombstone");
    assert_eq!(name, None);
    assert_eq!(
        job(db, deletion).await,
        (
            DELETED.to_owned(),
            true,
            true,
            None,
            Some("Lifecycle".to_owned()),
            None
        )
    );
    assert_eq!(
        entity(db, "organization", org.id).await,
        (DELETED.to_owned(), true)
    );
    assert_eq!(audit(db, deletion, "organization.deleted").await, 1);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn advance_verifying_back_to_purging_only() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Recheck").await;
    let deletion = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    due_now(db, deletion).await;
    fence(db, deletion).await.expect("fence");
    to_verifying(db, deletion).await;
    assert!(job(db, deletion).await.1, "purged_at set on verifying");

    // Rows found: back to purging, and the purge moment is not over yet.
    advance(db, deletion, PURGING)
        .await
        .expect("back to purging");
    let back = job(db, deletion).await;
    assert_eq!((back.0.as_str(), back.1), (PURGING, false));
    assert_eq!(
        entity(db, "project", site).await,
        (PURGING.to_owned(), false)
    );
    assert_eq!(advance(db, deletion, DELETED).await, refused(INVALID_STATE));
    advance(db, deletion, VERIFYING)
        .await
        .expect("verifying again");
    assert!(job(db, deletion).await.1);
    assert_eq!(
        advance(db, deletion, "deleting.fenced").await,
        refused(BAD_TARGET)
    );
    assert_eq!(
        advance(db, deletion, "deleting.scheduled").await,
        refused(BAD_TARGET)
    );
    assert!(letters(db, deletion).await.is_empty());
    assert_eq!(
        events(db, deletion)
            .await
            .iter()
            .filter(|e| e.1 == DELETED)
            .count(),
        0
    );

    // A key deletion takes the same steps and ends with property.purged only.
    let other = project(db, org, "Keys").await;
    let keys = property_keys(db, other, org.owner).await;
    let seq: i64 = sqlx::query_scalar("SELECT lifecycle_seq FROM public.deletion_job WHERE id=$1")
        .bind(keys)
        .fetch_one(db)
        .await
        .expect("key job");
    to_verifying(db, keys).await;
    assert_eq!(advance(db, keys, DELETED).await, Ok(seq));
    assert_eq!(job(db, keys).await.0, DELETED);
    let purged: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT details FROM public.audit_event WHERE target_id=$1 AND action='property.purged'",
    )
    .bind(keys)
    .fetch_optional(db)
    .await
    .expect("audit");
    assert_eq!(purged, Some(serde_json::json!({"keys_count": 1})));
    assert!(letters(db, keys).await.is_empty());
    assert!(events(db, keys).await.is_empty());
    assert_eq!(
        entity(db, "project", other).await,
        ("active".to_owned(), false)
    );
}
