#![allow(clippy::unwrap_used)]
use super::super::tests::{proof, sample};
use super::*;
use crate::backup::{manifest::Store, plan::PlanPoint};
use crate::host::recovery::wire::Job;

fn check() -> Box<Check> {
    let at = Utc::now();
    let day = at.date_naive().pred_opt().unwrap();
    Box::new(Check {
        nonce: Uuid::new_v4(),
        verification: None,
        close_of: None,
        copy: LedgerPin {
            at,
            point: PlanPoint {
                store: Store::Ledger,
                backup_id: "range-1".into(),
                started_at: at,
                finished_at: at,
                expires_at: at + Store::Ledger.lifetime(),
            },
            manifest_sha256: [12; 32],
            from: day,
            through: day,
        },
    })
}

#[test]
fn comparison_replies_cannot_replace_a_pair_or_cross_operations() {
    let (source, input) = sample();
    let mut first = HoursJob::new(&source, &input, None).unwrap();
    let proof = proof(&source);
    let op = &source.operation;
    let prior = first.validate(op, &proof).unwrap();
    let mut verify = HoursJob::new(&source, &input, Some(&prior)).unwrap();
    let request = |job: &HoursJob| Job {
        slot: "slot_a".into(),
        sampler_uid: 22002,
        op: op.clone(),
        step: Step::Hours {
            job: Box::new(job.clone()),
        },
    };
    let ordinary = request(&verify);
    first.comparison = Some(check());
    assert!(request(&first).binding().is_err());
    verify.comparison = first.comparison.take();
    let compare = request(&verify);
    let ok = ResultPin::Hours {
        proof: Box::new(proof.clone()),
    };
    ordinary.validate(&ok).unwrap();
    assert!(compare.validate(&ok).is_err());
    let response = |days, checked| ResultPin::Compared {
        proof: Box::new(proof.clone()),
        reply: Box::new(Reply {
            challenge: verify.challenge(op).unwrap(),
            summary: Summary::Passed {
                archive_days: days,
                sealed_rows: 1,
                analytics_checked: checked,
            },
        }),
    };
    let valid = response(1, 2);
    {
        use crate::host::recovery::{Plan, wire::Intent};
        let mut fresh = verify.clone();
        fresh.comparison.as_mut().unwrap().verification = Some(Uuid::new_v4());
        let job = request(&fresh);
        Plan::Verify.check(&job.binding().unwrap()).unwrap();
        assert_eq!(job.authorize(Intent::RecheckHours), Ok(Some(Plan::Verify)));
        assert!(job.authorize(Intent::ConfirmHours).is_err());
        assert!(job.authorize(Intent::CaptureHours).is_err());
        assert!(compare.authorize(Intent::RecheckHours).is_err());
        assert!(ordinary.authorize(Intent::RecheckHours).is_err());
        assert!(job.validate(&valid).is_err());
    }
    compare.validate(&valid).unwrap();
    assert!(ordinary.validate(&valid).is_err());
    assert!(compare.validate(&response(2, 2)).is_err());
    assert!(compare.validate(&response(1, 0)).is_err());
    for mode in 0..6 {
        let mut other = verify.clone();
        let c = other.comparison.as_mut().unwrap();
        match mode {
            0 => c.nonce = Uuid::new_v4(),
            1 => c.copy.manifest_sha256[0] ^= 1,
            2 => c.copy.point.backup_id = "range-2".into(),
            3 => c.verification = Some(Uuid::new_v4()),
            4 => c.verification = Some(Uuid::nil()),
            _ => c.nonce = Uuid::nil(),
        }
        assert!(request(&other).validate(&valid).is_err());
    }
}

#[test]
fn closing_read_is_bound_to_attempt_original_request_and_its_own_nonce() {
    let (source, input) = sample();
    let op = &source.operation;
    let proof = proof(&source);
    let prior = HoursJob::new(&source, &input, None)
        .unwrap()
        .validate(op, &proof)
        .unwrap();
    let mut job = HoursJob::new(&source, &input, Some(&prior)).unwrap();
    let request = |job: &HoursJob| Job {
        slot: "slot_a".into(),
        sampler_uid: 22002,
        op: op.clone(),
        step: Step::Hours {
            job: Box::new(job.clone()),
        },
    };
    let mut original = check();
    original.verification = Some(Uuid::new_v4());
    job.comparison = Some(original.clone());
    let first = request(&job);
    let opening = job.challenge(op).unwrap();
    original.close_of = Some(opening);
    original.nonce = Uuid::new_v4();
    job.comparison = Some(original.clone());
    let final_read = request(&job);
    let reply = |challenge| ResultPin::Rechecked {
        proof: Box::new(proof.clone()),
        challenge,
    };
    let valid = reply(job.challenge(op).unwrap());
    final_read.validate(&valid).unwrap();
    assert!(first.validate(&valid).is_err());
    assert!(final_read.validate(&reply(opening)).is_err());
    assert!(
        final_read
            .validate(&ResultPin::Hours {
                proof: Box::new(proof.clone())
            })
            .is_err()
    );
    assert!(
        final_read
            .validate(&ResultPin::Compared {
                proof: Box::new(proof.clone()),
                reply: Box::new(Reply {
                    challenge: job.challenge(op).unwrap(),
                    summary: Summary::Rejected
                }),
            })
            .is_err()
    );
    for mode in 0..5 {
        let mut changed = original.clone();
        match mode {
            0 => changed.close_of = Some([0; 32]),
            1 => changed.verification = None,
            2 => changed.nonce = Uuid::new_v4(),
            3 => changed.verification = Some(Uuid::new_v4()),
            _ => changed.close_of = Some([99; 32]),
        }
        job.comparison = Some(changed);
        let other = request(&job);
        assert_eq!(other.binding().is_err(), mode < 2);
        assert!(other.validate(&valid).is_err());
    }
}

#[tokio::test]
async fn incomplete_or_extended_comparison_frame_is_not_a_reply() {
    let reply = Reply {
        challenge: [7; 32],
        summary: Summary::AnalyticsMismatch,
    };
    let mut bytes = Vec::new();
    wire::write(&mut bytes, &reply).await.unwrap();
    for cut in 0..bytes.len() {
        assert!(wire::read::<Reply>(&mut &bytes[..cut]).await.is_err());
    }
    bytes.push(0);
    let mut input = bytes.as_slice();
    let _: Reply = wire::read(&mut input).await.unwrap();
    assert!(wire::end(&mut input).await.is_err());
}

#[test]
fn no_comparable_hours_cannot_attest_live_analytics() {
    let details = |checked: serde_json::Value| {
        Outcome::Passed(serde_json::json!({
            "archive_days": 1, "sealed_rows": 0, "analytics_mismatches": 0,
            "analytics_checked": checked,
        }))
    };
    assert!(matches!(
        summarize(details(0.into())),
        Ok(Summary::NoComparableHours)
    ));
    assert!(matches!(
        summarize(details(1.into())),
        Ok(Summary::Passed {
            analytics_checked: 1,
            ..
        })
    ));
    assert!(summarize(details(serde_json::Value::Null)).is_err());
}
