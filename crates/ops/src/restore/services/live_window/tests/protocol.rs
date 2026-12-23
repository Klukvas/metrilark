//! Service handshake tests. Kernel process identity checks run separately.
use super::super::hours::Request;
use super::*;
use metrilark_ingestion::budget_sampler::seed::{Record, sink_actor::verification::Part};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::io::AsyncReadExt;

fn ticket(check: &Check) -> Binding {
    let mut binding = check.binding.clone();
    binding.kind = ArtifactKind::SeedVerification;
    binding
}

#[test]
fn hours_require_an_exact_verify_ticket_for_the_original_source() {
    let check = case();
    let binding = ticket(&check);
    for n in 0..10 {
        let mut b = binding.clone();
        let mut request = Request {
            check: check.clone(),
            digest: [7; 32],
        };
        match n {
            0 => (),
            1 => b.kind = ArtifactKind::SeedSource,
            2 => b.target.epoch += 1,
            3 => b.scope.from_hour -= chrono::Duration::hours(1),
            4 => b.operation_id = Uuid::new_v4(),
            5 => request.digest = [0; 32],
            6 => request.check.status = Uuid::new_v4(),
            7 => request.check.checkpoint.push(' '),
            8 => request.check.cut.position = None,
            _ => request.check.binding.kind = ArtifactKind::SeedVerification,
        }
        let message = Challenge::VerifyLive {
            request: Box::new(request),
        };
        assert_eq!(message.check(&b, Phase::Verify).is_ok(), n == 0);
        for phase in [Phase::Source, Phase::Confirm, Phase::Gap] {
            assert!(message.check(&b, phase).is_err());
        }
    }
}

#[tokio::test]
async fn stale_or_incomplete_readiness_never_releases_the_worker() {
    for n in 0..8 {
        let check = case();
        let binding = ticket(&check);
        let request = Request {
            check: check.clone(),
            digest: [7; 32],
        };
        let (mut journal, mut sampler) = UnixStream::pair().unwrap();
        let (mut worker, mut listener) = UnixStream::pair().unwrap();
        let responder = async {
            let Challenge::VerifyLive { request } =
                Challenge::read(&mut sampler, &binding, Phase::Verify)
                    .await
                    .unwrap()
            else {
                panic!("journal ticket")
            };
            frame::end(&mut sampler).await.unwrap();
            let mut ready = request.ready();
            match n {
                0 => (),
                1 => ready.answer.version += 1,
                2 => ready.answer.nonce = Uuid::new_v4(),
                3 => ready.answer.operation = Uuid::new_v4(),
                4 => ready.answer.status = Uuid::new_v4(),
                5 => ready.answer.cut.position = None,
                6 => ready.digest[17] ^= 1,
                _ => return sampler.shutdown().await.unwrap(),
            }
            frame::write(&mut sampler, &ready).await.unwrap();
        };
        let (result, ()) = tokio::join!(request.dispatch(&mut worker, &mut journal), responder);
        assert_eq!(result.is_ok(), n == 0);
        drop(worker);
        if n == 0 {
            let Challenge::Verify { cut } = Challenge::read(&mut listener, &binding, Phase::Verify)
                .await
                .unwrap()
            else {
                panic!("worker received private journal evidence")
            };
            assert_eq!(cut, check.cut);
        }
        frame::end(&mut listener).await.unwrap();
    }
}

#[tokio::test]
async fn a_wrong_login_or_trailing_bytes_are_refused_before_any_query() {
    for n in 0..3 {
        let check = case();
        let binding = ticket(&check);
        let request = Request {
            check,
            digest: [7; 32],
        };
        let options = PgConnectOptions::new_without_pgpass().username("budget_sampler");
        let (mut client, sampler) = UnixStream::pair().unwrap();
        let options = match n {
            0 => options.username("ledger_writer"),
            1 => options.options([("role", "ledger_writer")]),
            _ => {
                client.write_all(b"x").await.unwrap();
                options
            }
        };
        client.shutdown().await.unwrap();
        let pool = PgPoolOptions::new().connect_lazy_with(options);
        assert_eq!(
            request.answer(sampler, &pool, &binding).await,
            Err(Closed::Session)
        );
        frame::end(&mut client).await.unwrap();
    }
}

/// The real window test feeds these sockets with a fresh PostgreSQL session.
pub(super) async fn exchange(
    check: &Check,
    pool: &PgPool,
    digest: [u8; 32],
    accepted: bool,
    rows: usize,
) {
    let binding = ticket(check);
    let request = Request {
        check: check.clone(),
        digest,
    };
    let (mut actor, mut sampler) = UnixStream::pair().unwrap();
    let (mut worker, mut peer) = UnixStream::pair().unwrap();
    let dispatch = async {
        let result = request.dispatch(&mut worker, &mut actor).await;
        drop(worker);
        let mut bytes = vec![];
        actor.read_to_end(&mut bytes).await.unwrap();
        (result, bytes)
    };
    let answer = async {
        let Challenge::VerifyLive { request } =
            Challenge::read(&mut sampler, &binding, Phase::Verify).await?
        else {
            return Err(Closed::Session);
        };
        request.answer(sampler, pool, &binding).await
    };
    let ((result, bytes), server) = tokio::join!(dispatch, answer);
    assert_eq!(result.is_ok(), accepted, "actor {result:?}");
    assert_eq!(server.is_ok(), accepted, "sampler {server:?}");
    if accepted {
        let Challenge::Verify { cut } = Challenge::read(&mut peer, &binding, Phase::Verify)
            .await
            .unwrap()
        else {
            panic!("expected cut")
        };
        assert_eq!(cut, check.cut);
        let mut records = serde_json::Deserializer::from_slice(&bytes).into_iter::<Record>();
        let mut part = || match records.next().unwrap().unwrap() {
            Record::VerificationPart { part } => *part,
            _ => panic!("missing part"),
        };
        assert!(
            matches!(part(), Part::Journal { binding: b, cut: c, .. } if b == binding && c == cut)
        );
        assert!(matches!(part(), Part::Segment {sha256, ..} if sha256 == digest));
        for _ in 0..rows {
            assert!(matches!(part(), Part::Hourly { .. }));
        }
        assert!(
            matches!(records.next().unwrap().unwrap(), Record::VerificationSeal { rows: count, .. } if count == rows as u64 + 2)
        );
        assert!(records.next().is_none());
    } else {
        assert!(bytes.is_empty());
    }
    frame::end(&mut peer).await.unwrap();
}
