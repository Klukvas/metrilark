//! Test two independent pinned node sessions before replacing the CP.
//! Every failure is injected in a disposable peer after its durable write.
use super::*;
use metrilark_ops::{
    backup::ledger::PlannedLedger,
    fencing::node_step::NodeStep,
    host::cut_store::selection::wire::{retain_remote, serve_test_node},
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncReadExt, AsyncWrite};

#[path = "archive_disconnect.rs"]
mod disconnect;

struct Channel {
    pause: Option<Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
    out: tokio::io::Stderr,
    pause_after: usize,
    flushed: usize,
    stop: Option<usize>,
}
impl AsyncWrite for Channel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.flushed == self.pause_after
            && let Some(pause) = self.pause.as_mut()
        {
            std::task::ready!(pause.as_mut().poll(cx));
            self.pause = None;
        }
        if self.stop == Some(self.flushed) {
            if let Ok(fault) = fs::read("commit-drop") {
                fs::write("commit-hit", fault).unwrap();
            }
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.out).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.out).poll_flush(cx);
        if matches!(result, Poll::Ready(Ok(()))) {
            self.flushed += 1;
        }
        result
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.out).poll_shutdown(cx)
    }
}

pub(in super::super) async fn choice_peer() {
    assert!(env::vars_os().all(|(name, _)| name == MODE
        || name == "MOCK_COMMAND"
        || (cfg!(target_os = "macos") && name == "__CF_USER_TEXT_ENCODING")));
    let root = env::current_dir().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("step9-")
            .and_then(|s| Uuid::parse_str(s).ok())
            .is_some()
    );
    let command = env::var("MOCK_COMMAND").unwrap();
    let (NodeStep::RecoveryChoice(slot), operation) = NodeStep::parse(&command).unwrap() else {
        panic!("unexpected choice step")
    };
    let (node, installation) = match slot {
        Slot::A => (original_node(), id(1)),
        Slot::B => (original_standby(), id(2)),
    };
    node.own(slot).unwrap();
    // The worker inspects both hosts before taking their locks. Only
    // interrupt the guarded session, replaying the exact original bytes.
    let mut input = tokio::io::stdin();
    let mut prefix = Vec::new();
    let armed = if operation == id(76) && fs::exists("worker-guard").unwrap() {
        let n = input.read_u32().await.unwrap();
        assert!((1..=4096).contains(&n));
        prefix.extend_from_slice(&n.to_be_bytes());
        prefix.resize(4 + n as usize, 0);
        input.read_exact(&mut prefix[4..]).await.unwrap();
        let open: Value = serde_json::from_slice(&prefix[4..]).unwrap();
        open["mode"].get("Guard").is_some()
    } else {
        true
    };
    // Count complete reply frames. The pin and body are durable before
    // the next response. B has two additional empty-state checks.
    let stop = match (slot, operation.as_u128()) {
        (_, 76) if armed => super::commit::fault(slot),
        (Slot::A, 700) => Some(1),
        (Slot::A, 701) => Some(2),
        (Slot::A, 702) => Some(3),
        (Slot::B, 703) => Some(4),
        (Slot::B, 704) => Some(5),
        _ => None,
    };
    let mut channel = Channel {
        pause: if slot == Slot::A && operation == id(706) {
            Some(Box::pin(disconnect::after_reserve()))
        } else if slot == Slot::A
            && operation == id(76)
            && armed
            && fs::exists("guard-block").unwrap()
        {
            Some(Box::pin(super::commit::barrier()))
        } else {
            None
        },
        out: tokio::io::stderr(),
        pause_after: if armed
            && operation == id(76)
            && fs::read("guard-block")
                .as_deref()
                .is_ok_and(|v| v == b"committed")
        {
            4
        } else {
            2
        },
        flushed: 0,
        stop,
    };
    let result = Box::pin(serve_test_node(
        &node,
        installation,
        operation,
        &mut AsyncReadExt::chain(prefix.as_slice(), input),
        &mut channel,
    ))
    .await;
    if result.is_err() {
        std::process::exit(65);
    }
    if slot == Slot::B && operation == id(705) && channel.flushed > 4 {
        std::process::exit(75);
    }
}

// A detached leader connection can finish closing on the client before
// PostgreSQL has removed its session lock. Wait between independent fault
// injections, without retrying the operation whose effects we inspect.
async fn wait_for_previous_leader(pool: &PgPool) {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(2),async{
        loop {
            let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND classid=10601 AND objid=1 AND objsubid=2 AND granted)")
                .fetch_one(pool).await.unwrap();
            if !busy {return;}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("previous selection still holds the leader key");
}

pub(super) async fn save(
    peers: &SshNodes,
    a: &Node,
    b: &Node,
    operation: Uuid,
    selected: &PlannedLedger,
    pool: &PgPool,
) {
    let attempt = async |op| {
        wait_for_previous_leader(pool).await;
        Box::pin(retain_remote(peers, op, selected, pool)).await
    };
    // Refuse to start a second participant without its installation key.
    let key = peers.known_hosts(Slot::B);
    let held = key.with_extension("offline");
    fs::rename(&key, &held).unwrap();
    assert!(attempt(operation).await.is_err());
    fs::rename(held, key).unwrap();
    let held = b.store().lock().unwrap();
    assert!(attempt(operation).await.is_err());
    drop(held);
    for completed in 0..=5 {
        let op = id(700 + completed);
        let files = || {
            [a, b]
                .into_iter()
                .flat_map(|node| {
                    ["ledger-choice-pins", "ledger-choices"].map(|space| {
                        let path = node.state_dir.join(space).join(op.to_string());
                        path.try_exists().unwrap().then(|| {
                            let meta = fs::metadata(&path).unwrap();
                            (
                                meta.ino(),
                                meta.modified().unwrap(),
                                fs::read(path).unwrap(),
                            )
                        })
                    })
                })
                .collect::<Vec<_>>()
        };
        assert!(attempt(op).await.is_err(), "boundary {completed}");
        let snapshot = files();
        for (index, file) in snapshot.iter().enumerate() {
            assert_eq!(
                file.is_some(),
                (index as u128) < completed,
                "boundary {completed}"
            );
        }
        if completed != 0 {
            assert_eq!(
                attempt(op).await.is_ok(),
                completed >= 4,
                "retry {completed}"
            );
            assert_eq!(files(), snapshot);
        }
    }
    Box::pin(disconnect::check(peers, a, b, selected, pool)).await;
    let closed = crate::archive_run::journal().await;
    closed.close().await;
    assert!(
        Box::pin(retain_remote(peers, operation, selected, &closed))
            .await
            .is_err()
    );
    for node in [a, b] {
        for space in ["ledger-choice-pins", "ledger-choices"] {
            assert!(
                !node
                    .state_dir
                    .join(space)
                    .join(operation.to_string())
                    .try_exists()
                    .unwrap()
            );
        }
    }
    attempt(operation).await.unwrap();
}
