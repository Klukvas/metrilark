#![allow(clippy::unwrap_used)]
use super::super::wire::Job;
use super::*;
use crate::restore::core::adjudication::Position;
use metrilark_ingestion::{
    budget_sampler::seed::{Envelope, Receipt},
    journal_readback::{derived_uuid, hex},
};
use metrilark_metering::{
    HourlyEvidenceRequest, NotApplicable, OrganizationScope, OriginIdentity, WindowConsistency,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) fn sample() -> (HoursSource, Inventory) {
    let mut op = super::super::tests::job().op;
    op.target = op.source.frozen_cut.origin;
    let cut = op.source.frozen_cut.position.unwrap();
    let status = op
        .live_window_reference(op.source.frozen_cut)
        .unwrap()
        .unwrap();
    let day = op.scope.from_hour.date_naive();
    let input = Inventory {
        request: HourlyEvidenceRequest {
            operation_id: op.operation_id,
            dataset_id: op.target.dataset_id,
            activation_id: op.target.activation_id,
            epoch: 1,
            organization_scope: OrganizationScope::All,
            from_hour: op.scope.from_hour,
            to_hour: op.scope.to_hour,
        },
        window: WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: op.operation_id,
            status_receipt_id: status,
            active: OriginIdentity {
                dataset_id: op.target.dataset_id,
                activation_id: op.target.activation_id,
                epoch: 1,
            },
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        }),
        scope_pin: [6; 32],
        required_cut: Some(Position {
            txid: cut.txid,
            seq: cut.seq,
        }),
        archive_from: day,
        archive_through: day,
        archive_digests: BTreeMap::from([(day, [5; 32])]),
        sealed_usage: vec![],
        organizations: [Uuid::new_v4()].into_iter().collect(),
        exclusions: vec![],
    };
    (
        HoursSource {
            operation: op,
            volume: Uuid::new_v4(),
            exposure: ReceiptRef {
                id: Uuid::new_v4(),
                sha256: [8; 32],
            },
            status,
            scope: input.scope_pin,
        },
        input,
    )
}

#[derive(Serialize)]
struct Record<'a> {
    version: u8,
    operation: &'a Operation,
    exposure: ReceiptRef,
    status: Uuid,
    scope: [u8; 32],
    pair: Receipt,
}

pub(super) fn proof(source: &HoursSource) -> Proof {
    let op = &source.operation;
    let checkpoint = serde_json::to_string(&Record {
        version: 1,
        operation: op,
        exposure: source.exposure,
        status: source.status,
        scope: source.scope,
        pair: Receipt {
            receipt_id: Uuid::new_v4(),
            envelope: Envelope {
                binding: op.binding(ArtifactKind::SeedVerification),
                cursor: op.source.frozen_cut,
                byte_count: 1000,
                row_count: 10,
                sha256: [13; 32],
            },
        },
    })
    .unwrap();
    let sha256: [u8; 32] = Sha256::new()
        .chain_update(b"metrilark-live-pair-v1\0")
        .chain_update(checkpoint.as_bytes())
        .finalize()
        .into();
    Proof {
        checkpoint,
        pin: ReceiptRef {
            id: derived_uuid("metrilark-live-pair-v1", &[&hex(&sha256)]),
            sha256,
        },
    }
}

