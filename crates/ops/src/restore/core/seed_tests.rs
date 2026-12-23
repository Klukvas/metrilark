//! The order and the operation identity of the seed steps, on a fake producer.
use super::{
    SeedRefused, SeedSteps, WindowConsistency, WindowPins, abandon, hold, seed_operation,
    seed_target,
};
use chrono::{TimeZone as _, Utc};
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, Cursor, Envelope, FinalLedgerReceipt, HeldSource, Marker, Operation,
    OrganizationScope, Origin, Outcome, Receipt, Scope, SourceContext, StagedInput,
};
use uuid::Uuid;

#[derive(Default)]
struct Fake {
    calls: Vec<&'static str>,
    apply: Option<Outcome>,
    stage: Option<Closed>,
    read: Option<Result<Marker, Closed>>,
    staged: Option<StagedInput>,
    window: Option<Result<WindowConsistency, Closed>>,
}

#[derive(Default)]
struct Pins(Option<Uuid>);
impl WindowPins for Pins {
    async fn read_pin(&mut self, _: &Operation) -> Result<Option<Uuid>, Closed> {
        Ok(self.0)
    }
    async fn publish_pin(&mut self, _: &Operation, pin: Uuid) -> Result<(), Closed> {
        assert!(self.0.is_none(), "no overwrite");
        self.0 = Some(pin);
        Ok(())
    }
}

fn origin(epoch: i32) -> Origin {
    Origin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(10 + epoch as u128),
        epoch,
    }
}

fn operation() -> Operation {
    let source = Cursor {
        origin: origin(1),
        position: None,
    };
    seed_operation(
        Uuid::from_u128(77),
        origin(2),
        Scope {
            organization: OrganizationScope::All,
            from_hour: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            to_hour: Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap(),
        },
        SourceContext {
            ordinary_certificate_id: Uuid::from_u128(5),
            cp_cursor: source,
            frozen_cut: source,
            hourly_body: None,
            prior_input_body: None,
        },
    )
}

fn receipt(operation: &Operation, kind: ArtifactKind) -> Receipt {
    let input = kind == ArtifactKind::SeedInput;
    Receipt {
        receipt_id: Uuid::from_u128(if input { 10 } else { 9 }),
        envelope: Envelope {
            binding: operation.binding(kind),
            cursor: if input {
                marker(operation).cut
            } else {
                operation.source.cp_cursor
            },
            row_count: 1,
            byte_count: 1,
            sha256: if input { [2; 32] } else { [1; 32] },
        },
    }
}

fn marker(operation: &Operation) -> Marker {
    Marker {
        operation_id: operation.operation_id,
        target: operation.target,
        source_sha256: [1; 32],
        input_sha256: [2; 32],
        cut: Cursor {
            origin: operation.target,
            position: None,
        },
        ledger_final_receipt_id: Uuid::from_u128(8),
        verified: true,
    }
}

fn ledger(operation: &Operation) -> FinalLedgerReceipt {
    FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(8),
        operation_id: operation.operation_id,
        target: operation.target,
        cursor: Cursor {
            origin: operation.target,
            position: None,
        },
        counts_sha256: [3; 32],
    }
}

