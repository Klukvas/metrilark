//! Compile-only acceptance scenarios for the real binary and its own sampler.
use super::fixture::{Ingest, Tenant, event_id, journal_admin, journal_payloads};
use super::http::{Key, Post, open};
use super::{event, send};
use sqlx::{PgPool, Row as _};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use uuid::Uuid;

async fn tiny_trial(tenant: &Tenant) -> Uuid {
    let organization: Uuid =
        sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id=$1")
            .bind(tenant.project)
            .fetch_one(&tenant.admin)
            .await
            .expect("organization");
    sqlx::query("UPDATE public.plan_version SET included_events=1 WHERE organization_id=$1")
        .bind(organization)
        .execute(&tenant.admin)
        .await
        .expect("tiny fixture quota");
    organization
}

async fn zero_grid(journal: &PgPool, organization: Uuid) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (cells, total): (i64, i64) = sqlx::query_as("SELECT count(*),COALESCE(sum(q.window_count),0)::bigint FROM journal.budget_snapshot q JOIN journal.budget_snapshot g ON g.scope='global' AND q.written_at=g.written_at WHERE q.scope='quota' AND q.organization_id=$1")
            .bind(organization).fetch_one(journal).await.expect("current grid");
        if cells == 12 && total == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no zero quota grid: {cells}/{total}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn own_commit_stops_public_before_sampler_publish_and_trusted_duplicate_survives() {
    let tenant = Tenant::new().await;
    let organization = tiny_trial(&tenant).await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    zero_grid(&journal, organization).await;
    // A reader remains usable while this lock prevents any new sampler publish.
    let mut pause = journal.begin().await.expect("pause sampler publish");
    sqlx::query("LOCK TABLE journal.budget_snapshot IN SHARE MODE")
        .execute(&mut *pause)
        .await
        .expect("publication lock");
    let id = event_id("own-quota-commit");
    let body = event(&id, "purchase");
    assert_eq!(
        send(&ingest, Key::Backend(&tenant.backend_secret), body.clone())
            .await
            .status,
        202
    );
    let public = send(
        &ingest,
        Key::Public(&tenant.public_id),
        event(&event_id("quota-public-stop"), "purchase"),
    )
    .await;
    assert_eq!(public.status, 429, "{}", public.body);
    assert_eq!(public.retry_after.as_deref(), Some("300"));
    assert_eq!(public.body["scope"], "organization");
    assert_eq!(public.body.as_object().expect("error").len(), 3);
    let repeated = send(&ingest, Key::Backend(&tenant.backend_secret), body).await;
    assert_eq!(repeated.status, 202, "{}", repeated.body);
    assert_eq!(repeated.outcome(), "duplicate");
    assert_eq!(journal_payloads(&journal, &id).await.len(), 1);
    pause.rollback().await.expect("resume publish");
    ingest.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn disconnect_before_commit_has_no_usage_then_retry_is_accepted_once_and_duplicate() {
    let tenant = Tenant::new().await;
    let organization = tiny_trial(&tenant).await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    zero_grid(&journal, organization).await;
    let mut blocker = journal.begin().await.expect("insert blocker");
    sqlx::query("LOCK TABLE journal.event IN SHARE MODE")
        .execute(&mut *blocker)
        .await
        .expect("event insert lock");
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .expect("blocker pid");
    let id = event_id("disconnect-quota");
    let body = event(&id, "purchase");
    let mut request = open(
        ingest.addr,
        Post {
            key: Key::Backend(&tenant.backend_secret),
            forwarded_for: None,
            body: body.clone(),
        },
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting = sqlx::query("SELECT pid FROM pg_stat_activity WHERE usename='ingest_writer' AND $1=ANY(pg_blocking_pids(pid))")
            .bind(blocker_pid).fetch_optional(&journal).await.expect("waiting writer");
        if let Some(waiting) = waiting {
            let pid: i32 = waiting.get("pid");
            let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
                .bind(pid)
                .fetch_one(&journal)
                .await
                .expect("disconnect own blocked writer");
            assert!(terminated);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "writer never reached insertion after checking admission"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    blocker.rollback().await.expect("release insert lock");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), request.read_to_end(&mut raw))
        .await
        .expect("response deadline")
        .expect("response");
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 503"));
    assert!(journal_payloads(&journal, &id).await.is_empty());
    let count: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(count),0)::bigint FROM journal.quota_usage WHERE organization_id=$1",
    )
    .bind(organization)
    .fetch_one(&journal)
    .await
    .expect("usage before retry");
    assert_eq!(count, 0);
    let accepted = send(&ingest, Key::Backend(&tenant.backend_secret), body.clone()).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    assert_eq!(accepted.outcome(), "accepted");
    let repeated = send(&ingest, Key::Backend(&tenant.backend_secret), body).await;
    assert_eq!(repeated.status, 202, "{}", repeated.body);
    assert_eq!(repeated.outcome(), "duplicate");
    assert_eq!(journal_payloads(&journal, &id).await.len(), 1);
    ingest.stop();
}
