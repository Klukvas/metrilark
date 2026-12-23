//! Counters of the product writer (`PgJournalWriter`), in both runs: they are
//! incremented by the adapter, so these writes always go through it.
use crate::support::adapter;
use crate::support::{
    Batch, Event, ORGANIZATION, Outcome, Standby, admin, await_sync_standby, engine_error,
    environment, event_id, harness, outcomes, production,
};
use metrilark_ingestion::journal_pg::{EngineError, Persistence, TestHooks};
use tokio::time::Instant;

const CLEANER_MISMATCH: &str = "ingest_cleaner_mismatch_total";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn cleaner_mismatch_is_counted_only_after_the_ack() {
    adapter::record_counters();
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    let environment = environment();
    let id = event_id("cleaner");
    // A key stored under another cleaner version: the product resolver treats
    // the repeat as the same event and reports one mismatch.
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) VALUES ($1, 1, $2, clock_timestamp() - interval '1 minute', $3, $4, 1, 1, 2)")
        .bind(environment)
        .bind(&id)
        .bind(ORGANIZATION)
        .bind(vec![0x77_u8; 16])
        .execute(&admin)
        .await
        .expect("stored event key");
    let repeat = Batch::new(environment, vec![Event::new(&id)]);
    let before = adapter::counted(CLEANER_MISMATCH);

    // No standby flush: the response is closed, so it is not an ACK.
    let mut stopped = Standby::stop();
    let error = engine_error(adapter::write(&harness, &repeat, Instant::now()).await);
    stopped.resume();
    assert_eq!(
        error,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::NotWritten
        }
    );
    assert_eq!(
        adapter::counted(CLEANER_MISMATCH),
        before,
        "a mismatch behind a closed response is not counted"
    );
    await_sync_standby(&admin).await;

    let (acked, _) = outcomes(adapter::write(&harness, &repeat, Instant::now()).await);
    assert!(
        matches!(
            acked.as_slice(),
            [Outcome::Duplicate {
                business: false,
                ..
            }]
        ),
        "{acked:?}"
    );
    assert_eq!(adapter::counted(CLEANER_MISMATCH), before + 1);

    // A repeat under the current cleaner version is no mismatch.
    let current = Batch::new(environment, vec![Event::new(&event_id("current"))]);
    for _ in 0..2 {
        outcomes(adapter::write(&harness, &current, Instant::now()).await);
    }
    assert_eq!(adapter::counted(CLEANER_MISMATCH), before + 1);
}
