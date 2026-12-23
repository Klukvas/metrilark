//! The journal role in this test connects only to its own loopback
//! listener. Stop forwarding its two live connections after A's pin is
//! durable, before its acknowledgement can reach the operator.
use super::*;
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{Duration, sleep, timeout},
};

const READY: &str = "choice-reserved";
const RELEASE: &str = "choice-disconnected";

async fn wait(path: &str) {
    timeout(Duration::from_secs(12), async {
        while !fs::exists(path).unwrap() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("journal loss barrier");
}

pub(super) async fn after_reserve() {
    fs::File::create_new(READY).unwrap();
    wait(RELEASE).await;
}

pub(super) async fn check(
    peers: &SshNodes,
    a: &Node,
    b: &Node,
    selected: &PlannedLedger,
    pool: &PgPool,
) {
    let target = env::var("METRILARK_TEST_STEP9_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let disconnect = async move {
        let mut connections = JoinSet::new();
        // One session takes the leader lock and detaches from the pool.
        // Its replacement holds the transaction. No reconnect is possible.
        for _ in 0..2 {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server = TcpStream::connect((Ipv4Addr::LOCALHOST, target))
                .await
                .unwrap();
            connections.spawn(async move { copy_bidirectional(&mut client, &mut server).await });
        }
        drop(listener);
        wait(READY).await;
        assert!(connections.try_join_next().is_none());
        connections.shutdown().await;
        fs::File::create_new(RELEASE).unwrap();
    };
    let op = id(706);
    let save = async {
        let journal = crate::archive_run::journal_at(port).await;
        let result = Box::pin(retain_remote(peers, op, selected, &journal)).await;
        journal.close().await;
        assert!(result.is_err());
    };
    timeout(Duration::from_secs(22), async {
        tokio::join!(disconnect, save);
    })
    .await
    .unwrap();
    let snapshot = || {
        [a, b]
            .into_iter()
            .flat_map(|node| {
                ["ledger-choice-pins", "ledger-choices"].map(|space| {
                    let path = node.state_dir.join(space).join(op.to_string());
                    path.try_exists().unwrap().then(|| fs::read(path).unwrap())
                })
            })
            .collect::<Vec<_>>()
    };
    let files = snapshot();
    assert_eq!(files[0].as_ref().unwrap().len(), 32);
    assert!(files[1..].iter().all(Option::is_none));
    assert!(
        Box::pin(retain_remote(peers, op, selected, pool))
            .await
            .is_err()
    );
    assert_eq!(snapshot(), files);
}
