//! The budget sampler inside the binary (2-30): alone on the journal, with its
//! session refused, and with its login gone for longer than a snapshot lives.
//!
//! A refused session never ends the process: requests are answered 503 from
//! the stale snapshot and the sampler is started again, so a role that is
//! repaired is picked up without a restart.
use super::fixture::{Ingest, Tenant, event_id, fresh_snapshot, journal_admin};
use super::http::Key;
use super::{event, send};
use metrilark_ingestion::budget_sampler::SNAPSHOT_REREAD;
use metrilark_ingestion::journal_pg::{BudgetSnapshotReader, Observation};
use sqlx::PgPool;
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;

const SAMPLER_SESSIONS: &str =
    "SELECT count(*) FROM pg_stat_activity WHERE usename = 'budget_sampler'";
/// The leader lock `(10601, 5)` on a session the binary opened for its sampler.
const LEADER_LOCKS: &str = "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
     WHERE l.locktype = 'advisory' AND l.classid = 10601 AND l.objid = 5 AND l.objsubid = 2 \
       AND l.granted AND a.usename = 'budget_sampler' \
       AND a.application_name = 'metrilark-journal_sampler_db'";
const DROP_SAMPLER_SESSIONS: &str =
    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'budget_sampler'";
/// Rows whose global snapshot is still within its 30 s life (ADR-0001 §9).
const LIVE_SNAPSHOTS: &str = "SELECT count(*) FROM journal.budget_snapshot      WHERE scope = 'global' AND written_at > clock_timestamp() - interval '31 seconds'";

async fn count(journal: &PgPool, query: &'static str) -> i64 {
    sqlx::query_scalar(query)
        .fetch_one(journal)
        .await
        .expect("count")
}

/// Fixture statements only: the text is built in this file.
async fn execute(journal: &PgPool, statement: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement.to_owned()))
        .execute(journal)
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

