//! Expand schema of 4-06 S1 (migration `202612150001`): the export failure code
//! `too_large` (D-5) and the budget HMAC that only the "deleted" letters may
//! omit (D-3). Letters are written in transactions that are rolled back, so the
//! shared queue of the other mail scenarios stays as it was.
use super::super::{World, role_pool};
use uuid::Uuid;

const CHECK_VIOLATION: &str = "23514";
const DELETED_KINDS: [&str; 2] = ["project.deleted", "organization.deleted"];
/// Every kind of `MAIL_KINDS` (`crates/storage/src/mail`) but the two
/// "deleted" ones (the column has no CHECK on `kind`), plus one no ticket
/// writes yet: the HMAC rule must not be an allow-list of today's kinds.
const OTHER_KINDS: [&str; 38] = [
    "registration",
    "registration.exists",
    "google.linked",
    "google.unlinked",
    "recovery",
    "email_change.confirm",
    "email_change.taken",
    "email_change.notice",
    "password.changed",
    "password.disabled",
    "membership.demoted",
    "membership.removed",
    "invitation",
    "account.deleted",
    "organization.deletion_scheduled",
    "organization.deletion_cancelled",
    "organization.owner_assigned",
    "organization.auto_deletion_warning",
    "organization.auto_deletion_scheduled",
    "project.deletion_scheduled",
    "project.deletion_cancelled",
    "quota.reached_80",
    "quota.reached_100",
    "quota.stopped",
    "quota.trial_stopped",
    "quota.anomaly",
    "quota.upgrade_suggest",
    "registry.property_key_auto_denied",
    "registry.property_key_probable_identifier",
    "registry.event_name_probable_identifier",
    "registry.event_names_over_daily_limit",
    "maintenance.planned",
    "sdk.deprecation",
    "restore.owner_notice",
    "restore.user_notice",
    "project.deletion_rescheduled",
    "organization.deletion_rescheduled",
    "future.kind_not_written_yet",
];

fn violation(error: &sqlx::Error) -> (String, String) {
    let db = error.as_database_error().expect("database error");
    (
        db.code().map(|code| code.into_owned()).unwrap_or_default(),
        db.constraint().unwrap_or_default().to_owned(),
    )
}

/// `cp_api` (the export job) records `too_large`; a code outside the closed
/// list is still refused by the same CHECK.
pub(crate) async fn too_large_export(w: &World) {
    let owner = w.person("export-too-large").await;
    let org = w.organization(&owner).await;
    let sql = "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id";
    let project: Uuid = sqlx::query_scalar(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("project");
    let sql = "INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request) VALUES ($1,$2,1,$3,'running','{}') RETURNING id";
    let export: Uuid = sqlx::query_scalar(sql)
        .bind(org)
        .bind(project)
        .bind(owner.id)
        .fetch_one(&w.db)
        .await
        .expect("running export");
    let api = role_pool("cp_api").await;
    let fail =
        "UPDATE public.export SET state='failed',error_code=$2,finished_at=now() WHERE id=$1";
    let refused = sqlx::query(fail)
        .bind(export)
        .bind("too_big")
        .execute(&api)
        .await
        .expect_err("a code outside the closed list");
    assert_eq!(
        violation(&refused),
        (CHECK_VIOLATION.into(), "export_error_code_check".into())
    );
    let done = sqlx::query(fail)
        .bind(export)
        .bind("too_large")
        .execute(&api)
        .await
        .expect("too_large through cp_api");
    assert_eq!(done.rows_affected(), 1);
    let stored: (String, Option<String>) =
        sqlx::query_as("SELECT state,error_code FROM public.export WHERE id=$1")
            .bind(export)
            .fetch_one(&w.db)
            .await
            .expect("stored export");
    assert_eq!(stored, ("failed".into(), Some("too_large".into())));
    api.close().await;
}

async fn letter(w: &World, user: Uuid, kind: &str, hmac: Option<&[u8]>) -> Result<(), sqlx::Error> {
    let mut tx = w.db.begin().await.expect("letter tx");
    let sql = "INSERT INTO public.notification_outbox (kind,user_id,recipient_limit_hmac,state) VALUES ($1,$2,$3,'cancelled')";
    let inserted = sqlx::query(sql)
        .bind(kind)
        .bind(user)
        .bind(hmac)
        .execute(&mut *tx)
        .await;
    tx.rollback().await.expect("rollback letter");
    inserted.map(|_| ())
}

/// A "deleted" letter may come without the budget HMAC; every other kind,
/// including any kind already in the queue, is refused without it.
pub(crate) async fn deleted_letters_only_omit_hmac(w: &World) {
    let user = w.person("deleted-letter").await;
    let mac = [7u8; 32];
    for kind in DELETED_KINDS {
        letter(w, user.id, kind, None)
            .await
            .unwrap_or_else(|error| panic!("{kind} without HMAC: {error:?}"));
        letter(w, user.id, kind, Some(&mac))
            .await
            .unwrap_or_else(|error| panic!("{kind} with HMAC: {error:?}"));
    }
    let queued: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT kind FROM public.notification_outbox")
            .fetch_all(&w.db)
            .await
            .expect("queued kinds");
    let mut others: Vec<String> = OTHER_KINDS.iter().map(|kind| (*kind).to_owned()).collect();
    others.extend(queued);
    others.retain(|kind| !DELETED_KINDS.contains(&kind.as_str()));
    others.sort();
    others.dedup();
    for kind in &others {
        let refused = letter(w, user.id, kind, None)
            .await
            .expect_err("a kind other than *.deleted without HMAC");
        assert_eq!(
            violation(&refused),
            (
                CHECK_VIOLATION.into(),
                "notification_outbox_recipient_limit_hmac_required".into()
            ),
            "{kind}"
        );
    }
}
