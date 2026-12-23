//! R5 retains real dimensions; a positional suffix cannot prove that a
//! pending row or an unrelated dimension was already in the hourly source.
use crate::fixture::{organization, project};
use crate::quota_runtime::state;
use crate::seed_fixture::{Fixture, setup};
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, Outcome, Position, Record, RecordsStream, SeedSink,
};
use std::collections::BTreeMap;

pub(crate) async fn source(fixture: &Fixture) {
    for org in [organization(1), organization(2)] {
        sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,1)")
            .bind(org).bind(project(1)).bind(fixture.operation.scope.from_hour).execute(&fixture.admin).await.expect("dimensioned source");
    }
}

async fn prior_folded_generation(fixture: &mut Fixture) {
    let prior = fixture.operation.target;
    let prior_operation = uuid::Uuid::new_v4();
    sqlx::query(
        "UPDATE journal.journal_meta SET activation_id=$1,epoch=2,generation=2,operation_id=$2",
    )
    .bind(prior.activation_id)
    .bind(prior_operation)
    .execute(&fixture.admin)
    .await
    .expect("prior seeded generation");
    sqlx::query("UPDATE journal.journal_cursor SET activation_id=$1,epoch=2,certificate_kind='restore_floor',prefix_receipt_id=$2")
        .bind(prior.activation_id).bind(uuid::Uuid::new_v4()).execute(&fixture.admin).await.expect("prior J");
    sqlx::query("UPDATE journal.sampler_cursor SET activation_id=$1,epoch=2")
        .bind(prior.activation_id)
        .execute(&fixture.admin)
        .await
        .expect("prior Sc");
    sqlx::query("UPDATE journal.budget_snapshot SET seeded_epoch=2,seed_op_id=$1,seed_phase='verified',seed_target_dataset_id=$2,seed_target_activation_id=$3,seed_target_epoch=2,seed_old_source_sha256=sha256('prior-source'),seed_input_sha256=sha256('prior-input'),seed_cut_dataset_id=$2,seed_cut_activation_id=$3,seed_cut_epoch=2,seed_cut_txid=NULL,seed_cut_seq=NULL,ledger_final_receipt_id=$4 WHERE scope='global'")
        .bind(prior_operation).bind(prior.dataset_id).bind(prior.activation_id).bind(uuid::Uuid::new_v4())
        .execute(&fixture.admin).await.expect("prior verified folded marker");
    fixture.operation.source.cp_cursor.origin = prior;
    fixture.operation.source.frozen_cut.origin = prior;
    fixture.operation.target.activation_id = uuid::Uuid::new_v4();
    fixture.operation.target.epoch = 3;
}