#[tokio::test]
async fn each_phase_permits_exactly_its_own_programs() {
    let (source, input) = sample();
    let first = HoursJob::new(&source, &input, None).unwrap();
    let proof = proof(&source);
    let prior = first.validate(&source.operation, &proof).unwrap();
    let replay = HoursJob::new(&source, &input, Some(&prior)).unwrap();
    for (job, kind, phase, plan) in [
        (
            first,
            ArtifactKind::SeedVerification,
            Intent::CaptureHours,
            Plan::Verify,
        ),
        (
            replay,
            ArtifactKind::SeedSource,
            Intent::ConfirmHours,
            Plan::ConfirmOnly,
        ),
    ] {
        let request = Job {
            slot: "slot_a".into(),
            sampler_uid: 22002,
            op: source.operation.clone(),
            step: Step::Hours { job: Box::new(job) },
        };
        let mut bytes = Vec::new();
        services::frame::write(&mut bytes, &request).await.unwrap();
        let received: Job = services::frame::read(&mut bytes.as_slice()).await.unwrap();
        let binding = received.binding().unwrap();
        assert_eq!(binding.kind, kind);
        plan.check(&binding).unwrap();
        for action in [
            Intent::CaptureSource,
            Intent::ConfirmOnly,
            Intent::Reopen,
            Intent::Prepare,
            Intent::CaptureGap,
            Intent::ReplayGap,
            Intent::CaptureHours,
            Intent::ConfirmHours,
            Intent::RecheckHours,
        ] {
            let expected = if action == phase {
                Ok(Some(plan))
            } else {
                Err(Closed::Session)
            };
            assert_eq!(received.authorize(action), expected);
        }
        let result = ResultPin::Hours {
            proof: Box::new(proof.clone()),
        };
        let mut bytes = Vec::new();
        received.send_result(&mut bytes, &result).await.unwrap();
        request.receive_result(&mut bytes.as_slice()).await.unwrap();
        bytes.push(0);
        assert!(request.receive_result(&mut bytes.as_slice()).await.is_err());
    }
}

#[test]
fn replay_rejects_another_otherwise_valid_receipt() {
    let (source, input) = sample();
    let job = HoursJob::new(&source, &input, None).unwrap();
    let original = proof(&source);
    let different = proof(&source);
    let prior = job.validate(&source.operation, &original).unwrap();
    job.validate(&source.operation, &different).unwrap();
    let replay = HoursJob::new(&source, &input, Some(&prior)).unwrap();
    assert!(replay.validate(&source.operation, &different).is_err());
    let mut bad = original;
    bad.checkpoint.push(' ');
    assert!(job.validate(&source.operation, &bad).is_err());
}

#[test]
fn reopened_job_carries_only_the_independent_pins() {
    let (source, input) = sample();
    let first = HoursJob::new(&source, &input, None).unwrap();
    let proof = proof(&source);
    let confirmed = first.validate(&source.operation, &proof).unwrap();
    let pin = first.manifest_pin().unwrap();
    let mut job = HoursJob::reopen(&source, pin, &confirmed).unwrap();
    assert_eq!(job.manifest_pin().unwrap(), pin);
    let wire = serde_json::to_value(&job).unwrap();
    assert_eq!(
        wire["inventory"],
        json!({"kind":"Stored","scope":input.scope_pin,"pin":pin})
    );
    assert!(HoursJob::reopen(&source, [0; 32], &confirmed).is_err());
    job.prior = None;
    assert!(job.kind(&source.operation).is_err());
    let mut other = first;
    other.prior = Some(proof);
    assert!(other.kind(&source.operation).is_err());
}

#[test]
fn no_launch_for_incomplete_or_unbound_inventory() {
    for case in 0..14 {
        let (mut source, mut input) = sample();
        match case {
            0 => source.status = Uuid::new_v4(),
            1 => source.volume = Uuid::nil(),
            2 => source.exposure.sha256 = [0; 32],
            3 => input.organizations.clear(),
            4 => input.archive_digests.clear(),
            5 => input.request.from_hour -= chrono::Duration::hours(1),
            6 => input.request.activation_id = Uuid::new_v4(),
            7 => input.archive_through = input.archive_through.succ_opt().unwrap(),
            8 => input.scope_pin[0] ^= 1,
            9 => input.required_cut = None,
            10 => input.sealed_usage.push(json!({"unexpected":"value"})),
            11 => input.organizations.extend((1..=1400).map(Uuid::from_u128)),
            12 => input
                .archive_digests
                .values_mut()
                .for_each(|d| *d = [0; 32]),
            _ => {
                if let WindowConsistency::NotApplicable(ref mut state) = input.window {
                    state.source_identity_matches = false;
                }
            }
        }
        assert!(HoursJob::new(&source, &input, None).is_err(), "case {case}");
    }
}
