use super::{
    fixtures::{CountingControlPlane, MemorySeedSink, RecordsStream},
    stream::Replay,
    *,
};
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use uuid::Uuid;

fn origin(epoch: i32) -> Origin {
    Origin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(epoch as u128 + 10),
        epoch,
    }
}
fn at(hour: u32) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&format!("2026-11-30T{hour:02}:00:00Z"))
        .expect("fixture hour")
        .to_utc()
}
fn cursor(position: Option<Position>) -> Cursor {
    Cursor {
        origin: origin(2),
        position,
    }
}
pub(super) fn operation() -> Operation {
    Operation {
        operation_id: Uuid::from_u128(20),
        target: origin(2),
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: at(0),
            to_hour: at(2),
        },
        source: SourceContext {
            ordinary_certificate_id: Uuid::from_u128(30),
            cp_cursor: Cursor {
                origin: origin(1),
                position: None,
            },
            frozen_cut: Cursor {
                origin: origin(1),
                position: Some(Position {
                    txid: 200,
                    seq: 100,
                }),
            },
            hourly_body: None,
            prior_input_body: None,
        },
    }
}
pub(super) fn row(count: i64) -> QuotaRow {
    QuotaRow {
        key: QuotaKey {
            organization_id: Uuid::from_u128(40),
            project_id: Uuid::from_u128(50),
            env_kind: 1,
            source_class: 1,
            bill_class: 1,
            hour: at(0),
        },
        count,
    }
}
async fn put(
    sink: &mut MemorySeedSink,
    op: &Operation,
    kind: ArtifactKind,
    cut: Cursor,
    records: Vec<Record>,
) -> Receipt {
    sink.put(
        &op.binding(kind),
        &mut RecordsStream {
            records: records.into(),
            cut,
        },
    )
    .await
    .expect("fixture put")
}

#[tokio::test]
async fn sink_exact_create_once_retry_and_changed_content_scope_kind_operation() {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let records = vec![Record::Cut {
        cursor: cursor(None),
    }];
    let first = put(
        &mut sink,
        &op,
        ArtifactKind::SeedInput,
        cursor(None),
        records.clone(),
    )
    .await;
    assert_eq!(
        first,
        put(
            &mut sink,
            &op,
            ArtifactKind::SeedInput,
            cursor(None),
            records
        )
        .await
    );
    let changed = cursor(Some(Position {
        txid: 101,
        seq: 101,
    }));
    assert_eq!(
        sink.put(
            &op.binding(ArtifactKind::SeedInput),
            &mut RecordsStream {
                records: vec![Record::Cut { cursor: changed }].into(),
                cut: changed
            }
        )
        .await,
        Err(Closed::Conflict)
    );
    let mut changed_scope = op.binding(ArtifactKind::SeedInput);
    changed_scope.scope.to_hour = at(3);
    assert!(
        sink.readback(&ReadRequest::Slot(changed_scope), 0)
            .await
            .is_err()
    );
    let mut wrong_kind = first.clone();
    wrong_kind.envelope.binding.kind = ArtifactKind::SeedSource;
    assert!(
        sink.readback(&ReadRequest::Receipt(wrong_kind), 0)
            .await
            .expect("missing kind")
            .is_none()
    );
    let mut wrong_op = first;
    wrong_op.envelope.binding.operation_id = Uuid::from_u128(21);
    assert!(
        sink.readback(&ReadRequest::Receipt(wrong_op), 0)
            .await
            .expect("missing op")
            .is_none()
    );
}

#[tokio::test]
async fn partial_slot_never_consumes_a_replacement_stream() {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    sink.mark_partial(&op.binding(ArtifactKind::SeedInput))
        .expect("partial");
    let mut stream = RecordsStream {
        records: VecDeque::from([Record::Cut {
            cursor: cursor(None),
        }]),
        cut: cursor(None),
    };
    assert_eq!(
        sink.put(&op.binding(ArtifactKind::SeedInput), &mut stream)
            .await,
        Err(Closed::Partial)
    );
    assert_eq!(stream.records.len(), 1);
    assert!(matches!(
        sink.readback(&ReadRequest::Slot(op.binding(ArtifactKind::SeedInput)), 0)
            .await,
        Err(Closed::Partial)
    ));
}

async fn image(
    cp: Option<Position>,
    suffix: Vec<Position>,
    staged: Option<Position>,
) -> Result<Marker, Closed> {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let old = Cursor {
        origin: origin(1),
        position: Some(Position { txid: 80, seq: 80 }),
    };
    let source = put(
        &mut sink,
        &op,
        ArtifactKind::SeedSource,
        old,
        vec![Record::Source {
            operation: op.clone(),
            cursor: old,
            snapshot: "1:2:".into(),
            true_hourly: true,
            ordinary: None,
        }],
    )
    .await;
    let ledger = FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(60),
        operation_id: op.operation_id,
        target: op.target,
        cursor: cursor(cp),
        counts_sha256: ledger_digest(&[])?,
    };
    let mut records = vec![Record::Input {
        operation: op.clone(),
        source: source.clone(),
        ledger,
    }];
    records.extend(suffix.into_iter().map(|position| Record::Suffix {
        row: RetainedRow {
            position,
            quota: row(1),
        },
    }));
    records.push(Record::Cut {
        cursor: cursor(staged),
    });
    let input = put(
        &mut sink,
        &op,
        ArtifactKind::SeedInput,
        cursor(staged),
        records,
    )
    .await;
    input::validate_input(&mut sink, &op, &source, &input).await
}

