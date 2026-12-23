//! ADR-0001 п. 4 шаг 6: the product writer works only for the configured
//! `journal_meta.epoch`. Another epoch is a sticky refusal with nothing written.
use crate::support::adapter;
use crate::support::{
    Batch, Event, admin, count_event_keys, count_events, environment, event_id, harness, production,
};
use metrilark_ingestion::journal::{JournalWriter, Persistence, UnavailableReason, WriteError};
use metrilark_ingestion::journal_pg::TestHooks;
use metrilark_ingestion::pg_writer::{EngineTrace, EpochError, ExpectedEpoch, PgJournalWriter};
use tokio::time::Instant;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn the_writer_refuses_a_foreign_epoch_and_writes_for_its_own() {
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    let actual = harness.origin.epoch;
    let environment = environment();
    let id = event_id("epoch");
    let batch = Batch::new(environment, vec![Event::new(&id)]);

    let foreign = PgJournalWriter::pending_checked(
        harness.engine.clone(),
        ExpectedEpoch::Required(actual + 1),
    );
    for _ in 0..2 {
        let traced = foreign
            .write_traced(adapter::input(&batch, Instant::now()))
            .await;
        assert!(
            matches!(
                traced.response,
                Err(WriteError::Unavailable {
                    reason: UnavailableReason::AuthorityInconsistent,
                    persistence: Persistence::NotWritten,
                })
            ),
            "{traced:?}"
        );
        // The writer's own refusal, before the engine wrote anything.
        assert!(matches!(traced.engine, EngineTrace::Refused), "{traced:?}");
    }
    assert_eq!(
        foreign.epoch_refusal(),
        Some(EpochError::Mismatch {
            expected: actual + 1,
            actual,
        })
    );
    assert_eq!(count_events(&admin, &id).await, 0, "not a single record");
    assert_eq!(count_event_keys(&admin, &id).await, 0, "not a single key");

    let own =
        PgJournalWriter::pending_checked(harness.engine.clone(), ExpectedEpoch::Required(actual));
    let accepted = own.write(adapter::input(&batch, Instant::now())).await;
    assert!(accepted.is_ok(), "{accepted:?}");
    assert_eq!(own.epoch_refusal(), None);
    assert_eq!(count_events(&admin, &id).await, 1);
    assert_eq!(count_event_keys(&admin, &id).await, 1);
}
