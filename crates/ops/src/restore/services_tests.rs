#![allow(clippy::unwrap_used)]
use super::frame::LIMIT;
use super::*;
use metrilark_ingestion::budget_sampler::seed::{
    self, Envelope, Origin, Scope, SourceContext,
    sink_actor::gap::{Header, Prearchive, ReceiptRef},
};
use metrilark_metering::restore_capture::RecoverySeal;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn operation() -> Operation {
    let origin = Origin {
        dataset_id: Uuid::from_u128(2),
        activation_id: Uuid::from_u128(3),
        epoch: 1,
    };
    let cursor = |n| Cursor {
        origin,
        position: Some(seed::Position {
            txid: n,
            seq: n as i64,
        }),
    };
    Operation {
        operation_id: Uuid::from_u128(1),
        target: Origin {
            activation_id: Uuid::from_u128(4),
            epoch: 2,
            ..origin
        },
        scope: Scope {
            organization: seed::OrganizationScope::All,
            from_hour: "2026-01-01T10:00:00Z".parse().unwrap(),
            to_hour: "2026-01-01T11:00:00Z".parse().unwrap(),
        },
        source: SourceContext {
            cp_cursor: cursor(10),
            frozen_cut: cursor(15),
            ordinary_certificate_id: Uuid::from_u128(5),
            hourly_body: None,
            prior_input_body: None,
        },
    }
}

fn receipt(op: &Operation, kind: ArtifactKind, id: u8) -> Receipt {
    Receipt {
        receipt_id: Uuid::from_u128(id.into()),
        envelope: Envelope {
            binding: op.binding(kind),
            cursor: op.source.frozen_cut,
            row_count: 1,
            byte_count: 50,
            sha256: [id; 32],
        },
    }
}

fn gap_request(op: &Operation) -> WorkerRequest {
    let cut = op.source.cp_cursor;
    let hour = op.scope.from_hour;
    let original = Prearchive {
        version: 1,
        live_window: op.live_window_reference(op.source.frozen_cut).unwrap(),
        operation: op.clone(),
        source: receipt(op, ArtifactKind::SeedSource, 6),
        overlap: receipt(op, ArtifactKind::SeedOverlap, 7),
        exposure_id: Uuid::from_u128(8),
        seal: RecoverySeal {
            certificate_id: op.source.ordinary_certificate_id,
            certificate_sha256: [1; 32],
            dataset_id: cut.origin.dataset_id,
            activation_id: cut.origin.activation_id,
            epoch: 1,
            cursor: (10, 10),
            certificate_cursor: (8, 8),
            sealed_until: hour,
            processed_until: hour,
            ordinary_until: hour,
            floor_p: hour,
            continuity_id: Uuid::from_u128(9),
            snapshot_sha256: [2; 32],
        },
        highwater: cut.position.unwrap(),
        floor: hour,
        oldest: seed::Position { txid: 14, seq: 14 },
        h0: hour,
        positions: [3; 32],
        suffix_count: 2,
        suffix_cut: op.source.frozen_cut.position,
        suffix_min: Some(hour),
        decision: [4; 32],
    };
    WorkerRequest {
        header: Header {
            binding: op.binding(ArtifactKind::SeedGapActuals),
            cut,
            certificate_id: original.seal.certificate_id,
            certificate_sha256: original.seal.certificate_sha256,
            source: ReceiptRef::from(&original.source),
            overlap: ReceiptRef::from(&original.overlap),
            exposure: original.pin().unwrap(),
            archive: None,
        },
        original,
    }
}

#[tokio::test]
async fn each_phase_reads_exactly_one_challenge_without_consuming_the_next_protocol() {
    let op = operation();
    let source = op.binding(ArtifactKind::SeedSource);
    let verify = op.binding(ArtifactKind::SeedVerification);
    for (phase, binding, command) in [
        (
            Phase::Source,
            source.clone(),
            Challenge::Source {
                operation: Box::new(op.clone()),
            },
        ),
        (
            Phase::Confirm,
            source,
            Challenge::Confirm {
                operation: Box::new(op.clone()),
                source: Box::new(receipt(&op, ArtifactKind::SeedSource, 6)),
            },
        ),
        (
            Phase::Gap,
            op.binding(ArtifactKind::SeedGapActuals),
            Challenge::Gap {
                request: Box::new(gap_request(&op)),
            },
        ),
        (
            Phase::Verify,
            verify.clone(),
            Challenge::Verify {
                cut: Cursor {
                    origin: op.target,
                    position: None,
                },
            },
        ),
        (
            Phase::Verify,
            verify,
            Challenge::Verify {
                cut: Cursor {
                    origin: op.target,
                    position: Some(seed::Position {
                        txid: 19,
                        seq: (1_i64 << 40) + 4,
                    }),
                },
            },
        ),
    ] {
        let (mut sender, mut receiver) = UnixStream::pair().unwrap();
        command.send(&mut sender).await.unwrap();
        sender.write_all(b"next").await.unwrap();
        let got = Challenge::read(&mut receiver, &binding, phase)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&got).unwrap(),
            serde_json::to_vec(&command).unwrap()
        );
        assert_eq!(
            receiver.read_u32().await.unwrap(),
            u32::from_be_bytes(*b"next")
        );
        for other in [Phase::Source, Phase::Confirm, Phase::Gap, Phase::Verify] {
            if other != phase {
                assert_eq!(got.check(&binding, other), Err(Closed::Session));
            }
        }
    }
}

