//! D7 (5): a held xid keeps rows behind the horizon (no skip, no double
//! count), `horizon_lag_ms` grows with and without unread rows, and a lag
//! above 180 s read back through the reader refuses everybody.
use crate::fixture::{
    Rows, accepted, await_cycle, global, ingest_pool, insert, insert_on, lanes, now, organization,
    reset, sampler_cursor, settle, verdict,
};
use crate::sampler::Sampler;
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::Lane;
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader, Observation, signals};
use sqlx::PgPool;
use std::time::Duration;
use tokio::time::Instant;

async fn lag(admin: &PgPool) -> i64 {
    await_cycle(admin, Duration::from_secs(5)).await;
    global(admin).await.values[8]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn held_xid_defers_rows_without_skip_or_double_count() {
    let admin = reset().await;
    let sampler = Sampler::plain("e6-horizon");
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert!(lag(&admin).await < 2_000, "no stall yet");
    let mut holder = admin.begin().await.expect("begin");
    crate::support::exec(&mut *holder, "SELECT pg_current_xact_id()")
        .await
        .expect("xid");
    // No unread row at all: the ring alone sees the horizon standing still.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(lag(&admin).await >= 2_500, "ring lag grows without traffic");
    let held = Rows::new(organization(1), Lane::Main, 300, now(&admin).await);
    insert_on(&mut holder, &[held]).await;
    let committed = Rows::new(organization(2), Lane::Side, 400, now(&admin).await);
    let last = insert(&admin, &[committed]).await;
    let before = lag(&admin).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(lag(&admin).await > before, "lag keeps growing");
    // The committed row (txid ≥ h) waits behind the uncommitted one.
    assert_eq!(sampler_cursor(&admin).await, Some(None));
    assert!(accepted(&admin).await.is_empty());
    holder.commit().await.expect("commit held row");
    settle(&admin, &last).await;
    for _ in 0..3 {
        await_cycle(&admin, Duration::from_secs(5)).await;
        assert_eq!(
            accepted(&admin).await,
            lanes(&[held, committed]),
            "both, once"
        );
    }
    assert!(
        lag(&admin).await < 2_000,
        "horizon moved: lag back to one cycle"
    );
    sampler.stop().await.expect("stop");
}

/// A cycle that read after the insert published at least `ms` of lag.
async fn published_lag(admin: &PgPool, ms: i64) {
    crate::fixture::eventually("published horizon lag", Duration::from_secs(10), || async {
        global(admin).await.values[8] >= ms
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn stalled_horizon_beyond_180_s_refuses_everybody() {
    let admin = reset().await;
    let sampler = Sampler::plain("e6-stall");
    let mut reader = BudgetSnapshotReader::new(ingest_pool().await);
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_eq!(
        verdict(&mut reader, organization(1), Lane::Main).await,
        Ok(())
    );
    let mut holder = admin.begin().await.expect("begin");
    crate::support::exec(&mut *holder, "SELECT pg_current_xact_id()")
        .await
        .expect("xid");
    // Unread committed rows accepted 100 s and 200 s ago: `lag_rows` is the
    // primary-clock age of the oldest one (no 3-minute wait needed).
    let t = now(&admin).await;
    insert(
        &admin,
        &[Rows::new(
            organization(1),
            Lane::Main,
            150,
            t - Span::seconds(100),
        )],
    )
    .await;
    published_lag(&admin, 100_000).await;
    reader.refresh().await.expect("read");
    let Observation::Fresh { snapshot, .. } = reader.observe(Instant::now()) else {
        panic!("fresh snapshot expected");
    };
    let flags = signals(snapshot, organization(1));
    assert!(
        flags.horizon_alert && flags.horizon_lag_ms >= 100_000,
        "{flags:?}"
    );
    assert_eq!(
        verdict(&mut reader, organization(2), Lane::Side).await,
        Ok(()),
        "alert only"
    );
    let stalled = Rows::new(organization(2), Lane::Side, 150, t - Span::seconds(200));
    let last = insert(&admin, &[stalled]).await;
    published_lag(&admin, 180_001).await;
    for (organization, lane) in [(organization(1), Lane::Main), (organization(3), Lane::Side)] {
        assert_eq!(
            verdict(&mut reader, organization, lane).await,
            Err(BudgetRefusal::HorizonStalledAll)
        );
    }
    holder.rollback().await.expect("release horizon");
    settle(&admin, &last).await;
    assert_eq!(
        verdict(&mut reader, organization(1), Lane::Main).await,
        Ok(())
    );
    assert_eq!(accepted(&admin).await.values().sum::<i64>(), 300);
    sampler.stop().await.expect("stop");
}
