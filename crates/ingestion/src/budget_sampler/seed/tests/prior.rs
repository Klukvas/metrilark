//! Prior-seed provenance and final CP receipt checks before any apply.
use super::*;

#[tokio::test]
async fn prior_seed_requires_full_verified_body_and_preserves_exact_folded_keys() {
    let old = operation();
    let mut sink = MemorySeedSink::new();
    let source_cursor = Cursor {
        origin: origin(1),
        position: None,
    };
    let source = put(
        &mut sink,
        &old,
        ArtifactKind::SeedSource,
        source_cursor,
        vec![Record::Source {
            operation: old.clone(),
            cursor: source_cursor,
            snapshot: "1:2:".into(),
            true_hourly: true,
            ordinary: None,
        }],
    )
    .await;
    let cell = LedgerRow {
        environment_id: Uuid::from_u128(80),
        window_start: at(0),
        quota: row(5),
    };
    let ledger = FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(60),
        operation_id: old.operation_id,
        target: old.target,
        cursor: cursor(None),
        counts_sha256: ledger_digest(std::slice::from_ref(&cell)).expect("counts"),
    };
    let input = put(
        &mut sink,
        &old,
        ArtifactKind::SeedInput,
        cursor(None),
        vec![
            Record::Input {
                operation: old.clone(),
                source: source.clone(),
                ledger,
            },
            Record::Ledger { row: cell.clone() },
            Record::Cut {
                cursor: cursor(None),
            },
        ],
    )
    .await;
    let mut marker = input::validate_input(&mut sink, &old, &source, &input)
        .await
        .expect("old body");
    marker.verified = true;
    let next = Operation {
        operation_id: Uuid::from_u128(90),
        target: origin(3),
        source: SourceContext {
            ordinary_certificate_id: Uuid::from_u128(30),
            cp_cursor: cursor(None),
            frozen_cut: cursor(None),
            hourly_body: None,
            prior_input_body: Some(input.clone()),
        },
        scope: old.scope,
    };
    let records = provenance::prior_seed(&mut sink, &next, &marker)
        .await
        .expect("complete prior body");
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[1],
        Record::FoldedKey {
            key: cell.quota.key
        }
    );
    // The previous verified input confirms only this complete six-dimensional
    // key. A prior marker cannot authorize signed rows in any other cell.
    let mut hourly_op = next.clone();
    hourly_op.operation_id = Uuid::from_u128(91);
    let hourly = put(
        &mut sink,
        &hourly_op,
        ArtifactKind::SeedSource,
        cursor(None),
        vec![Record::Source {
            operation: hourly_op.clone(),
            cursor: cursor(None),
            snapshot: "independent-hourly".into(),
            true_hourly: true,
            ordinary: None,
        }],
    )
    .await;
    for dimension in 0..8 {
        let mut checked = next.clone();
        checked.operation_id = Uuid::from_u128(100 + dimension);
        checked.source.hourly_body = Some(hourly.clone());
        let mut quota = row(-3);
        match dimension {
            1 => quota.key.organization_id = Uuid::from_u128(41),
            2 => quota.key.project_id = Uuid::from_u128(51),
            3 => quota.key.env_kind = 2,
            4 => quota.key.source_class = 2,
            5 => quota.key.bill_class = 2,
            6 => quota.key.hour = at(1),
            7 => {
                quota.key.project_id = Uuid::from_u128(51);
                quota.count = 3;
            }
            _ => {}
        }
        let mut source_records = vec![Record::Source {
            operation: checked.clone(),
            cursor: cursor(None),
            snapshot: "folded-source".into(),
            true_hourly: false,
            ordinary: None,
        }];
        source_records.extend(records.clone());
        source_records.push(Record::Quota { row: quota });
        let source = put(
            &mut sink,
            &checked,
            ArtifactKind::SeedSource,
            cursor(None),
            source_records,
        )
        .await;
        assert_eq!(
            evidence::check_source(&mut sink, &checked, &source).await,
            if dimension == 0 || dimension == 7 {
                Ok(())
            } else {
                Err(Closed::Envelope)
            },
            "signed source must match the confirmed FoldedKey in dimension {dimension}"
        );
    }
    let missing = Operation {
        source: SourceContext {
            prior_input_body: None,
            ..next.source.clone()
        },
        ..next.clone()
    };
    assert_eq!(
        provenance::prior_seed(&mut sink, &missing, &marker).await,
        Err(Closed::Partial)
    );
    let mut unverified = marker.clone();
    unverified.verified = false;
    assert_eq!(
        provenance::prior_seed(&mut sink, &next, &unverified).await,
        Err(Closed::Provenance)
    );
    sink.mark_partial(&input.envelope.binding)
        .expect("lost body");
    assert_eq!(
        provenance::prior_seed(&mut sink, &next, &marker).await,
        Err(Closed::Partial)
    );
}

#[tokio::test]
async fn final_cp_receipt_hash_and_negative_cell_are_checked_before_apply() {
    let op = operation();
    let mut sink = MemorySeedSink::new();
    let old = Cursor {
        origin: origin(1),
        position: None,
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
    let negative = LedgerRow {
        environment_id: Uuid::from_u128(80),
        window_start: at(0),
        quota: row(-1),
    };
    let ledger = FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(60),
        operation_id: op.operation_id,
        target: op.target,
        cursor: cursor(None),
        counts_sha256: ledger_digest(std::slice::from_ref(&negative))
            .expect("negative preserves signed bytes"),
    };
    let input = put(
        &mut sink,
        &op,
        ArtifactKind::SeedInput,
        cursor(None),
        vec![
            Record::Input {
                operation: op.clone(),
                source: source.clone(),
                ledger,
            },
            Record::Ledger { row: negative },
            Record::Cut {
                cursor: cursor(None),
            },
        ],
    )
    .await;
    assert!(
        input::validate_input(&mut sink, &op, &source, &input)
            .await
            .is_ok()
    );
    let other = Operation {
        operation_id: Uuid::from_u128(100),
        ..op.clone()
    };
    let source = put(
        &mut sink,
        &other,
        ArtifactKind::SeedSource,
        old,
        vec![Record::Source {
            operation: other.clone(),
            cursor: old,
            snapshot: "1:2:".into(),
            true_hourly: true,
            ordinary: None,
        }],
    )
    .await;
    let ledger = FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(60),
        operation_id: other.operation_id,
        target: other.target,
        cursor: cursor(None),
        counts_sha256: [0; 32],
    };
    let input = put(
        &mut sink,
        &other,
        ArtifactKind::SeedInput,
        cursor(None),
        vec![
            Record::Input {
                operation: other.clone(),
                source: source.clone(),
                ledger,
            },
            Record::Cut {
                cursor: cursor(None),
            },
        ],
    )
    .await;
    assert_eq!(
        input::validate_input(&mut sink, &other, &source, &input).await,
        Err(Closed::FinalReceipt)
    );
}