impl SeedSteps for Fake {
    async fn hold_old_source(&mut self, operation: &Operation) -> Result<HeldSource, Closed> {
        self.calls.push("hold");
        Ok(HeldSource {
            source: receipt(operation, ArtifactKind::SeedSource),
            overlap: receipt(operation, ArtifactKind::SeedOverlap),
        })
    }
    async fn release_held(&mut self, _: &Operation, _: &HeldSource) -> Result<(), Closed> {
        self.calls.push("release");
        Ok(())
    }
    async fn final_staged(
        &mut self,
        operation: &Operation,
        _: &FinalLedgerReceipt,
    ) -> Result<StagedInput, Closed> {
        self.calls.push("stage");
        if let Some(reason) = self.stage.clone() {
            return Err(reason);
        }
        if let Some(staged) = self.staged.take() {
            return Ok(staged);
        }
        Ok(StagedInput {
            source: receipt(operation, ArtifactKind::SeedSource),
            input: receipt(operation, ArtifactKind::SeedInput),
            marker: marker(operation),
        })
    }
    async fn apply_verified(&mut self, operation: &Operation) -> Outcome {
        self.calls.push("apply");
        self.apply
            .take()
            .unwrap_or_else(|| Outcome::Verified(marker(operation)))
    }
    async fn read_verified(&mut self, operation: &Operation) -> Result<Marker, Closed> {
        self.calls.push("read_verified");
        self.read.take().unwrap_or_else(|| Ok(marker(operation)))
    }
    async fn read_window(
        &mut self,
        op: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<WindowConsistency, Closed> {
        self.calls.push("read_window");
        self.window
            .take()
            .unwrap_or_else(|| Ok(crate::fencing::fake::window(op, ledger)))
    }
    async fn replay_window(
        &mut self,
        op: &Operation,
        ledger: &FinalLedgerReceipt,
        _: Uuid,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        self.calls.push("confirm_window");
        let staged = StagedInput {
            source: receipt(op, ArtifactKind::SeedSource),
            input: receipt(op, ArtifactKind::SeedInput),
            marker: marker(op),
        };
        Ok((staged, crate::fencing::fake::window(op, ledger)))
    }
}

#[tokio::test]
async fn the_seed_operation_is_the_journal_operation() {
    let operation = operation();
    let mut steps = Fake::default();
    let foreign = Some(Uuid::from_u128(78));
    for journal in [None, foreign] {
        assert_eq!(
            seed_target(
                &mut steps,
                &mut Pins::default(),
                &operation,
                &ledger(&operation),
                journal
            )
            .await,
            Err(SeedRefused::OperationMismatch)
        );
    }
    let mut other_receipt = ledger(&operation);
    other_receipt.operation_id = Uuid::from_u128(78);
    let journal = Some(operation.operation_id);
    assert_eq!(
        seed_target(
            &mut steps,
            &mut Pins::default(),
            &operation,
            &other_receipt,
            journal
        )
        .await,
        Err(SeedRefused::OperationMismatch)
    );
    assert!(steps.calls.is_empty(), "refused before any seed call");
    assert_eq!(
        seed_target(
            &mut steps,
            &mut Pins::default(),
            &operation,
            &ledger(&operation),
            journal
        )
        .await,
        Ok(marker(&operation))
    );
    assert_eq!(
        steps.calls,
        ["stage", "apply", "read_verified", "read_window"]
    );
}

#[tokio::test]
async fn hold_release_and_retry_after_crash() {
    let operation = operation();
    let mut steps = Fake::default();
    let held = hold(&mut steps, &operation).await.unwrap();
    abandon(&mut steps, &operation, &held).await.unwrap();
    assert_eq!(steps.calls, ["hold", "release"]);
    let journal = Some(operation.operation_id);
    let mut retried = Fake {
        apply: Some(Outcome::AlreadyVerified(marker(&operation))),
        ..Fake::default()
    };
    assert_eq!(
        seed_target(
            &mut retried,
            &mut Pins::default(),
            &operation,
            &ledger(&operation),
            journal
        )
        .await,
        Ok(marker(&operation))
    );
    let mut closed = Fake {
        stage: Some(Closed::Partial),
        ..Fake::default()
    };
    assert_eq!(
        seed_target(
            &mut closed,
            &mut Pins::default(),
            &operation,
            &ledger(&operation),
            journal
        )
        .await,
        Err(SeedRefused::Closed(Closed::Partial))
    );
    assert_eq!(closed.calls, ["stage"], "no apply after a refused stage");
    let mut refused = Fake {
        apply: Some(Outcome::Closed(Closed::Conflict)),
        ..Fake::default()
    };
    assert_eq!(
        seed_target(
            &mut refused,
            &mut Pins::default(),
            &operation,
            &ledger(&operation),
            journal
        )
        .await,
        Err(SeedRefused::Closed(Closed::Conflict))
    );
}

#[tokio::test]
async fn the_committed_marker_must_match_the_staged_receipts_even_on_retry() {
    let op = operation();
    let ledger = ledger(&op);
    for change in 0..9 {
        let mut read = marker(&op);
        match change {
            0 => read.verified = false,
            1 => read.operation_id = Uuid::new_v4(),
            2 => read.target.activation_id = Uuid::new_v4(),
            3 => {
                read.cut.position =
                    Some(metrilark_ingestion::budget_sampler::seed::Position { txid: 1, seq: 1 })
            }
            4 => read.source_sha256[0] ^= 1,
            5 => read.input_sha256[0] ^= 1,
            6 => read.ledger_final_receipt_id = Uuid::new_v4(),
            7 => read.cut.origin.epoch += 1,
            _ => (),
        }
        let mut steps = Fake {
            read: Some(if change == 8 {
                Err(Closed::Database)
            } else {
                Ok(read)
            }),
            apply: Some(Outcome::AlreadyVerified(marker(&op))),
            ..Fake::default()
        };
        let reason = if change == 8 {
            Closed::Database
        } else {
            Closed::Conflict
        };
        assert_eq!(
            seed_target(
                &mut steps,
                &mut Pins::default(),
                &op,
                &ledger,
                Some(op.operation_id)
            )
            .await,
            Err(SeedRefused::Closed(reason))
        );
        assert_eq!(steps.calls, ["stage", "apply", "read_verified"]);
    }
}

#[tokio::test]
async fn inconsistent_inputs_are_refused_before_any_apply() {
    let op = operation();
    let ledger = ledger(&op);
    for change in 0..7 {
        let mut staged = Fake::default().final_staged(&op, &ledger).await.unwrap();
        match change {
            0 => staged.source.envelope.sha256[0] ^= 1,
            1 => staged.input.envelope.sha256[0] ^= 1,
            2 => staged.input.envelope.binding.operation_id = Uuid::new_v4(),
            3 => staged.marker.ledger_final_receipt_id = Uuid::new_v4(),
            4 => staged.input.receipt_id = staged.source.receipt_id,
            5 => staged.input.envelope.cursor = staged.source.envelope.cursor,
            _ => staged.source.envelope.byte_count = 0,
        }
        let mut steps = Fake {
            staged: Some(staged),
            ..Fake::default()
        };
        assert!(
            seed_target(
                &mut steps,
                &mut Pins::default(),
                &op,
                &ledger,
                Some(op.operation_id)
            )
            .await
            .is_err()
        );
        assert_eq!(steps.calls, ["stage"]);
    }
}

#[tokio::test]
async fn zero_is_never_an_empty_position_or_a_valid_seed_cut() {
    let bad = Some(metrilark_ingestion::budget_sampler::seed::Position { txid: 0, seq: 1 });
    let op = operation();
    let mut invalid_ledger = ledger(&op);
    invalid_ledger.cursor.position = bad;
    let journal = Some(op.operation_id);
    let mut steps = Fake::default();
    assert_eq!(
        seed_target(
            &mut steps,
            &mut Pins::default(),
            &op,
            &invalid_ledger,
            journal
        )
        .await,
        Err(SeedRefused::Closed(Closed::Provenance))
    );
    assert!(steps.calls.is_empty());
    let mut staged = Fake::default()
        .final_staged(&op, &ledger(&op))
        .await
        .unwrap();
    staged.marker.cut.position = bad;
    staged.input.envelope.cursor.position = bad;
    steps.staged = Some(staged);
    assert_eq!(
        seed_target(&mut steps, &mut Pins::default(), &op, &ledger(&op), journal).await,
        Err(SeedRefused::Closed(Closed::Provenance))
    );
    assert_eq!(steps.calls, ["stage"]);
}

#[tokio::test]
async fn window_status_binds_both_receipts_cut_target_and_signed_totals() {
    let op = operation();
    let ledger = ledger(&op);
    for change in 0..11 {
        let mut window = crate::fencing::fake::window(&op, &ledger);
        let WindowConsistency::VerifiedSeed(ref mut seed) = window else {
            unreachable!()
        };
        match change {
            0 => seed.operation_id = Uuid::new_v4(),
            1 => seed.target.activation_id = Uuid::new_v4(),
            2 => seed.target.epoch += 1,
            3 => seed.seed_receipt_id = Uuid::new_v4(),
            4 => seed.input_receipt_id = Uuid::new_v4(),
            5 => seed.cut_seq = Some(1),
            6 => seed.cp_snapshot_hash[0] ^= 1,
            7 => seed.marker_receipt_id = Uuid::nil(),
            8 => seed.seed_image_window_units = 10,
            9 => {
                seed.organization_scope = metrilark_metering::OrganizationScope::One(Uuid::new_v4())
            }
            _ => seed.target.dataset_id = Uuid::new_v4(),
        }
        let mut steps = Fake {
            window: Some(Ok(window)),
            ..Fake::default()
        };
        let mut pins = Pins::default();
        assert_eq!(
            seed_target(&mut steps, &mut pins, &op, &ledger, Some(op.operation_id)).await,
            Err(SeedRefused::Closed(Closed::Conflict))
        );
        assert!(pins.0.is_none());
    }
}