#[test]
fn cross_operation_receipts_relabelled_exposure_and_parent_cuts_are_refused() {
    let op = operation();
    let binding = op.binding(ArtifactKind::SeedSource);
    let mut source = receipt(&op, ArtifactKind::SeedSource, 6);
    source.envelope.binding.operation_id = Uuid::from_u128(22);
    assert_eq!(
        Challenge::Confirm {
            operation: Box::new(op.clone()),
            source: Box::new(source)
        }
        .check(&binding, Phase::Confirm),
        Err(Closed::Provenance)
    );
    let mut gap = gap_request(&op);
    gap.original.suffix_count += 1;
    assert_eq!(
        Challenge::Gap {
            request: Box::new(gap)
        }
        .check(&op.binding(ArtifactKind::SeedGapActuals), Phase::Gap),
        Err(Closed::Provenance)
    );
    assert!(
        Challenge::Verify {
            cut: op.source.frozen_cut
        }
        .check(&op.binding(ArtifactKind::SeedVerification), Phase::Verify)
        .is_err()
    );
    let mut changed = binding;
    changed.operation_id = Uuid::from_u128(22);
    assert_eq!(
        Challenge::Source {
            operation: Box::new(op)
        }
        .check(&changed, Phase::Source),
        Err(Closed::Scope)
    );
}

#[tokio::test]
async fn truncated_oversized_and_ambiguous_challenges_never_start_a_capture() {
    let op = operation();
    let binding = op.binding(ArtifactKind::SeedVerification);
    let value = serde_json::to_string(&Challenge::Verify {
        cut: Cursor {
            origin: op.target,
            position: None,
        },
    })
    .unwrap();
    let len = value.len() as u32;
    for (size, bytes, reason) in [
        (0, String::new(), Closed::Cap),
        ((LIMIT + 1) as u32, String::new(), Closed::Cap),
        (len + 1, value.clone(), Closed::Session),
        (0, value.replace(",\"position\":null", ""), Closed::Envelope),
        (
            0,
            value.replace("\"position\":null", "\"position\":null,\"position\":null"),
            Closed::Envelope,
        ),
        (
            0,
            value.replace("\"phase\"", "\"extra\":1,\"phase\""),
            Closed::Envelope,
        ),
        (0, format!("{value} "), Closed::Envelope),
    ] {
        let (mut w, mut r) = UnixStream::pair().unwrap();
        w.write_u32(if size == 0 { bytes.len() as u32 } else { size })
            .await
            .unwrap();
        w.write_all(bytes.as_bytes()).await.unwrap();
        w.shutdown().await.unwrap();
        assert_eq!(
            Challenge::read(&mut r, &binding, Phase::Verify).await.err(),
            Some(reason)
        );
    }
}

#[tokio::test]
async fn the_hold_has_no_access_to_quota_seed_or_the_operator_login() {
    let mut cp = NoLedger;
    assert_eq!(cp.ready().await, Err(Closed::Provenance));
    assert_eq!(
        cp.start(operation().source.cp_cursor).await,
        Err(Closed::Provenance)
    );
    assert_eq!(cp.next().await, Err(Closed::Provenance));
    cp.release();
    let options = PgConnectOptions::new_without_pgpass();
    let check = |options, role| {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(options);
        let session = pool.connect_options();
        let result = login(session.get_username(), session.get_options(), role);
        assert_eq!(pool.size(), 0);
        result
    };
    for role in ["ledger_writer", SESSION_USER] {
        assert!(check(options.clone().username(role), role).is_ok());
        for other in ["cp_ingest", "cp_restore", "cp_failover", "cp_operator_cli"] {
            assert_eq!(
                check(options.clone().username(other), role),
                Err(Closed::Session)
            );
        }
        let override_role = options
            .clone()
            .username(role)
            .options([("role", "cp_restore")]);
        assert_eq!(check(override_role, role), Err(Closed::Session));
    }
}
