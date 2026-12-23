//! D7 (12): `free_bytes` from a fresh guard heartbeat, else the estimate
//! `volume_bytes − db_size()`; a stale or future heartbeat falls back to the
//! estimate; a small volume or a missing `volume_bytes` fails closed.
use crate::fixture::{await_cycle, exec_ok, global, ingest_pool, organization, reset, verdict};
use crate::sampler::{PRODUCT_AUDIT, Recorder, Sampler, VOLUME_BYTES, fast};
use metrilark_ingestion::budget_sampler::{
    CYCLE_BYTES, CYCLE_ROWS, ConfigError, FREE_MIN_BYTES, FreeSource, Lane, SamplerConfig,
    SamplerEvent, SamplerTestHooks, VOLUME_BYTES_SETTING,
};
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader};
use sqlx::PgPool;
use std::time::Duration;

async fn guard_disk(admin: &PgPool, free_bytes: i64, offset_seconds: i64) {
    exec_ok(admin, &format!("INSERT INTO journal.guard_disk (free_bytes, at) VALUES ({free_bytes}, clock_timestamp() + {offset_seconds} * interval '1 second') ON CONFLICT (singleton) DO UPDATE SET free_bytes = EXCLUDED.free_bytes, at = EXCLUDED.at")).await;
    await_cycle(admin, Duration::from_secs(5)).await;
}

async fn used(admin: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT pg_database_size(current_database()) + (SELECT sum(size) FROM pg_ls_waldir())::bigint")
        .fetch_one(admin)
        .await
        .expect("db size")
}

async fn assert_estimate(admin: &PgPool, volume: i64) {
    let published = global(admin).await.values[6];
    let expected = volume - used(admin).await;
    assert!(
        (published - expected).abs() <= 64 << 20,
        "{published} vs {expected}"
    );
}

fn source(sampler: &Sampler) -> Option<FreeSource> {
    sampler.events().iter().rev().find_map(|event| match event {
        SamplerEvent::FreeSource { source } => Some(*source),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn free_bytes_from_guard_or_estimate_and_missing_volume_fails_closed() {
    let admin = reset().await;
    let volume: i64 = VOLUME_BYTES.parse().expect("volume");
    let min = i64::try_from(FREE_MIN_BYTES).expect("bytes");
    let mut reader = BudgetSnapshotReader::new(ingest_pool().await);
    let (org, lane) = (organization(1), Lane::Main);
    let sampler = Sampler::plain("e6-volume");
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_estimate(&admin, volume).await;
    assert_eq!(source(&sampler), Some(FreeSource::Estimate));
    guard_disk(&admin, 5 << 30, 0).await;
    assert_eq!(global(&admin).await.values[6], 5 << 30);
    assert_eq!(source(&sampler), Some(FreeSource::Guard));
    guard_disk(&admin, min - 1, 0).await;
    assert_eq!(
        verdict(&mut reader, org, lane).await,
        Err(BudgetRefusal::VolumeLow)
    );
    guard_disk(&admin, min, 0).await;
    assert_eq!(
        verdict(&mut reader, org, lane).await,
        Ok(()),
        "2 GiB is enough"
    );
    for offset in [-31, 5] {
        guard_disk(&admin, min - 1, offset).await;
        assert_estimate(&admin, volume).await;
        assert_eq!(
            source(&sampler),
            Some(FreeSource::Estimate),
            "heartbeat {offset} s"
        );
        assert_eq!(verdict(&mut reader, org, lane).await, Ok(()));
    }
    sampler.stop().await.expect("stop");
    // A volume smaller than the database: estimate 0, VolumeLow for all.
    let small = SamplerConfig::new("e6-volume", Some("1048576"))
        .expect("config")
        .with_test_overrides(fast(), CYCLE_ROWS, CYCLE_BYTES, PRODUCT_AUDIT)
        .expect("overrides");
    let sampler = Sampler::start(small, Recorder::default(), SamplerTestHooks::default());
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_eq!(global(&admin).await.values[6], 0);
    for lane in [Lane::Main, Lane::Side] {
        assert_eq!(
            verdict(&mut reader, org, lane).await,
            Err(BudgetRefusal::VolumeLow)
        );
    }
    sampler.stop().await.expect("stop");
    // Without the setting there is no sampler and so no snapshot: 503.
    assert_eq!(
        SamplerConfig::from_lookup("e6-volume", |name| {
            assert_eq!(name, VOLUME_BYTES_SETTING);
            None
        }),
        Err(ConfigError::VolumeBytesMissing)
    );
    exec_ok(&admin, "DELETE FROM journal.budget_snapshot").await;
    assert_eq!(
        verdict(&mut reader, org, lane).await,
        Err(BudgetRefusal::Missing)
    );
}
