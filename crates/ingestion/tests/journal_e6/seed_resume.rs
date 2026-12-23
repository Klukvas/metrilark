//! Missing overlap recovery never replaces an existing or partial artifact.
use crate::fixture::organization;
use crate::quota_runtime::state;
use crate::seed_fixture::{Fixture, setup};
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, CountingControlPlane, MemorySeedSink, Operation, Outcome, Position,
    Record, RecordsStream, SeedProducer, SeedSink,
};

async fn old_usage(fixture: &Fixture, count: i64) {
    sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,$4)")
        .bind(organization(1)).bind(crate::fixture::project(1)).bind(fixture.operation.scope.from_hour).bind(count)
        .execute(&fixture.admin).await.expect("old hourly source");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn absent_overlap_retries_same_operation_to_held_and_verified_without_rewriting_source() {
    let cp_position = Position { txid: 70, seq: 70 };
    let retained_position = Position { txid: 80, seq: 80 };
    let frozen_position = Position { txid: 90, seq: 90 };
    let mut fixture = setup(Some(frozen_position), -1).await;
    old_usage(&fixture, 9).await;
    fixture.operation.source.cp_cursor.position = Some(cp_position);
    fixture.operation.source.frozen_cut.position = Some(frozen_position);
    fixture
        .event(
            retained_position.txid,
            retained_position.seq,
            organization(1),
        )
        .await;
    sqlx::query("UPDATE journal.sampler_cursor SET txid='90'::xid8,seq=90")
        .execute(&fixture.admin)
        .await
        .expect("source cursor covers retained overlap");
    let mut producer = fixture.producer().await;
    fixture
        .actor
        .fail_next_put(ArtifactKind::SeedOverlap)
        .expect("overlap put failure");
    assert_eq!(
        producer.hold_old_source(&fixture.operation).await,
        Err(Closed::InjectedCrash)
    );
    let binding = fixture.operation.binding(ArtifactKind::SeedSource);
    let original = fixture.actor.records(&binding).expect("complete source");
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("absent overlap recaptured");
    assert_eq!(
        fixture.actor.records(&binding).expect("immutable source"),
        original
    );
    let phase: String =
        sqlx::query_scalar("SELECT seed_phase FROM journal.budget_snapshot WHERE scope='global'")
            .fetch_one(&fixture.admin)
            .await
            .expect("held marker");
    assert_eq!(phase, "held_old_source");
    let overlap = fixture
        .actor
        .records(&fixture.operation.binding(ArtifactKind::SeedOverlap))
        .expect("overlap");
    assert!(matches!(
        overlap.first(),
        Some(Record::OverlapRecaptured { .. })
    ));
    let retained: Vec<_> = overlap
        .iter()
        .filter_map(|record| match record {
            Record::Retained { row } => Some(row),
            _ => None,
        })
        .collect();
    assert_eq!(
        retained.len(),
        1,
        "recapture must read the real retained row"
    );
    let row = retained[0];
    assert_eq!(row.position, retained_position);
    assert!(Some(row.position) > fixture.operation.source.cp_cursor.position);
    assert!(Some(row.position) < fixture.operation.source.frozen_cut.position);
    assert_eq!(row.quota.count, 1);
    assert_eq!(
        (
            row.quota.key.organization_id,
            row.quota.key.project_id,
            row.quota.key.env_kind,
            row.quota.key.source_class,
            row.quota.key.bill_class,
            row.quota.key.hour,
        ),
        (
            organization(1),
            crate::fixture::project(1),
            1,
            1,
            1,
            fixture.operation.scope.from_hour,
        ),
    );
    fixture.activate().await;
    producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, -1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn absent_overlap_refuses_changed_source_cursor_partial_slot_and_existing_hold() {
    for change in 0..4 {
        let fixture = setup(None, 0).await;
        old_usage(&fixture, 9).await;
        let mut producer = fixture.producer().await;
        fixture
            .actor
            .fail_next_put(ArtifactKind::SeedOverlap)
            .expect("overlap put failure");
        assert_eq!(
            producer.hold_old_source(&fixture.operation).await,
            Err(Closed::InjectedCrash)
        );
        let overlap = fixture.operation.binding(ArtifactKind::SeedOverlap);
        match change {
            0 => {
                sqlx::query("UPDATE journal.quota_usage SET count=10")
                    .execute(&fixture.admin)
                    .await
                    .expect("changed source");
            }
            1 => {
                sqlx::query("UPDATE journal.sampler_cursor SET txid='80'::xid8,seq=80")
                    .execute(&fixture.admin)
                    .await
                    .expect("changed cursor");
            }
            2 => {
                fixture
                    .actor
                    .mark_partial(&overlap)
                    .expect("partial overlap");
            }
            _ => {
                producer
                    .hold_old_source(&fixture.operation)
                    .await
                    .expect("hold");
                fixture
                    .actor
                    .remove(&overlap)
                    .expect("missing held overlap");
            }
        }
        let before = state(&fixture.admin).await;
        assert_eq!(
            producer.hold_old_source(&fixture.operation).await,
            Err(if change < 2 {
                Closed::SourceChanged
            } else {
                Closed::Partial
            })
        );
        assert_eq!(
            state(&fixture.admin).await,
            before,
            "no writes on refusal {change}"
        );
    }
}

/// Exercise the same source validator as a real retry, rather than only
/// comparing hashes of otherwise unchecked fixture records.
pub async fn malformed_source_headers_are_closed(
    fixture: &Fixture,
    producer: &mut SeedProducer<MemorySeedSink, CountingControlPlane>,
    next: &Operation,
) {
    let original = fixture
        .actor
        .records(&next.binding(ArtifactKind::SeedSource))
        .expect("wellformed signed folded source");
    assert!(
        original
            .iter()
            .any(|record| matches!(record, Record::PriorSeed { .. }))
    );
    for later_epoch in [true, false] {
        let mut operation = next.clone();
        operation.operation_id = uuid::Uuid::new_v4();
        let cursor = if later_epoch {
            next.source.cp_cursor
        } else {
            operation.source.cp_cursor = fixture.operation.source.cp_cursor;
            operation.source.frozen_cut = operation.source.cp_cursor;
            operation.source.cp_cursor
        };
        let mut records = original.clone();
        let Record::Source {
            operation: header,
            cursor: header_cursor,
            true_hourly,
            ..
        } = &mut records[0]
        else {
            panic!("source header")
        };
        *header = operation.clone();
        *header_cursor = cursor;
        *true_hourly = true;
        let mut actor = fixture.actor.clone();
        actor
            .put(
                &operation.binding(ArtifactKind::SeedSource),
                &mut RecordsStream {
                    records: records.into(),
                    cut: cursor,
                },
            )
            .await
            .expect("malformed but complete source artifact");
        let before = state(&fixture.admin).await;
        assert_eq!(
            producer.hold_old_source(&operation).await,
            Err(if later_epoch {
                Closed::Provenance
            } else {
                Closed::Envelope
            }),
            "later-epoch raw header or raw header with prior-seed records must be refused by check_source"
        );
        assert_eq!(
            state(&fixture.admin).await,
            before,
            "malformed source refusal writes no quota or metadata"
        );
        assert!(
            actor
                .readback(
                    &metrilark_ingestion::budget_sampler::seed::ReadRequest::Slot(
                        operation.binding(ArtifactKind::SeedOverlap)
                    ),
                    0
                )
                .await
                .expect("overlap slot")
                .is_none(),
            "source refusal precedes overlap capture"
        );
    }
    assert_eq!(
        fixture
            .actor
            .records(&next.binding(ArtifactKind::SeedSource))
            .expect("original source"),
        original
    );
}
