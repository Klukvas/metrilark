//! Fold all signed environments and the suffix before checking the final BIGINT fit.
use super::*;

async fn folded(counts: &[i64]) -> Result<Vec<QuotaRow>, Closed> {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let receipt = put(
        &mut sink,
        &op,
        ArtifactKind::SeedInput,
        cursor(None),
        counts
            .iter()
            .map(|count| Record::Ledger {
                row: LedgerRow {
                    environment_id: Uuid::from_u128(80),
                    window_start: at(0),
                    quota: row(*count),
                },
            })
            .collect(),
    )
    .await;
    input::quota_image(&mut sink, &receipt).await
}

#[tokio::test]
async fn wide_environment_fold_accepts_negative_and_cancelling_prefix_overflow() {
    assert_eq!(folded(&[i64::MAX, 1, -1]).await, Ok(vec![row(i64::MAX)]));
    assert_eq!(folded(&[i64::MIN, -1, 1]).await, Ok(vec![row(i64::MIN)]));
    assert_eq!(folded(&[-7, 2, 1]).await, Ok(vec![row(-4)]));
    assert_eq!(folded(&[i64::MAX, 1]).await, Err(Closed::CountOverflow));
    assert_eq!(folded(&[i64::MIN, -1]).await, Err(Closed::CountOverflow));
}

#[tokio::test]
async fn recapture_full_source_digest_preserves_original_header_and_source_bytes() {
    let op = operation();
    let old = op.source.cp_cursor;
    let mut sink = MemorySeedSink::new();
    let source = put(
        &mut sink,
        &op,
        ArtifactKind::SeedSource,
        old,
        vec![
            Record::Source {
                operation: op.clone(),
                cursor: old,
                snapshot: "original-snapshot".into(),
                true_hourly: true,
                ordinary: None,
            },
            Record::Quota { row: row(9) },
        ],
    )
    .await;
    let original = sink
        .records(&source.envelope.binding)
        .expect("original bytes");
    let mut reconstructed = RecordsStream {
        records: original.clone().into(),
        cut: old,
    };
    super::super::resume::unchanged_source(&mut reconstructed, &source)
        .await
        .expect("same complete source");
    let digest = source.envelope.sha256;
    let snapshot = "original-snapshot".to_owned();
    let records = vec![Record::OverlapRecaptured {
        operation: op.clone(),
        source: source.clone(),
        source_snapshot: snapshot,
        snapshot: "new-snapshot".into(),
        source_sha256: digest,
    }];
    let receipt = put(
        &mut sink,
        &op,
        ArtifactKind::SeedOverlap,
        old,
        records.clone(),
    )
    .await;
    assert_eq!(
        receipt,
        put(&mut sink, &op, ArtifactKind::SeedOverlap, old, records).await
    );
    assert_eq!(
        sink.records(&source.envelope.binding)
            .expect("unchanged source"),
        original
    );
    let mut reconstructed = RecordsStream {
        records: original.into(),
        cut: old,
    };
    super::super::resume::unchanged_source(&mut reconstructed, &source)
        .await
        .expect("complete exact retry");
}

#[tokio::test]
async fn overlap_put_failure_leaves_absent_slot_retryable_but_partial_slot_closed() {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let binding = op.binding(ArtifactKind::SeedOverlap);
    let records = VecDeque::from([Record::Cut {
        cursor: op.source.cp_cursor,
    }]);
    sink.fail_next_put(ArtifactKind::SeedOverlap)
        .expect("inject in put");
    let mut stream = RecordsStream {
        records: records.clone(),
        cut: op.source.cp_cursor,
    };
    assert_eq!(
        sink.put(&binding, &mut stream).await,
        Err(Closed::InjectedCrash)
    );
    assert_eq!(stream.records, records, "failed put pulled no data");
    assert_eq!(
        sink.readback(&ReadRequest::Slot(binding.clone()), 0).await,
        Ok(None)
    );
    let receipt = sink
        .put(&binding, &mut stream)
        .await
        .expect("absent slot retries");
    assert_eq!(
        sink.readback(&ReadRequest::Receipt(receipt), 0)
            .await
            .expect("read")
            .expect("complete")
            .records
            .len(),
        1
    );
    sink.mark_partial(&binding).expect("partial slot");
    let mut replacement = RecordsStream {
        records: records.clone(),
        cut: op.source.cp_cursor,
    };
    assert_eq!(
        sink.put(&binding, &mut replacement).await,
        Err(Closed::Partial)
    );
    assert_eq!(replacement.records, records, "partial slot never replaced");
}

#[tokio::test]
async fn recapture_rejects_changed_prior_verified_marker_with_same_cursor_and_quota_rows() {
    let previous = operation();
    let old = cursor(None);
    let mut sink = MemorySeedSink::new();
    let input = put(
        &mut sink,
        &previous,
        ArtifactKind::SeedInput,
        old,
        vec![Record::Cut { cursor: old }],
    )
    .await;
    let op = Operation {
        operation_id: Uuid::from_u128(90),
        target: origin(3),
        scope: previous.scope,
        source: SourceContext {
            ordinary_certificate_id: Uuid::from_u128(30),
            cp_cursor: old,
            frozen_cut: old,
            hourly_body: None,
            prior_input_body: Some(input.clone()),
        },
    };
    let marker = Marker {
        operation_id: previous.operation_id,
        target: old.origin,
        source_sha256: [1; 32],
        input_sha256: input.envelope.sha256,
        cut: old,
        ledger_final_receipt_id: Uuid::from_u128(60),
        verified: true,
    };
    let records = vec![
        Record::Source {
            operation: op.clone(),
            cursor: old,
            snapshot: "original-snapshot".into(),
            true_hourly: false,
            ordinary: None,
        },
        Record::PriorSeed { marker, input },
        Record::FoldedKey { key: row(-3).key },
        Record::Quota { row: row(-3) },
    ];
    let source = put(
        &mut sink,
        &op,
        ArtifactKind::SeedSource,
        old,
        records.clone(),
    )
    .await;
    let mut exact = RecordsStream {
        records: records.clone().into(),
        cut: old,
    };
    super::super::resume::unchanged_source(&mut exact, &source)
        .await
        .expect("same folded source");
    let mut drifted = records.clone();
    let Record::PriorSeed { marker, .. } = &mut drifted[1] else {
        panic!("prior marker")
    };
    marker.ledger_final_receipt_id = Uuid::from_u128(61);
    assert_eq!(drifted[3], records[3], "quota rows did not change");
    let mut drifted = RecordsStream {
        records: drifted.into(),
        cut: old,
    };
    assert_eq!(
        super::super::resume::unchanged_source(&mut drifted, &source).await,
        Err(Closed::SourceChanged)
    );
    let mut new_header = records;
    let Record::Source { snapshot, .. } = &mut new_header[0] else {
        panic!("header")
    };
    *snapshot = "new-snapshot".into();
    let mut new_header = RecordsStream {
        records: new_header.into(),
        cut: old,
    };
    assert_eq!(
        super::super::resume::unchanged_source(&mut new_header, &source).await,
        Err(Closed::SourceChanged),
        "comparison must preserve the original header identity"
    );
}
