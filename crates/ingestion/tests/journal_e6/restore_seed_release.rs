//! 4-07 S15b: two seeds in a row through the real one-shot actor. The second
//! restore holds a non-raw source (it carries the first seed's verified
//! marker); cancelling it before the reserve must put that verified marker
//! back exactly, not the raw all-NULL state. 4-07 S15c: release is open only
//! until this operation reserves; a previous restore's id does not block it.
use crate::fixture::organization;
use crate::seed_evidence::source;
use crate::seed_fixture::{ActorRoot, Fixture, setup};
use metrilark_ingestion::budget_sampler::seed::sink_actor::ActorSink;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, CountingControlPlane, Cursor, HeldSource, Operation, Outcome,
    ReadRequest, Receipt, Record, RecordsStream, SeedProducer, SeedSink,
};

/// Every seed column of the global snapshot, as text, for exact comparison.
async fn seed_marker(fixture: &Fixture) -> Vec<Option<String>> {
    sqlx::query_scalar("SELECT ARRAY[seeded_epoch::text,seed_op_id::text,seed_phase,seed_target_dataset_id::text,seed_target_activation_id::text,seed_target_epoch::text,encode(seed_old_source_sha256,'hex'),encode(seed_input_sha256,'hex'),seed_cut_dataset_id::text,seed_cut_activation_id::text,seed_cut_epoch::text,seed_cut_txid::text,seed_cut_seq::text,ledger_final_receipt_id::text] FROM journal.budget_snapshot WHERE scope='global'")
        .fetch_one(&fixture.admin)
        .await
        .expect("seed marker")
}

/// The quota rows of the first seed's accepted source, read back from the
/// actor store, with the retained org-2 event added: an exact independent
/// true-hourly image of the epoch-2 source.
async fn hourly_source(fixture: &Fixture, cursor: Cursor) -> Receipt {
    let mut own = fixture.store.sink(&fixture.operation).await;
    let request = ReadRequest::Slot(fixture.operation.binding(ArtifactKind::SeedSource));
    let mut rows = Vec::new();
    let mut offset = 0;
    loop {
        let page = own
            .readback(&request, offset)
            .await
            .expect("first source readback")
            .expect("first source slot");
        rows.extend(page.records.into_iter().filter_map(|record| match record {
            Record::Quota { mut row } => {
                if row.key.organization_id == organization(2) {
                    row.count += 1;
                }
                Some(Record::Quota { row })
            }
            _ => None,
        }));
        if page.complete {
            break;
        }
        offset = page.next_offset;
    }
    own.finish().await.expect("first actor session ends");
    let mut hourly_op = fixture.operation.clone();
    hourly_op.operation_id = uuid::Uuid::new_v4();
    let mut records = vec![Record::Source {
        operation: hourly_op.clone(),
        cursor,
        snapshot: "independent-hourly".into(),
        true_hourly: true,
        ordinary: None,
    }];
    records.extend(rows);
    let mut sink = fixture.store.sink(&hourly_op).await;
    let receipt = sink
        .put(
            &hourly_op.binding(ArtifactKind::SeedSource),
            &mut RecordsStream {
                records: records.into(),
                cut: cursor,
            },
        )
        .await
        .expect("hourly source in the actor store");
    sink.finish().await.expect("hourly actor session ends");
    receipt
}

/// The first restore, seeded and verified on the actor: the epoch-2 marker
/// and the input body the next seed must name as its prior.
async fn first_seed(fixture: &Fixture) -> (Cursor, Receipt) {
    source(fixture).await;
    let mut producer = fixture.actor_producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("first hold");
    fixture.activate().await;
    fixture.event(101, 101, organization(2)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("first stage");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    (staged.marker.cut, staged.input)
}

fn second_operation(first: &Operation, cut: Cursor, prior: Receipt, hourly: Receipt) -> Operation {
    let mut next = first.clone();
    next.operation_id = uuid::Uuid::new_v4();
    next.target.activation_id = uuid::Uuid::new_v4();
    next.target.epoch = 3;
    next.source.cp_cursor = cut;
    next.source.frozen_cut = cut;
    next.source.prior_input_body = Some(prior);
    next.source.hourly_body = Some(hourly);
    next
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn release_restores_the_prior_verified_marker_of_a_second_seed() {
    ActorRoot::announce_same_uid();
    let fixture = setup(None, -3).await;
    let (cut, prior_input) = first_seed(&fixture).await;
    // journal_meta keeps naming the first restore: at generation >= 2 its
    // operation_id is never NULL (journal_meta_operation_check).
    let verified = seed_marker(&fixture).await;
    assert_eq!(verified[0].as_deref(), Some("2"), "seeded epoch 2");
    assert_eq!(verified[2].as_deref(), Some("verified"));
    let raw = fixture.raw_total().await;
    let hourly = hourly_source(&fixture, cut).await;
    let next = second_operation(&fixture.operation, cut, prior_input, hourly);
    let mut producer = fixture.actor_producer_with(&fixture.store, &next).await;
    let held = producer
        .hold_old_source(&next)
        .await
        .expect("non-raw hold under the verified marker");
    let next_id = next.operation_id.to_string();
    let held_marker = seed_marker(&fixture).await;
    assert_eq!(held_marker[1].as_deref(), Some(next_id.as_str()));
    assert_eq!(held_marker[2].as_deref(), Some("held_old_source"));
    producer
        .release_held(&next, &held)
        .await
        .expect("release before the reserve");
    assert_eq!(
        seed_marker(&fixture).await,
        verified,
        "the first seed's verified marker is back, field for field"
    );
    assert_eq!(fixture.raw_total().await, raw, "quota rows untouched");
    producer
        .release_held(&next, &held)
        .await
        .expect("exact retry of the release");
    assert_eq!(seed_marker(&fixture).await, verified, "no DML on retry");
    drop(producer);
    let mut again = fixture.actor_producer_with(&fixture.store, &next).await;
    let held = again
        .hold_old_source(&next)
        .await
        .expect("the restored marker permits the same hold again");
    assert_eq!(
        seed_marker(&fixture).await,
        held_marker,
        "the second hold is the first one"
    );
    refused_after_own_reserve(&fixture, &mut again, &next, &held, &held_marker).await;
    assert_eq!(fixture.raw_total().await, raw, "quota rows untouched");
}

/// Once this operation names the journal, release is over: first with the
/// meta still at the source origin (the operation clause alone), then in
/// the shape `reserve_generation` leaves (target epoch, this operation).
async fn refused_after_own_reserve(
    fixture: &Fixture,
    producer: &mut SeedProducer<ActorSink, CountingControlPlane>,
    next: &Operation,
    held: &HeldSource,
    held_marker: &[Option<String>],
) {
    sqlx::query("UPDATE journal.journal_meta SET operation_id=$1")
        .bind(next.operation_id)
        .execute(&fixture.admin)
        .await
        .expect("this operation names the source generation");
    assert_eq!(
        producer.release_held(next, held).await,
        Err(Closed::Provenance)
    );
    assert_eq!(seed_marker(fixture).await, held_marker, "no DML");
    sqlx::query("UPDATE journal.journal_meta SET activation_id=$1,epoch=$2,generation=$2,phase='pending',operation_id=$3")
        .bind(next.target.activation_id).bind(next.target.epoch).bind(next.operation_id)
        .execute(&fixture.admin).await.expect("reserved target generation");
    assert_eq!(
        producer.release_held(next, held).await,
        Err(Closed::Provenance),
        "after this operation's reserve the target exists: no release"
    );
    assert_eq!(seed_marker(fixture).await, held_marker, "no DML");
}