async fn swap(retained: uuid::Uuid) -> BTreeMap<uuid::Uuid, i64> {
    let mut fixture = setup(None, 0).await;
    source(&fixture).await;
    fixture.event(80, 80, retained).await;
    fixture.operation.source.frozen_cut.position = Some(Position { txid: 80, seq: 80 });
    sqlx::query("UPDATE journal.sampler_cursor SET txid='80'::xid8,seq=80")
        .execute(&fixture.admin)
        .await
        .expect("accounted source cut");
    let old = fixture.raw_total().await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("exact hourly coverage");
    assert_eq!(
        fixture.raw_total().await,
        old,
        "capture is read-only for old hourly data"
    );
    let rows = fixture
        .actor
        .records(&fixture.operation.binding(ArtifactKind::SeedOverlap))
        .expect("overlap body");
    let retained: Vec<_> = rows
        .into_iter()
        .filter_map(|record| match record {
            Record::Retained { row } => Some(row),
            _ => None,
        })
        .collect();
    assert_eq!(retained.len(), 1);
    let row = &retained[0];
    assert_eq!((row.position.txid, row.position.seq), (80, 80));
    assert_eq!(row.quota.key.hour, fixture.operation.scope.from_hour);
    assert_eq!(
        (
            row.quota.key.project_id,
            row.quota.key.env_kind,
            row.quota.key.source_class,
            row.quota.key.bill_class
        ),
        (project(1), 1, 1, 1)
    );
    [organization(1), organization(2)]
        .into_iter()
        .map(|org| (org, 1 - i64::from(row.quota.key.organization_id == org)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn identical_position_and_hour_with_swapped_dimensions_changes_opposite_h0_corrections() {
    let a = swap(organization(1)).await;
    let b = swap(organization(2)).await;
    assert_eq!((a[&organization(1)], a[&organization(2)]), (0, 1));
    assert_eq!((b[&organization(1)], b[&organization(2)]), (1, 0));
    assert_eq!(
        a.values().sum::<i64>(),
        b.values().sum::<i64>(),
        "equal totals do not prove dimension coverage"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn pending_suffix_and_uncovered_dimensions_close_before_any_seed_dml() {
    for counted in [false, true] {
        let mut fixture = setup(None, 0).await;
        // Only A has hourly source; the retained B row is not interchangeable.
        sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,1)")
            .bind(organization(1)).bind(project(1)).bind(fixture.operation.scope.from_hour).execute(&fixture.admin).await.expect("A source");
        fixture.event(80, 80, organization(2)).await;
        fixture.operation.source.frozen_cut.position = Some(Position { txid: 80, seq: 80 });
        if counted {
            sqlx::query("UPDATE journal.sampler_cursor SET txid='80'::xid8,seq=80")
                .execute(&fixture.admin)
                .await
                .expect("source cut");
        }
        let before = state(&fixture.admin).await;
        let mut producer = fixture.producer().await;
        assert_eq!(
            producer
                .hold_old_source(&fixture.operation)
                .await
                .expect_err("unproven retained overlap"),
            if counted {
                Closed::Coverage
            } else {
                Closed::PendingOverlap
            }
        );
        assert_eq!(
            state(&fixture.admin).await,
            before,
            "old rows and metadata remain unchanged"
        );
    }
    let mut folded = setup(None, 0).await;
    source(&folded).await;
    prior_folded_generation(&mut folded).await;
    let before = state(&folded.admin).await;
    let mut producer = folded.producer().await;
    assert_eq!(
        producer
            .hold_old_source(&folded.operation)
            .await
            .expect_err("window-fold total cannot prove hourly coverage across another seed"),
        Closed::FoldedOnly
    );
    assert_eq!(
        state(&folded.admin).await,
        before,
        "no hourly body leaves prior folded data and verified marker intact"
    );
    drop(producer);
    let mut expired = setup(None, 0).await;
    // A short interval is still unprovable once it lies outside retained history.
    expired.operation.scope.from_hour -= Span::days(90);
    expired.operation.scope.to_hour = expired.operation.scope.from_hour + Span::hours(2);
    let before = state(&expired.admin).await;
    let mut producer = expired.producer().await;
    assert_eq!(
        producer
            .hold_old_source(&expired.operation)
            .await
            .expect_err("an empty expired interval is not verified true-hourly zero"),
        Closed::Coverage
    );
    assert_eq!(
        state(&expired.admin).await,
        before,
        "expired range never creates seed metadata or replaces quota rows"
    );
    drop(producer);
    for mismatch in [
        "UPDATE journal.budget_snapshot SET seeded_epoch=2 WHERE scope='global'",
        "INSERT INTO journal.budget_snapshot (scope,organization_id,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,seeded_epoch,written_at) SELECT 'organization','70000000-0000-4000-8000-00000000e601'::uuid,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,1,written_at FROM journal.budget_snapshot WHERE scope='global'",
    ] {
        let fixture = setup(None, 0).await;
        crate::fixture::exec_ok(&fixture.admin, mismatch).await;
        let before = state(&fixture.admin).await;
        let mut producer = fixture.producer().await;
        assert!(
            producer.hold_old_source(&fixture.operation).await.is_err(),
            "producer refuses malformed initial/non-global metadata"
        );
        assert_eq!(
            state(&fixture.admin).await,
            before,
            "malformed metadata is never overwritten by hold"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn signed_negative_final_net_is_seeded_and_other_cells_and_organizations_stay_exact() {
    let fixture = setup(None, -3).await;
    source(&fixture).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(101, 101, organization(2)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("signed final net");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    let rows: Vec<(uuid::Uuid, i64, bool)> = sqlx::query_as(
        "SELECT organization_id,count,seeded FROM journal.quota_usage ORDER BY organization_id",
    )
    .fetch_all(&fixture.admin)
    .await
    .expect("signed seed rows");
    assert_eq!(
        rows,
        vec![(organization(1), -3, true), (organization(2), 1, true)]
    );
    let before = state(&fixture.admin).await;
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::AlreadyVerified(_)
    ));
    assert_eq!(state(&fixture.admin).await, before);
    // A second hold must retain signed folded rows when exact independent
    // hourly evidence and the preceding verified input body are available.
    let mut actor = fixture.actor.clone();
    let mut hourly_op = fixture.operation.clone();
    hourly_op.operation_id = uuid::Uuid::new_v4();
    let source_cursor = staged.marker.cut;
    let mut hourly_records = vec![Record::Source {
        operation: hourly_op.clone(),
        cursor: source_cursor,
        snapshot: "independent-hourly".into(),
        true_hourly: true,
        ordinary: None,
    }];
    hourly_records.extend(
        actor
            .records(&fixture.operation.binding(ArtifactKind::SeedSource))
            .expect("original accepted hourly source")
            .into_iter()
            .filter_map(|record| match record {
                Record::Quota { mut row } => {
                    if row.key.organization_id == organization(2) {
                        row.count += 1;
                    }
                    Some(Record::Quota { row })
                }
                _ => None,
            }),
    );
    let hourly = actor
        .put(
            &hourly_op.binding(ArtifactKind::SeedSource),
            &mut RecordsStream {
                records: hourly_records.into(),
                cut: source_cursor,
            },
        )
        .await
        .expect("original hourly source plus exact retained increment fixture");
    let mut next = fixture.operation.clone();
    next.operation_id = uuid::Uuid::new_v4();
    next.target.activation_id = uuid::Uuid::new_v4();
    next.target.epoch = 3;
    next.source.cp_cursor = source_cursor;
    next.source.frozen_cut = source_cursor;
    next.source.prior_input_body = Some(staged.input);
    next.source.hourly_body = Some(hourly);
    fixture
        .actor
        .fail_next_put(ArtifactKind::SeedOverlap)
        .expect("retry next generation");
    assert_eq!(
        producer.hold_old_source(&next).await,
        Err(Closed::InjectedCrash)
    );
    crate::seed_resume::malformed_source_headers_are_closed(&fixture, &mut producer, &next).await;
    let prior_receipt: uuid::Uuid = sqlx::query_scalar(
        "SELECT ledger_final_receipt_id FROM journal.budget_snapshot WHERE scope='global'",
    )
    .fetch_one(&fixture.admin)
    .await
    .expect("prior marker receipt");
    sqlx::query(
        "UPDATE journal.budget_snapshot SET ledger_final_receipt_id=$1 WHERE scope='global'",
    )
    .bind(uuid::Uuid::new_v4())
    .execute(&fixture.admin)
    .await
    .expect("drift marker with same quota and cursor");
    let drifted = state(&fixture.admin).await;
    assert_eq!(
        producer.hold_old_source(&next).await,
        Err(Closed::SourceChanged)
    );
    assert_eq!(
        state(&fixture.admin).await,
        drifted,
        "marker drift is read-only refusal"
    );
    sqlx::query(
        "UPDATE journal.budget_snapshot SET ledger_final_receipt_id=$1 WHERE scope='global'",
    )
    .bind(prior_receipt)
    .execute(&fixture.admin)
    .await
    .expect("restore original marker");
    producer
        .hold_old_source(&next)
        .await
        .expect("signed prior image and previous verified marker permit recapture");
    assert_eq!(fixture.raw_total().await, -2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn mixed_decimal_width_xids_are_ordered_numerically_in_the_exact_suffix() {
    let fixture = setup(Some(Position { txid: 98, seq: 98 }), 0).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(99, 99, organization(1)).await;
    fixture.event(101, 101, organization(2)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("numeric xid suffix");
    assert_eq!(
        staged.marker.cut.position,
        Some(Position {
            txid: 101,
            seq: 101
        })
    );
    let positions: Vec<_> = fixture
        .actor
        .records(&fixture.operation.binding(ArtifactKind::SeedInput))
        .expect("seed input body")
        .into_iter()
        .filter_map(|record| match record {
            Record::Suffix { row } => Some(row.position.txid),
            _ => None,
        })
        .collect();
    assert_eq!(positions, vec![99, 101]);
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn partial_held_hourly_body_cannot_be_replayed_as_complete_source() {
    let fixture = setup(None, 0).await;
    source(&fixture).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("complete hold");
    fixture
        .actor
        .mark_partial(&fixture.operation.binding(ArtifactKind::SeedSource))
        .expect("partial source fixture");
    let before = state(&fixture.admin).await;
    assert!(
        producer.hold_old_source(&fixture.operation).await.is_err(),
        "receipt hash/count never proves a partial body"
    );
    assert_eq!(state(&fixture.admin).await, before);
}