async fn wait_for<F, Fut>(what: &str, limit: Duration, mut reached: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + limit;
    while !reached().await {
        assert!(Instant::now() < deadline, "{what}: not within {limit:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// One event under a key the process has never seen. The process keeps what
/// it resolved for a key for a while, so a known key would answer from the
/// past; a new tenant makes the answer about the snapshot as it is now.
async fn first_event_of_a_new_tenant(ingest: &Ingest, await_grid: bool) -> super::http::Reply {
    let tenant = Tenant::new().await;
    if await_grid {
        let journal = journal_admin().await;
        let organization: uuid::Uuid =
            sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id=$1")
                .bind(tenant.project)
                .fetch_one(&tenant.admin)
                .await
                .expect("organization");
        // Wait for the exact proof admission consumes, including epoch seed
        // readiness and counted cut, rather than only twelve same-stamp rows.
        let mut reader = BudgetSnapshotReader::new(journal);
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            reader
                .refresh()
                .await
                .expect("admission budget snapshot read");
            if let Observation::Fresh { snapshot, .. } = reader.observe(Instant::now())
                && snapshot.quota_epoch_ready
                && snapshot.counted.is_some()
                && snapshot
                    .quota
                    .keys()
                    .filter(|cell| cell.organization_id == organization)
                    .count()
                    == 12
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "current tenant admission proof: grid/count/seed not ready"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tokio::time::sleep(SNAPSHOT_REREAD).await;
    }
    let id = event_id("sampler");
    send(
        ingest,
        Key::Backend(&tenant.backend_secret),
        event(&id, "purchase"),
    )
    .await
}

fn sampler_exits(ingest: &Ingest) -> f64 {
    ingest
        .metric(&[
            "journal_task_events_total{",
            "event=\"budget_sampler_exit\"",
        ])
        .unwrap_or(0.0)
}

/// Runs `body`, then `restore` whatever the body did: the journal fixture is
/// shared with the suites that follow, and a role left broken would fail them.
async fn restoring<Fut>(journal: &PgPool, restore: &str, body: Fut)
where
    Fut: Future<Output = ()> + Send + 'static,
{
    let outcome = tokio::spawn(body).await;
    execute(journal, restore).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn the_binary_alone_keeps_the_budget_snapshot_fresh() {
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    wait_for(
        "the sampler of the binary leads",
        Duration::from_secs(30),
        || async { count(&journal, LEADER_LOCKS).await == 1 },
    )
    .await;
    // The first row read may be the one an earlier test left, and one write
    // is not a cycle: three more values, each a write of this sampler.
    let written = "SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global'";
    let mut seen = std::collections::BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(40);
    while seen.len() < 4 {
        let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(written)
            .fetch_one(&journal)
            .await
            .expect("snapshot");
        seen.insert(now);
        assert!(
            Instant::now() < deadline,
            "three snapshots of this sampler, 5 s apart: saw {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(sampler_exits(&ingest), 0.0);

    ingest.stop();
    wait_for(
        "no sampler session is left",
        Duration::from_secs(10),
        || async { count(&journal, SAMPLER_SESSIONS).await == 0 },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn a_refused_sampler_session_leaves_ingestion_answering_and_recovers() {
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    let accepted = first_event_of_a_new_tenant(&ingest, true).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&journal)
        .await
        .expect("database");
    // The setting of the role in this database wins over the migration's role
    // setting and is removed without touching it.
    let role = format!("ALTER ROLE budget_sampler IN DATABASE \"{database}\"");
    let broken = format!("{role} SET synchronous_commit = 'on'");
    let restore = format!("{role} RESET synchronous_commit");

    let admin = journal.clone();
    let repaired = restore.clone();
    let body = async move {
        execute(&admin, &broken).await;
        // A live session keeps its settings; it is a restart of PostgreSQL or
        // a failover that makes every instance connect again.
        execute(&admin, DROP_SAMPLER_SESSIONS).await;
        // Refused, started again after the pause, refused again.
        wait_for(
            "the sampler is started again",
            Duration::from_secs(90),
            || async { sampler_exits(&ingest) >= 2.0 },
        )
        .await;
        assert_eq!(
            count(&admin, LEADER_LOCKS).await,
            0,
            "a refused session never leads"
        );
        wait_for(
            "the snapshot outlives its 30 s",
            Duration::from_secs(60),
            || async { count(&admin, LIVE_SNAPSHOTS).await == 0 },
        )
        .await;
        // Closed, not down: the process answers, and tells the client to retry.
        let refused = first_event_of_a_new_tenant(&ingest, false).await;
        assert_eq!(refused.status, 503, "{}", refused.body);
        assert_eq!(refused.code(), "temporarily_unavailable");
        assert!(refused.retry_after.is_some(), "503 carries Retry-After");

        execute(&admin, &repaired).await;
        wait_for(
            "the sampler leads again",
            Duration::from_secs(90),
            || async { count(&admin, LEADER_LOCKS).await == 1 },
        )
        .await;
        fresh_snapshot().await;
        // The binary re-reads the snapshot lazily, at most once per
        // SNAPSHOT_REREAD since its last read (taken by `refused`). A
        // recovery faster than that would still be answered from the stale
        // reading, so the request waits out one re-read period.
        tokio::time::sleep(SNAPSHOT_REREAD).await;
        let reopened = first_event_of_a_new_tenant(&ingest, true).await;
        assert_eq!(reopened.status, 202, "{}", reopened.body);
        // The same process all along: a restart would have reset the counter.
        assert!(sampler_exits(&ingest) >= 2.0);
        ingest.stop();
    };
    restoring(&journal, &restore, body).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn a_sampler_that_cannot_log_in_keeps_trying_and_recovers() {
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    let accepted = first_event_of_a_new_tenant(&ingest, true).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);

    let admin = journal.clone();
    let body = async move {
        // For the sampler this is the journal being away: every connect fails.
        execute(&admin, "ALTER ROLE budget_sampler NOLOGIN").await;
        execute(&admin, DROP_SAMPLER_SESSIONS).await;
        wait_for(
            "the snapshot outlives its 30 s",
            Duration::from_secs(60),
            || async { count(&admin, LIVE_SNAPSHOTS).await == 0 },
        )
        .await;
        assert_eq!(count(&admin, SAMPLER_SESSIONS).await, 0);
        let refused = first_event_of_a_new_tenant(&ingest, false).await;
        assert_eq!(refused.status, 503, "{}", refused.body);
        assert!(refused.retry_after.is_some(), "503 carries Retry-After");

        execute(&admin, "ALTER ROLE budget_sampler LOGIN").await;
        fresh_snapshot().await;
        // The binary re-reads the snapshot lazily, at most once per
        // SNAPSHOT_REREAD since its last read (taken by `refused`). A
        // recovery faster than that would still be answered from the stale
        // reading, so the request waits out one re-read period.
        tokio::time::sleep(SNAPSHOT_REREAD).await;
        let reopened = first_event_of_a_new_tenant(&ingest, true).await;
        assert_eq!(reopened.status, 202, "{}", reopened.body);
        // A failed connect is retried inside the sampler: it never left.
        assert_eq!(sampler_exits(&ingest), 0.0);
        ingest.stop();
    };
    restoring(&journal, "ALTER ROLE budget_sampler LOGIN", body).await;
}
