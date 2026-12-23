#![allow(clippy::unwrap_used)]
use super::*;
use crate::restore::services::Phase;
use metrilark_ingestion::budget_sampler::seed::{Origin, Position, Scope};
use metrilark_ingestion::journal_readback::derived_uuid;
mod counters;
mod physical;
mod protocol;

fn case() -> Check {
    let target = Origin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
        epoch: 1,
    };
    let operation_id = Uuid::new_v4();
    let cut = Cursor {
        origin: target,
        position: Some(Position {
            txid: 202,
            seq: 202,
        }),
    };
    let checkpoint =
        serde_json::to_string(&(operation_id, cut, None::<Uuid>, None::<Uuid>)).unwrap();
    let status = derived_uuid("metrilark-live-window-v1", &[&checkpoint]);
    Check {
        version: 1,
        nonce: Uuid::new_v4(),
        cut,
        status,
        checkpoint,
        binding: Binding {
            version: 1,
            kind: ArtifactKind::SeedSource,
            operation_id,
            target,
            scope: Scope {
                organization: OrganizationScope::All,
                from_hour: "2026-01-01T12:00:00Z".parse().unwrap(),
                to_hour: "2026-01-01T13:00:00Z".parse().unwrap(),
            },
        },
    }
}

#[test]
fn confirmation_only_for_the_original_live_checkpoint() {
    let c = case();
    let check = |v, phase| Challenge::ConfirmWindow { check: Box::new(v) }.check(&c.binding, phase);
    assert!(check(c.clone(), Phase::Confirm).is_ok());
    for phase in [Phase::Source, Phase::Verify, Phase::Gap] {
        assert!(check(c.clone(), phase).is_err());
    }
    for i in 0..10 {
        let mut v = c.clone();
        match i {
            0 => v.version = 0,
            1 => v.nonce = Uuid::nil(),
            2 => v.status = Uuid::new_v4(),
            3 => v.cut.position = None,
            4 => v.cut.position.as_mut().unwrap().seq += 1,
            5 => v.checkpoint.push(' '),
            6 => v.binding.target.epoch = 2,
            7 => v.binding.scope.to_hour += chrono::Duration::hours(1),
            8 => v.binding.operation_id = Uuid::new_v4(),
            _ => v.binding.kind = ArtifactKind::SeedVerification,
        }
        assert!(check(v, Phase::Confirm).is_err());
    }
}

#[tokio::test]
async fn acknowledgement_is_single_use_bound_to_the_actual_query_and_eof() {
    for i in 0..8 {
        let c = case();
        let mut ack = c.answer();
        match i {
            1 => ack.nonce = Uuid::new_v4(),
            2 => ack.status = Uuid::new_v4(),
            3 => ack.operation = Uuid::new_v4(),
            4 => ack.cut.position = None,
            5 => ack.version = 2,
            _ => {}
        }
        let (actor, mut sampler) = UnixStream::pair().unwrap();
        let send = async {
            frame::end(&mut sampler).await.unwrap();
            if i != 6 {
                frame::write(&mut sampler, &ack).await.unwrap();
            }
            if i == 7 {
                sampler.write_all(b"x").await.unwrap();
            }
            sampler.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(c.receive(actor), send);
        assert_eq!(result.is_ok(), i == 0);
    }
}
