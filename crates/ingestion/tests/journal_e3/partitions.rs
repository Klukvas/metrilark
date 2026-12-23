//! A missing keytable leaf is PartitionMissing (ADR-0001 §5), atomically.
use crate::support::{
    Batch, Business, Event, admin, count_business_keys, count_event_keys, count_events,
    detach_current_leaf, engine_error, environment, event_id, exec, harness, production, write_now,
};
use metrilark_ingestion::journal_pg::{EngineError, Persistence, Reason, TestHooks};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn missing_keytable_partition_is_partition_missing() {
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    for (parent, kind) in [("dedup_event_key", "dek"), ("dedup_business_key", "dbk")] {
        let id = event_id(kind);
        let business = Some(Business {
            name: "purchase".into(),
            tags: vec![(1, [0xe1; 16]), (2, [0xe2; 16])],
        });
        let event = Event {
            business,
            ..Event::new(&id)
        };
        let attach = detach_current_leaf(&admin, parent, kind).await;
        let result = write_now(&harness, &Batch::new(environment(), vec![event])).await;
        for statement in &attach {
            exec(&admin, statement).await.expect("re-attach");
        }
        let error = engine_error(result);
        assert_eq!(error, EngineError::PartitionMissing, "{parent}");
        let disposition = error.disposition();
        assert_eq!(
            (disposition.reason, disposition.persistence),
            (Reason::PartitionMissing, Persistence::NotWritten),
            "{parent}: 15 s cause, not InvalidWriteInput"
        );
        // Event keys precede business keys and records in the same transaction.
        let counts = (
            count_event_keys(&admin, &id).await,
            count_business_keys(&admin, &id).await,
            count_events(&admin, &id).await,
        );
        assert_eq!(counts, (0, 0, 0), "{parent}: atomic keys + journal");
    }
    // A server error reply is a known state: ROLLBACK, the connection is kept.
    assert_eq!(
        (
            harness.engine.discarded_connections(),
            harness.proxy.connections()
        ),
        (0, 1)
    );
}
