#![allow(clippy::unwrap_used)]
use super::*;
use chrono::Duration as Delta;

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}
fn issued() -> DateTime<Utc> {
    at("2026-12-19T00:59:58Z")
}
fn target() -> Target {
    Target {
        start_sha256: [42; 32],
        dataset: Uuid::new_v4(),
        activation: Uuid::new_v4(),
        epoch: 1,
        sealed_until: at("2026-12-18T23:00:00Z"),
    }
}
fn fixture() -> (Request, Reply) {
    let request = Request {
        version: VERSION,
        nonce: Uuid::new_v4(),
        target: target(),
    };
    let when = issued() + Delta::seconds(1);
    let reply = Reply {
        request: request.clone(),
        as_of: when,
        from: at("2026-12-04T00:00:00Z").date_naive(),
        through: at("2026-12-17T00:00:00Z").date_naive(),
    };
    (request, reply)
}

#[test]
fn same_source_and_seal_do_not_authorize_another_start_or_exchange() {
    let now = issued() + Delta::seconds(5);
    for case in 0..12 {
        let (original, mut reply) = fixture();
        match case {
            0 => reply.request.version += 1,
            1 => reply.request.nonce = Uuid::new_v4(),
            2 => reply.request.target.start_sha256[7] ^= 1,
            3 => reply.request.target.dataset = Uuid::new_v4(),
            4 => reply.request.target.activation = Uuid::new_v4(),
            5 => reply.request.target.epoch += 1,
            6 => reply.request.target.sealed_until -= Delta::hours(1),
            7 => reply.from += Delta::days(1),
            8 => reply.through -= Delta::days(1),
            9 => reply.as_of = issued() - Delta::seconds(1),
            10 => reply.as_of = now + Delta::seconds(1),
            _ => reply.as_of = now, // crossed the settlement boundary
        }
        assert!(reply.confirm(&original, issued(), now).is_err(), "{case}");
    }
    let (original, reply) = fixture();
    let run = reply.confirm(&original, issued(), now).unwrap();
    assert_eq!(run.target(), &original.target);
    assert_eq!((run.through_day() - run.from_day()).num_days(), 13);
}

#[test]
fn invalid_sources_never_reach_the_writer() {
    for case in 0..10 {
        let (mut r, _) = fixture();
        match case {
            0 => r.target.start_sha256 = [0; 32],
            1 => r.nonce = Uuid::nil(),
            2 => r.target.activation = Uuid::nil(),
            3 => r.target.dataset = Uuid::nil(),
            4 => r.target.epoch = 0,
            5 => r.target.epoch = 8_388_608,
            6 => r.target.sealed_until = issued() + Delta::seconds(2),
            7 => r.target.sealed_until += Delta::microseconds(1),
            8 => r.target.sealed_until += Delta::minutes(1),
            _ => r.version = 0,
        }
        assert!(r.validate(issued()).is_err());
    }
}

async fn read_bytes(bytes: &[u8]) -> Result<Reply> {
    let (mut a, mut b) = UnixStream::pair().unwrap();
    a.write_all(bytes).await.unwrap();
    a.shutdown().await.unwrap();
    receive(&mut b).await
}

#[tokio::test]
async fn truncated_appended_or_noncanonical_replies_are_unusable() {
    let (_, reply) = fixture();
    let bytes = serde_json::to_vec(&reply).unwrap();
    assert!(read_bytes(&bytes).await.is_ok());
    for end in [0, 1, bytes.len() / 2, bytes.len() - 1] {
        assert!(read_bytes(&bytes[..end]).await.is_err());
    }
    for bad in [
        [bytes.as_slice(), b"\n"].concat(),
        [bytes.as_slice(), bytes.as_slice()].concat(),
        [b"{\"extra\":1,".as_slice(), &bytes[1..]].concat(),
        [b"{\"as_of\":null,".as_slice(), &bytes[1..]].concat(),
        vec![0; LIMIT + 1],
    ] {
        assert!(read_bytes(&bad).await.is_err());
    }
}

#[tokio::test]
async fn a_full_message_without_end_of_stream_never_completes() {
    let (mut a, mut b) = UnixStream::pair().unwrap();
    let (_, reply) = fixture();
    a.write_all(&serde_json::to_vec(&reply).unwrap())
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_millis(25), receive::<Reply>(&mut b))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_socket_from_the_publisher_itself_cannot_issue_a_completion() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let peer = Peer {
        uid: a.peer_cred().unwrap().uid(),
        pid: std::process::id(),
    };
    assert!(request(a, peer, target()).await.is_err());
    let mut bytes = Vec::new();
    b.read_to_end(&mut bytes).await.unwrap();
    assert!(bytes.is_empty());
}
