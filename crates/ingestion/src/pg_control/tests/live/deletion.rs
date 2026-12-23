//! Keys of a deletion (ADR-0007 п. 9, 4-06 S19, 2-29 handoff): the fence
//! revokes them with a deletion reason and they keep answering 410; the
//! zone a purge nulls is never parsed, a purged project still answers 410
//! (S19b); a user's revoke stays 401.
use super::super::super::source::{LoadError, LoadProgress, RecordLoader};
use super::loader::answer;
use super::{Live, ManualClock, admin_exec, backend, primary, public};
use crate::http::{Credential, ProjectState, Resolved};
use chrono::Utc;
use tokio::time::Instant;

async fn load(live: &Live, credential: &Credential) -> Result<Resolved, LoadError> {
    live.loader()
        .load(
            credential,
            Instant::now(),
            Utc::now(),
            &LoadProgress::default(),
        )
        .await
}

async fn suspended(live: &Live, credential: &Credential) -> Resolved {
    let Ok(record) = load(live, credential).await else {
        panic!("no record of a deletion");
    };
    assert_eq!(
        record.project_state,
        ProjectState::Suspended,
        "410, not 401"
    );
    record
}

/// What the fence writes (202612160003), by the admin pool.
async fn fence(live: &Live) {
    let project = live.seed.project;
    admin_exec(
        live.admin(),
        &format!(
            "UPDATE public.project SET lifecycle_state='deleting.fenced' WHERE id='{project}';
             UPDATE public.backend_key SET revoked_at=now(),revoke_reason='project_deletion' WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{project}');
             UPDATE public.public_identifier SET revoked_at=now(),revoke_reason='project_deletion' WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{project}')"
        ),
    )
    .await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn fenced_keys_answer_410_and_the_purged_zone_is_never_parsed() {
    let live = Live::new("Europe/Berlin").await;
    fence(&live).await;
    for credential in [public(), backend()] {
        suspended(&live, &credential).await;
    }

    // control_plane_purge nulls the zone first: a project outside `active`
    // keeps answering 410 without a zone or salts.
    let project = live.seed.project;
    admin_exec(
        live.admin(),
        &format!("UPDATE public.project SET name=NULL,timezone=NULL WHERE id='{project}'"),
    )
    .await;
    let record = suspended(&live, &backend()).await;
    assert!(record.context.salts.is_empty(), "no salt without a zone");
}

/// What control_plane_purge leaves of a project (4-06 S19): no settings,
/// domains, name or zone; the row stays in `ingest_project` (S19b).
async fn purge(live: &Live) {
    let project = live.seed.project;
    admin_exec(
        live.admin(),
        &format!(
            "UPDATE public.project SET lifecycle_state='deleting.purging',name=NULL,timezone=NULL,timezone_next=NULL,timezone_switch_at=NULL WHERE id='{project}';
             DELETE FROM public.project_domain WHERE project_id='{project}';
             DELETE FROM public.project_settings WHERE project_id='{project}'"
        ),
    )
    .await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn purged_project_ingest_returns_410() {
    let live = Live::new("Europe/Berlin").await;
    fence(&live).await;
    purge(&live).await;
    for credential in [public(), backend()] {
        suspended(&live, &credential).await;
    }
    // Through the adapter and the router: 410 `project_unavailable`, not 503.
    let clock = ManualClock::real();
    let record = primary(&live.core(&clock), &backend()).await;
    assert_eq!(answer(record, clock.now()).await, (410, String::new(), 0));
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_key_revoked_by_its_user_stays_unknown() {
    let live = Live::new("Europe/Berlin").await;
    admin_exec(
        live.admin(),
        &format!(
            "UPDATE public.backend_key SET revoked_at=now(),revoke_reason='user' WHERE id='{}'",
            live.seed.backend_id
        ),
    )
    .await;
    assert_eq!(
        load(&live, &backend()).await.err(),
        Some(LoadError::Unknown)
    );
    // The other channel of the same project is untouched.
    assert_eq!(
        load(&live, &public())
            .await
            .ok()
            .map(|record| record.project_state),
        Some(ProjectState::Active)
    );
}
