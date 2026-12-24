//! The socket protocol of the readback actor on a socket pair (4-08 S19a):
//! the peer check, the closed request, the exit code and receipt framing.
use super::*;
use crate::journal_readback::ActorPhase;
use uuid::Uuid;

fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn request() -> Request {
    Request {
        operation_id: Uuid::from_u128(7),
        phase: ActorPhase::Standby,
    }
}

/// Runs `serve` on one end with `peer_uid` and `call` on the other.
async fn round_trip(peer_uid: u32, sent: Option<&[u8]>) -> (Result<i32, Refusal>, Vec<u8>) {
    let (server, client) = UnixStream::pair().expect("socket pair");
    let served = tokio::spawn(serve(server, NodeSlot::A, own_uid(), Ok(peer_uid)));
    let (mut reader, mut writer) = client.into_split();
    if let Some(bytes) = sent {
        writer.write_all(bytes).await.expect("request");
    }
    writer.shutdown().await.expect("half close");
    let mut answer = Vec::new();
    reader.read_to_end(&mut answer).await.expect("answer");
    (served.await.expect("served"), answer)
}

fn header(answer: &[u8]) -> Header {
    let end = answer.iter().position(|byte| *byte == b'\n').expect("line");
    serde_json::from_slice(&answer[..end]).expect("header")
}

#[tokio::test]
async fn a_peer_other_than_the_worker_uid_gets_identity_before_its_request_is_read() {
    let line = request_line(request());
    let (served, answer) = round_trip(own_uid() + 1, Some(&line)).await;
    assert_eq!(served.map_err(|refusal| refusal.code), Err("peer_uid"));
    assert_eq!(
        header(&answer),
        Header {
            exit_code: Exit::Identity as i32,
            receipt_bytes: 0
        }
    );
}

/// The worker's own client against a refusing actor: the refusal arrives as
/// an answer with a clean end, never as a reset of the unread request
/// (Linux resets a stream closed with unread input).
#[tokio::test]
async fn the_client_reads_the_identity_refusal_of_a_serve_that_refuses_it() {
    let (server, client) = UnixStream::pair().expect("socket pair");
    let served = tokio::spawn(serve(server, NodeSlot::A, own_uid(), Ok(own_uid() + 1)));
    assert_eq!(
        call(client, request()).await,
        Ok((Exit::Identity as i32, vec![]))
    );
    assert_eq!(
        served
            .await
            .expect("served")
            .map_err(|refusal| refusal.code),
        Err("peer_uid")
    );
}

#[tokio::test]
async fn only_the_closed_request_line_is_accepted() {
    for sent in [
        &b"standby\n"[..],
        b"{\"operation_id\":\"00000000-0000-0000-0000-000000000007\",\"phase\":\"standby\",\"path\":\"/tmp\"}\n",
        b"{\"operation_id\":\"00000000-0000-0000-0000-000000000007\",\"phase\":\"drop\"}\n",
        b"{\"operation_id\":\"00000000-0000-0000-0000-000000000007\",\"phase\":\"standby\"}",
        &[b'x'; MAX_REQUEST_BYTES + 8],
    ] {
        let (served, answer) = round_trip(own_uid(), Some(sent)).await;
        assert_eq!(served.map_err(|refusal| refusal.code), Err("usage"));
        assert_eq!(header(&answer).exit_code, Exit::Usage as i32);
    }
}

/// A well-formed request from the worker reaches the slot configuration;
/// none exists here, so the answer is the config exit code.
#[tokio::test]
async fn a_valid_request_reaches_the_slot_configuration() {
    let line = request_line(request());
    let (served, answer) = round_trip(own_uid(), Some(&line)).await;
    assert_eq!(
        served.map(|_| ()).map_err(|refusal| refusal.exit),
        Err(Exit::Config)
    );
    assert_eq!(
        header(&answer),
        Header {
            exit_code: Exit::Config as i32,
            receipt_bytes: 0
        }
    );
}

#[test]
fn the_request_line_round_trips() {
    let line = request_line(request());
    assert_eq!(line.last(), Some(&b'\n'));
    assert_eq!(parse_request(&line[..line.len() - 1]), Some(request()));
}

/// Answers `bytes` to one `call` and returns what the client made of it.
async fn client_reads(bytes: Vec<u8>) -> Result<(i32, Vec<u8>), &'static str> {
    let (server, client) = UnixStream::pair().expect("socket pair");
    let answered = tokio::spawn(async move {
        let (reader, mut writer) = server.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        read_line(&mut reader, MAX_REQUEST_BYTES)
            .await
            .expect("request");
        writer.write_all(&bytes).await.expect("answer");
        writer.shutdown().await.expect("close");
    });
    let read = call(client, request()).await;
    answered.await.expect("answered");
    read
}

#[tokio::test]
async fn the_client_takes_only_a_well_framed_answer() {
    assert_eq!(
        client_reads(b"{\"exit_code\":0,\"receipt_bytes\":3}\nabc".to_vec()).await,
        Ok((0, b"abc".to_vec()))
    );
    assert_eq!(
        client_reads(b"{\"exit_code\":6,\"receipt_bytes\":0}\n".to_vec()).await,
        Ok((6, Vec::new()))
    );
    for (bytes, code) in [
        (
            &b"{\"exit_code\":0,\"receipt_bytes\":3}\nab"[..],
            "actor_unavailable",
        ),
        (b"", "actor_unavailable"),
        (
            b"{\"exit_code\":0,\"receipt_bytes\":3}\nabcd",
            "actor_protocol",
        ),
        (
            b"{\"exit_code\":3,\"receipt_bytes\":3}\nabc",
            "actor_protocol",
        ),
        (
            b"{\"exit_code\":0,\"receipt_bytes\":99999999}\n",
            "actor_protocol",
        ),
        (b"{\"exit_code\":0}\n", "actor_protocol"),
    ] {
        assert_eq!(client_reads(bytes.to_vec()).await, Err(code), "{bytes:?}");
    }
}