#[tokio::test]
async fn bottom_empty_first101_known100_empty_stays100_and_nonempty110() {
    let p = |n| {
        Some(Position {
            txid: n,
            seq: n as i64,
        })
    };
    assert_eq!(
        image(None, vec![], None)
            .await
            .expect("bottom")
            .cut
            .position,
        None
    );
    assert_eq!(
        image(None, vec![p(101).expect("101")], p(101))
            .await
            .expect("first")
            .cut
            .position,
        p(101)
    );
    assert_eq!(
        image(p(100), vec![], p(100))
            .await
            .expect("known empty")
            .cut
            .position,
        p(100)
    );
    assert_eq!(image(p(100), vec![], p(80)).await, Err(Closed::Provenance));
    assert_eq!(image(p(100), vec![], None).await, Err(Closed::Provenance));
    assert_eq!(
        image(p(100), vec![p(110).expect("110")], p(110))
            .await
            .expect("suffix")
            .cut
            .position,
        p(110)
    );
    assert_eq!(
        image(p(100), vec![p(110).expect("110")], p(100)).await,
        Err(Closed::Provenance)
    );
}

#[tokio::test]
async fn replay_checks_full_digest_not_only_receipt_header() {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let mut receipt = put(
        &mut sink,
        &op,
        ArtifactKind::SeedInput,
        cursor(None),
        vec![Record::Cut {
            cursor: cursor(None),
        }],
    )
    .await;
    receipt.envelope.sha256[0] ^= 1;
    assert!(
        Replay::new(receipt)
            .expect("header shape")
            .page(&mut sink)
            .await
            .is_err()
    );
}

#[test]
fn unknown_shape_partial_null_and_foreign_origin_are_closed() {
    assert!(serde_json::from_value::<Cursor>(serde_json::json!({"origin":{"dataset_id":Uuid::nil().to_string(),"activation_id":Uuid::nil().to_string(),"epoch":2},"position":{"txid":101}})).is_err());
    assert_eq!(
        sql::position(Some("101".into()), None),
        Err(Closed::Provenance)
    );
    assert_eq!(sql::position(None, Some(1)), Err(Closed::Provenance));
    let mut wrong = operation();
    wrong.target.dataset_id = Uuid::from_u128(999);
    assert_eq!(wrong.validate(), Err(Closed::Provenance));
    assert!(
        serde_json::from_value::<Binding>(serde_json::json!({"path":"/arbitrary","version":1}))
            .is_err()
    );
}

#[test]
fn signed_cp_net_and_real_project_window_fold_are_validated() {
    let mut ledger = LedgerRow {
        environment_id: Uuid::from_u128(80),
        window_start: at(1) + chrono::Duration::minutes(30),
        quota: row(5),
    };
    ledger.quota.key.hour = at(1);
    assert_eq!(ledger.validate(), Ok(()));
    ledger.quota.count = -1;
    assert_eq!(ledger.validate(), Ok(()));
    ledger.quota.count = 5;
    ledger.quota.key.project_id = Uuid::nil();
    assert_eq!(ledger.validate(), Err(Closed::Dimensions));
    ledger.quota.key.project_id = Uuid::from_u128(50);
    ledger.quota.key.hour = at(0);
    assert_eq!(ledger.validate(), Err(Closed::Dimensions));
}

#[test]
fn pruned_old_hour_and_future_range_are_never_proven_zero() {
    let now = at(2) + chrono::Duration::minutes(30);
    let recent = operation().scope;
    assert!(capture::retained_hours(&recent, now));
    let old = Scope {
        from_hour: recent.from_hour - chrono::Duration::days(90),
        to_hour: recent.to_hour - chrono::Duration::days(90),
        ..recent.clone()
    };
    assert!(!capture::retained_hours(&old, now));
    let future = Scope {
        to_hour: at(5),
        ..recent
    };
    assert!(!capture::retained_hours(&future, now));
}

mod arithmetic;
mod fetch;
mod prior;

#[test]
fn post_commit_readback_requires_the_same_active_seed_and_allows_only_forward_progress() {
    let op = operation();
    let at = |n| {
        cursor(Some(Position {
            txid: n,
            seq: n as i64,
        }))
    };
    let marker = Marker {
        operation_id: op.operation_id,
        target: op.target,
        source_sha256: [1; 32],
        input_sha256: [2; 32],
        cut: at(10),
        ledger_final_receipt_id: Uuid::from_u128(40),
        verified: true,
    };
    for change in 0..15 {
        let mut state = sql::State {
            cursor: at(10),
            meta: op.target,
            active: true,
            operation_id: Some(op.operation_id),
            seeded_epoch: Some(op.target.epoch),
            marker: Some(marker.clone()),
            phase: Some("verified".into()),
        };
        match change {
            0 => state.cursor = at(9),
            1 => state.cursor = cursor(None),
            2 => state.cursor.origin = origin(1),
            3 => state.meta = origin(1),
            4 => state.active = false,
            5 => state.operation_id = None,
            6 => state.operation_id = Some(Uuid::new_v4()),
            7 => state.seeded_epoch = Some(1),
            8 => state.phase = Some("final_staged".into()),
            9 => state.marker.as_mut().unwrap().verified = false,
            10 => state.marker.as_mut().unwrap().cut.origin = origin(1),
            11 => state.marker = None,
            12 => state.cursor = at(11),
            13 => {
                state.cursor = cursor(None);
                state.marker.as_mut().unwrap().cut = cursor(None);
            }
            _ => (),
        }
        let result = session::committed_marker(&op, &state);
        assert_eq!(result.is_ok(), change >= 12, "case {change}");
    }
}
