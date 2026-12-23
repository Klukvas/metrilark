//! D7 (7): a missing, stale (> 30 s), future-dated (> 1 s) or unreadable
//! snapshot refuses every request; the age is the primary-clock age at read
//! time plus the monotonic time since the read.
use crate::fixture::{await_cycle, exec_ok, fresh, ingest_pool, organization, reset, verdict};
use crate::sampler::Sampler;
use metrilark_ingestion::budget_sampler::Lane;
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader, evaluate};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;
use tokio::time::Instant;

async fn age_written_at(admin: &PgPool, offset_ms: i64) {
    exec_ok(
        admin,
        &format!("UPDATE journal.budget_snapshot SET written_at = clock_timestamp() + {offset_ms} * interval '1 millisecond'"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn missing_stale_and_future_snapshots_refuse() {
    let admin = reset().await;
    let mut reader = BudgetSnapshotReader::new(ingest_pool().await);
    let (org, lane) = (organization(1), Lane::Main);
    assert_eq!(
        evaluate(reader.observe(Instant::now()), org, lane),
        Err(BudgetRefusal::Missing),
        "never read"
    );
    assert_eq!(
        verdict(&mut reader, org, lane).await,
        Err(BudgetRefusal::Missing),
        "no row"
    );
    let sampler = Sampler::plain("e6-fresh");
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_eq!(verdict(&mut reader, org, lane).await, Ok(()));
    sampler.stop().await.expect("stop");
    for (offset_ms, expected) in [
        (-29_000, Ok(())),
        (-31_000, Err(BudgetRefusal::Stale)),
        (500, Ok(())),
        (2_000, Err(BudgetRefusal::Stale)),
    ] {
        age_written_at(&admin, offset_ms).await;
        assert_eq!(
            verdict(&mut reader, org, lane).await,
            expected,
            "written_at {offset_ms} ms"
        );
    }
    // Monotonic time since the read counts: no re-read, no fresh verdict.
    age_written_at(&admin, 0).await;
    reader.refresh().await.expect("read");
    let read_at = Instant::now();
    assert!(fresh(reader.observe(read_at + Duration::from_secs(29))));
    assert_eq!(
        evaluate(reader.observe(read_at + Duration::from_secs(31)), org, lane),
        Err(BudgetRefusal::Stale)
    );
    // Organization rows without the global row: missing.
    exec_ok(
        &admin,
        "DELETE FROM journal.budget_snapshot WHERE scope = 'global'",
    )
    .await;
    assert_eq!(
        verdict(&mut reader, org, lane).await,
        Err(BudgetRefusal::Missing)
    );
    // A failed read never keeps the previous snapshot.
    let unreachable = PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy_with(crate::sampler::login("ingest_writer").port(1));
    let mut broken = BudgetSnapshotReader::new(unreachable);
    assert!(broken.refresh().await.is_err());
    assert_eq!(
        evaluate(broken.observe(Instant::now()), org, lane),
        Err(BudgetRefusal::Stale)
    );
}
