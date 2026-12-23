//! The product window path: the binary's sampler reads organization windows
//! from the CP as cp_ingest and publishes the quota grid of the tenant.
use super::fixture::{Ingest, Tenant, event_id, journal_admin};
use super::http::Key;
use super::{event, send};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Current-cycle quota rows of one organization: how many, their sum and
/// how many cells hold exactly the one production trusted-server billable event.
const GRID: &str = "SELECT count(*), COALESCE(sum(q.window_count), 0)::bigint, count(*) FILTER (WHERE q.env_kind = 1 AND q.source_class = 2 AND q.bill_class = 1 AND q.window_count = 1) FROM journal.budget_snapshot q JOIN journal.budget_snapshot g ON g.scope = 'global' AND q.written_at = g.written_at WHERE q.scope = 'quota' AND q.organization_id = $1";

async fn grid(journal: &PgPool, organization: Uuid) -> (i64, i64, i64) {
    sqlx::query_as(GRID)
        .bind(organization)
        .fetch_one(journal)
        .await
        .expect("quota grid")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn the_binary_publishes_twelve_quota_rows_for_the_tenant_window() {
    let tenant = Tenant::new().await;
    let organization: Uuid =
        sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id=$1")
            .bind(tenant.project)
            .fetch_one(&tenant.admin)
            .await
            .expect("tenant organization");
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    let accepted = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&event_id("quota-grid"), "purchase"),
    )
    .await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    // A new organization makes the sampler re-read the windows within seconds.
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut last = grid(&journal, organization).await;
    while last != (12, 1, 1) {
        assert!(
            Instant::now() < deadline,
            "no complete quota grid of the tenant: (rows, sum, counted cell) = {last:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        last = grid(&journal, organization).await;
    }
    ingest.stop();
}
