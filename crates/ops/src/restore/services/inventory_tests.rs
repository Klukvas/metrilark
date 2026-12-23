#![allow(clippy::unwrap_used)]
use super::*;
use crate::restore::services::Phase;
use metrilark_ingestion::budget_sampler::seed::{OrganizationScope, Origin, Position, Scope};

fn request() -> (Range, Binding) {
    let target = Origin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
        epoch: 1,
    };
    let date = NaiveDate::from_ymd_opt(2026, 1, 7).unwrap();
    let first = date.and_hms_opt(1, 0, 0).unwrap().and_utc();
    let binding = Binding {
        version: 1,
        kind: ArtifactKind::SeedVerification,
        operation_id: Uuid::new_v4(),
        target,
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: first,
            to_hour: first + chrono::Duration::hours(1),
        },
    };
    let range = Range {
        reservation: Uuid::new_v4(),
        cut: Cursor {
            origin: target,
            position: Some(Position { txid: 35, seq: 7 }),
        },
        from: date.pred_opt().unwrap(),
        through: date,
    };
    (range, binding)
}

#[test]
fn worker_requires_original_generation_exact_role_and_nonempty_interval() {
    for case in 0..10 {
        let (mut req, mut binding) = request();
        match case {
            0 => (),
            1 => req.reservation = Uuid::nil(),
            2 => req.cut.position = None,
            3 => req.cut.origin.activation_id = Uuid::new_v4(),
            4 => req.from = req.through.succ_opt().unwrap(),
            5 => req.through = NaiveDate::MAX,
            6 => binding.kind = ArtifactKind::SeedSource,
            7 => {
                binding.target.epoch = 2;
                req.cut.origin = binding.target;
            }
            8 => binding.target.dataset_id = Uuid::new_v4(),
            _ => binding.scope.organization = OrganizationScope::One(Uuid::new_v4()),
        }
        let msg = Challenge::Inventory { request: req };
        assert_eq!(
            msg.check(&binding, Phase::Verify).is_ok(),
            case == 0,
            "{case}"
        );
        for phase in [Phase::Source, Phase::Confirm, Phase::Gap] {
            assert!(msg.check(&binding, phase).is_err());
        }
    }
}

#[tokio::test]
async fn stale_or_unbound_worker_header_cannot_start_a_pair() {
    for case in 0..7 {
        let (range, binding) = request();
        let (mut actor, mut worker) = UnixStream::pair().unwrap();
        let reply = async {
            let Challenge::Inventory { request } =
                Challenge::read(&mut worker, &binding, Phase::Verify)
                    .await
                    .unwrap()
            else {
                panic!("missing order")
            };
            frame::end(&mut worker).await.unwrap();
            let mut answer = Supplement {
                range: request,
                snapshot: [87; 32],
                sealed: vec![],
                exclusions: vec![],
            };
            match case {
                0 => (),
                1 => answer.range.reservation = Uuid::new_v4(),
                2 => answer.range.cut.position.as_mut().unwrap().txid += 1,
                3 => answer.range.from = answer.range.through,
                4 => answer.range.through = answer.range.from,
                5 => answer.snapshot = [0; 32],
                _ => return worker.shutdown().await.unwrap(),
            }
            frame::write(&mut worker, &answer).await.unwrap();
        };
        let (got, ()) = tokio::join!(range.receive(&mut actor), reply);
        assert_eq!(got.is_ok(), case == 0, "{case}");
    }
}

#[test]
fn excluded_hours_preserve_scope_order_and_reason() {
    let (_, binding) = request();
    for reason in [
        ReconcileExclusion::DeletionRegistry,
        ReconcileExclusion::DataGap,
        ReconcileExclusion::LedgerGap,
        ReconcileExclusion::RestoreGapVersusClickhouse,
    ] {
        let value = ExclusionSpan {
            organization_id: Some(Uuid::new_v4()),
            project_id: None,
            from: binding.scope.from_hour,
            to: binding.scope.to_hour,
            reason,
        };
        let mut wire = serde_json::to_value(Span::from(&value)).unwrap();
        assert_eq!(
            ExclusionSpan::from(&serde_json::from_value::<Span>(wire.clone()).unwrap()),
            value
        );
        wire.as_object_mut().unwrap().remove("project");
        assert!(serde_json::from_value::<Span>(wire).is_err());
    }
}
