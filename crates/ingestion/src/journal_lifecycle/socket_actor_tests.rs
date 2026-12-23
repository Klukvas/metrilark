//! The deployed adapter against a fake socket unit (4-08 S19a): it picks the
//! slot's socket, passes the exit code and receipt through, and a missing
//! unit is a silent actor the lifecycle retries.
use super::*;
use crate::journal_lifecycle::node_actor::{ActiveSlot, NodeAwareActor, PeerWorker, SlotFuture};
use crate::journal_readback::socket::{MAX_REQUEST_BYTES, parse_request, read_line};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt as _;
use tokio::net::UnixListener;

fn socket_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mlk-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// One connection on `actor-<letter>.sock`: checks the request, answers.
fn fake_unit(
    dir: &std::path::Path,
    letter: &str,
    answer: &'static [u8],
) -> tokio::task::JoinHandle<Request> {
    let listener =
        UnixListener::bind(dir.join(format!("journal-readback-{letter}.sock"))).expect("bind");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (reader, mut writer) = stream.into_split();
        let line = read_line(tokio::io::BufReader::new(reader), MAX_REQUEST_BYTES)
            .await
            .expect("request line");
        writer.write_all(answer).await.expect("answer");
        writer.shutdown().await.expect("close");
        parse_request(&line).expect("closed request")
    })
}

struct Active(NodeSlot);

impl ActiveSlot for Active {
    fn active_slot(&self) -> SlotFuture<'_> {
        let slot = self.0;
        Box::pin(async move { Ok(slot) })
    }
}

#[tokio::test]
async fn the_node_aware_adapter_calls_the_socket_of_the_standby_slot() {
    let dir = socket_dir("standby");
    let unit = fake_unit(&dir, "b", b"{\"exit_code\":1,\"receipt_bytes\":2}\n{}");
    let actor = NodeAwareActor::new(
        vec![NodeSlot::B],
        Arc::new(Active(NodeSlot::A)),
        Arc::new(SocketActor::new(dir.to_string_lossy())),
        Arc::new(PeerWorker),
    );
    let operation_id = Uuid::from_u128(9);
    let output = actor
        .run(
            Node::Standby,
            operation_id,
            ActorPhase::Standby,
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(
        output,
        Ok(ActorOutput {
            exit_code: 1,
            stdout: b"{}".to_vec()
        })
    );
    assert_eq!(
        unit.await.expect("unit"),
        Request {
            operation_id,
            phase: ActorPhase::Standby
        }
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_missing_unit_is_unavailable_and_a_slot_blind_call_is_refused() {
    let dir = socket_dir("missing");
    let actor = SocketActor::new(dir.to_string_lossy());
    let op = Uuid::from_u128(3);
    let timeout = Duration::from_secs(5);
    assert_eq!(
        actor
            .run_slot(NodeSlot::A, Node::Primary, op, ActorPhase::Primary, timeout)
            .await,
        Err("actor_unavailable")
    );
    assert_eq!(
        actor
            .run(Node::Primary, op, ActorPhase::Primary, timeout)
            .await,
        Err("actor_slot_required")
    );
    let _ = std::fs::remove_dir_all(dir);
}
