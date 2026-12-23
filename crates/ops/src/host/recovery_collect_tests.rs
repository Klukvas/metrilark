#![allow(clippy::unwrap_used)]
use super::super::tests::{proof, sample};
use super::*;
use crate::host::recovery::wire::{Intent, Job};
use uuid::Uuid;

fn order() -> (HoursSource, Order) {
    let (source, input) = sample();
    (
        source,
        Order {
            reservation: Uuid::new_v4(),
            archive: input.archive_digests,
            organizations: input.organizations,
        },
    )
}

#[test]
fn actor_refuses_unbound_or_mixed_collection_orders() {
    for case in 0..10 {
        let (source, mut order) = order();
        let mut prior = None;
        let mut status = source.status;
        match case {
            0 => (),
            1 => order.reservation = Uuid::nil(),
            2 => order.organizations.clear(),
            3 => {
                order.organizations.insert(Uuid::nil());
            }
            4 => order.archive.clear(),
            5 => *order.archive.values_mut().next().unwrap() = [0; 32],
            6 => {
                let day = *order.archive.keys().next().unwrap();
                order
                    .archive
                    .insert(day + chrono::Duration::days(2), [5; 32]);
            }
            7 => prior = Some(proof(&source)),
            8 => status = Uuid::new_v4(),
            _ => status = Uuid::nil(),
        }
        let job = HoursJob {
            exposure: source.exposure,
            status,
            inventory: Input::Collect {
                order: Box::new(order),
            },
            prior,
            comparison: None,
        };
        let dispatch = Job {
            slot: "slot_a".into(),
            sampler_uid: 22002,
            op: source.operation,
            step: Step::Hours { job: Box::new(job) },
        };
        assert_eq!(dispatch.binding().is_ok(), case == 0, "{case}");
        if case == 0 {
            assert!(dispatch.authorize(Intent::CaptureHours).is_ok());
            assert!(dispatch.authorize(Intent::ConfirmHours).is_err());
            let request = serde_json::to_string(&dispatch).unwrap();
            for key in [
                "exclusions",
                "sealed_usage",
                "password",
                "scope_pin",
                "production_environments",
            ] {
                assert!(!request.contains(key));
            }
        }
    }
}

#[test]
fn actor_reply_is_bound_to_the_exact_order_and_cannot_answer_a_retry() {
    for case in 0..9 {
        let (source, order) = order();
        let mut job = HoursJob {
            exposure: source.exposure,
            status: source.status,
            inventory: Input::Collect {
                order: Box::new(order),
            },
            prior: None,
            comparison: None,
        };
        let proof = proof(&source);
        let op = &source.operation;
        let binding = job
            .collection_digest(op, source.scope, [7; 32], &proof)
            .unwrap();
        let mut answer = Collection {
            scope: source.scope,
            manifest: [7; 32],
            binding,
            proof,
        };
        let Input::Collect { order } = &mut job.inventory else {
            unreachable!()
        };
        match case {
            0 => (),
            1 => order.reservation = Uuid::new_v4(),
            2 => {
                order.organizations.insert(Uuid::new_v4());
            }
            3 => *order.archive.values_mut().next().unwrap() = [31; 32],
            4 => answer.scope[0] ^= 1,
            5 => answer.manifest[0] ^= 1,
            6 => answer.proof.pin.id = Uuid::new_v4(),
            7 => answer.binding[0] ^= 1,
            _ => job.exposure.id = Uuid::new_v4(),
        }
        assert_eq!(
            job.validate_collection(op, &answer).is_ok(),
            case == 0,
            "{case}"
        );
        assert!(job.validate(op, &answer.proof).is_err());
        if case == 0 {
            let complete = job.validate_collection(op, &answer).unwrap();
            let cold = HoursJob::reopen(&source, answer.manifest, &complete).unwrap();
            assert!(cold.validate_collection(op, &answer).is_err());
        }
    }
}
