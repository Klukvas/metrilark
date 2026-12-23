//! The actor session in process over a socket pair: this test process is
//! the producer peer the actor authenticates (same UID, as in CI).
use super::client::ActorSink;
use super::config::{MIN_FREE_BYTES, SinkConfig, parse};
use super::server::{Expected, SESSION_LIMIT, SessionEnd, serve, serve_socket, socket_producer};
use super::store::SeedStore;
use crate::budget_sampler::seed::fixtures::RecordsStream;
use crate::budget_sampler::seed::{
    ArtifactKind, Binding, Closed, Cursor, OrganizationScope, Origin, ReadRequest, Record, Scope,
    SeedSink, SeedStream,
};
use chrono::{TimeZone as _, Utc};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::PathBuf;
use tokio::net::UnixStream;
use uuid::Uuid;

fn target() -> Origin {
    Origin {
        dataset_id: Uuid::from_u128(0xd1),
        activation_id: Uuid::from_u128(0xa2),
        epoch: 2,
    }
}

pub(super) fn binding(operation_id: Uuid, kind: ArtifactKind) -> Binding {
    Binding {
        version: 1,
        kind,
        operation_id,
        target: target(),
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            to_hour: Utc.with_ymd_and_hms(2026, 1, 1, 2, 0, 0).unwrap(),
        },
    }
}

fn cut() -> Cursor {
    Cursor {
        origin: target(),
        position: None,
    }
}

fn records(count: usize) -> RecordsStream {
    RecordsStream {
        records: (0..count).map(|_| Record::Cut { cursor: cut() }).collect(),
        cut: cut(),
    }
}

pub(super) struct Root(PathBuf);

impl Root {
    pub(super) fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("seed-sink-{name}-{}", std::process::id()));
        if path.exists() {
            std::fs::remove_dir_all(&path).unwrap();
        }
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
    pub(super) fn config(&self, min_free_bytes: u64) -> SinkConfig {
        SinkConfig {
            root: self.0.clone(),
            producer_uid: rustix::process::geteuid().as_raw(),
            min_free_bytes,
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("seed sink test root cleanup failed: {error:?}");
        }
    }
}

pub(super) fn expected(operation_id: Uuid) -> Expected {
    Expected {
        operation_id,
        dataset_id: target().dataset_id,
        activation_id: target().activation_id,
        producer_pid: std::process::id() as i32,
        producer_uid: rustix::process::geteuid().as_raw(),
    }
}

/// The actor session in a task and the producer end connected to it.
pub(super) async fn session(
    config: &SinkConfig,
    expected: Expected,
    hello: Uuid,
) -> (
    Result<ActorSink, Closed>,
    tokio::task::JoinHandle<Result<(), Closed>>,
) {
    let store = SeedStore::open(config, rustix::process::geteuid().as_raw()).unwrap();
    let (producer, actor) = UnixStream::pair().unwrap();
    let task = tokio::spawn(async move { serve(actor, expected, &store).await });
    (
        ActorSink::connect(producer, None, hello, target()).await,
        task,
    )
}

#[tokio::test]
async fn put_publishes_once_reads_back_and_accepts_only_the_exact_retry() {
    let root = Root::new("put");
    let operation = Uuid::new_v4();
    let (sink, task) = session(&root.config(MIN_FREE_BYTES), expected(operation), operation).await;
    let mut sink = sink.unwrap();
    let slot = binding(operation, ArtifactKind::SeedSource);
    let receipt = sink.put(&slot, &mut records(700)).await.unwrap();
    assert_eq!(receipt.envelope.row_count, 700);
    assert_eq!(
        sink.put(&slot, &mut records(700)).await,
        Ok(receipt.clone())
    );
    assert_eq!(
        sink.put(&slot, &mut records(699)).await,
        Err(Closed::Conflict)
    );
    let mut wider = slot.clone();
    wider.scope.to_hour = Utc.with_ymd_and_hms(2026, 1, 1, 3, 0, 0).unwrap();
    assert_eq!(
        sink.put(&wider, &mut records(700)).await,
        Err(Closed::Conflict)
    );
    let first = sink
        .readback(&ReadRequest::Slot(slot.clone()), 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (first.records.len(), first.next_offset, first.complete),
        (512, 512, false)
    );
    let rest = sink
        .readback(&ReadRequest::Receipt(receipt.clone()), 512)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (rest.records.len(), rest.next_offset, rest.complete),
        (188, 700, true)
    );
    let directory = root
        .0
        .join(target().dataset_id.to_string())
        .join(operation.to_string());
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "seed_source.body",
            "seed_source.receipt",
            "seed_source.reserve"
        ]
    );
    let mode = std::fs::metadata(directory.join("seed_source.body"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    sink.finish().await.unwrap();
    assert_eq!(task.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn other_operation_or_dataset_is_refused_and_absence_is_not_partial() {
    let root = Root::new("scope");
    let operation = Uuid::new_v4();
    let (sink, _task) = session(&root.config(MIN_FREE_BYTES), expected(operation), operation).await;
    let mut sink = sink.unwrap();
    let other = binding(Uuid::new_v4(), ArtifactKind::SeedSource);
    assert_eq!(
        sink.put(&other, &mut records(1)).await,
        Err(Closed::Provenance)
    );
    assert_eq!(
        sink.readback(&ReadRequest::Slot(other), 0).await,
        Err(Closed::Provenance)
    );
    let mine = binding(operation, ArtifactKind::SeedInput);
    assert_eq!(
        sink.readback(&ReadRequest::Slot(mine.clone()), 0).await,
        Ok(None)
    );
    let mut receipt = sink.put(&mine, &mut records(2)).await.unwrap();
    receipt.envelope.binding.target.dataset_id = Uuid::new_v4();
    assert_eq!(
        sink.readback(&ReadRequest::Receipt(receipt), 0).await,
        Err(Closed::Provenance)
    );
}

struct Failing;

impl SeedStream for Failing {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        Err(Closed::Database)
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(cut())
    }
}

#[tokio::test]
async fn an_interrupted_put_leaves_a_partial_slot_that_is_never_rewritten() {
    let root = Root::new("partial");
    let operation = Uuid::new_v4();
    let (sink, _task) = session(&root.config(MIN_FREE_BYTES), expected(operation), operation).await;
    let mut sink = sink.unwrap();
    let slot = binding(operation, ArtifactKind::SeedOverlap);
    assert_eq!(sink.put(&slot, &mut Failing).await, Err(Closed::Database));
    assert_eq!(sink.put(&slot, &mut records(1)).await, Err(Closed::Partial));
    assert_eq!(
        sink.readback(&ReadRequest::Slot(slot), 0).await,
        Err(Closed::Partial)
    );
}

#[tokio::test]
async fn no_free_space_refuses_before_the_reservation() {
    let root = Root::new("space");
    let operation = Uuid::new_v4();
    let (sink, _task) = session(&root.config(u64::MAX / 4), expected(operation), operation).await;
    let mut sink = sink.unwrap();
    let slot = binding(operation, ArtifactKind::SeedSource);
    assert_eq!(sink.put(&slot, &mut records(1)).await, Err(Closed::Cap));
    assert_eq!(sink.readback(&ReadRequest::Slot(slot), 0).await, Ok(None));
}

#[tokio::test]
async fn a_foreign_peer_or_operation_challenge_gets_no_session() {
    let root = Root::new("peer");
    let operation = Uuid::new_v4();
    let mut foreign = expected(operation);
    foreign.producer_pid += 1;
    let (sink, task) = session(&root.config(MIN_FREE_BYTES), foreign, operation).await;
    assert_eq!(sink.err(), Some(Closed::Session));
    assert_eq!(task.await.unwrap(), Err(Closed::Session));
    let mut other_uid = expected(operation);
    other_uid.producer_uid = other_uid.producer_uid.wrapping_add(1);
    let (sink, task) = session(&root.config(MIN_FREE_BYTES), other_uid, operation).await;
    assert_eq!(sink.err(), Some(Closed::Session));
    assert_eq!(task.await.unwrap(), Err(Closed::Session));
    let (sink, task) = session(
        &root.config(MIN_FREE_BYTES),
        expected(operation),
        Uuid::new_v4(),
    )
    .await;
    assert_eq!(sink.err(), Some(Closed::Session));
    assert_eq!(task.await.unwrap(), Err(Closed::Session));
}

/// 4-08 S19a: a socket-unit session binds the peer by uid only; the
/// `Hello` names the operation and every binding must match it.
#[tokio::test]
async fn a_socket_unit_session_binds_the_peer_uid_and_the_hello() {
    let root = Root::new("socket");
    let config = root.config(MIN_FREE_BYTES);
    let own_uid = rustix::process::geteuid().as_raw();
    let dir = std::env::temp_dir().join(format!("mlk-sink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("seed-sink-b.sock")).unwrap();
    let store = SeedStore::open(&config, own_uid).unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve_socket(stream, own_uid, &store, SESSION_LIMIT).await
    });
    let operation = Uuid::new_v4();
    let mut sink = ActorSink::connect_socket(
        &dir.to_string_lossy(),
        crate::journal_readback::NodeSlot::B,
        operation,
        target(),
    )
    .await
    .unwrap();
    let slot = binding(operation, ArtifactKind::SeedSource);
    assert_eq!(
        sink.put(&slot, &mut records(3))
            .await
            .unwrap()
            .envelope
            .row_count,
        3
    );
    let other = binding(Uuid::new_v4(), ArtifactKind::SeedSource);
    assert!(
        sink.put(&other, &mut records(3)).await.is_err(),
        "another operation"
    );
    drop(sink);
    let _ = task.await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    for (peer_uid, hello) in [(own_uid.wrapping_add(1), operation), (own_uid, Uuid::nil())] {
        let store = SeedStore::open(&config, own_uid).unwrap();
        let (producer, actor) = UnixStream::pair().unwrap();
        let task =
            tokio::spawn(async move { serve_socket(actor, peer_uid, &store, SESSION_LIMIT).await });
        let sink = ActorSink::connect(producer, None, hello, target()).await;
        assert_eq!(sink.err(), Some(Closed::Session));
        assert_eq!(
            task.await.unwrap(),
            Err(SessionEnd::Closed(Closed::Session))
        );
    }
}

/// Review F3: behind the socket unit the slot config must name the worker.
#[test]
fn a_socket_unit_accepts_only_the_worker_as_producer() {
    let config = |uid: u32| {
        parse(&format!(
            "root=/var/lib/metrilark/seed-artifacts\nproducer_uid={uid}\n"
        ))
        .unwrap()
    };
    assert_eq!(socket_producer(&config(65532), 65532), Ok(()));
    for other in [0, 1001, 65533] {
        assert_eq!(
            socket_producer(&config(other), 65532),
            Err("producer_uid_not_worker")
        );
    }
}

#[test]
fn the_config_is_closed_and_never_lowers_the_free_space_floor() {
    let ok =
        parse("# seed sink\nroot=/var/lib/metrilark/seed-artifacts\nproducer_uid=1001\n").unwrap();
    assert_eq!(ok.min_free_bytes, MIN_FREE_BYTES);
    for (text, code) in [
        (
            "root=/x\nproducer_uid=1\nmin_free_bytes=1024\n",
            "config_min_free_bytes",
        ),
        ("root=relative\nproducer_uid=1\n", "config_root"),
        ("root=/x/../y\nproducer_uid=1\n", "config_root"),
        ("root=/x\nproducer_uid=-1\n", "config_producer_uid"),
        ("root=/x\nroot=/y\nproducer_uid=1\n", "config_duplicate_key"),
        ("root=/x\nproducer_uid=1\npath=/tmp\n", "config_unknown_key"),
    ] {
        assert_eq!(parse(text).err().map(|error| error.0), Some(code), "{text}");
    }
}

/// One record, then silence: each pause stays under IDLE, the session does not.
struct Stalling(bool);

impl SeedStream for Stalling {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        if std::mem::replace(&mut self.0, true) {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        Ok(Some(Record::Cut { cursor: cut() }))
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(cut())
    }
}

/// 4-09 S18 follow-up: a socket session past its wall-clock bound ends
/// with its own refusal, before the unit's TimeoutStartSec, and leaves no
/// temporary body; the slot is left partial, as after an `Abort`.
#[tokio::test]
async fn a_socket_session_past_its_wall_clock_bound_ends_cleanly() {
    let root = Root::new("deadline");
    let config = root.config(MIN_FREE_BYTES);
    let own_uid = rustix::process::geteuid().as_raw();
    let limit = std::time::Duration::from_millis(300);
    let store = SeedStore::open(&config, own_uid).unwrap();
    let (producer, actor) = UnixStream::pair().unwrap();
    let task = tokio::spawn(async move { serve_socket(actor, own_uid, &store, limit).await });
    let operation = Uuid::new_v4();
    let mut sink = ActorSink::connect(producer, None, operation, target())
        .await
        .unwrap();
    let slot = binding(operation, ArtifactKind::SeedSource);
    let stalled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        sink.put(&slot, &mut Stalling(false)),
    )
    .await;
    assert!(stalled.is_err(), "the producer is still stalled");
    assert_eq!(task.await.unwrap(), Err(SessionEnd::Deadline));
    let leftovers: Vec<_> = walk(&root.0)
        .into_iter()
        .filter(|path| path.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(SESSION_LIMIT < std::time::Duration::from_secs(90 * 60));
}

/// S19c review item 8: the producer is told why the session ended.
#[tokio::test]
async fn a_producer_past_the_bound_receives_the_deadline_refusal() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let root = Root::new("deadline-frame");
    let config = root.config(MIN_FREE_BYTES);
    let own_uid = rustix::process::geteuid().as_raw();
    let store = SeedStore::open(&config, own_uid).unwrap();
    let (producer, actor) = UnixStream::pair().unwrap();
    let limit = std::time::Duration::from_millis(300);
    let task = tokio::spawn(async move { serve_socket(actor, own_uid, &store, limit).await });
    let (reader, mut writer) = producer.into_split();
    let hello = format!(
        "{{\"frame\":\"hello\",\"operation_id\":\"{}\",\"dataset_id\":\"{}\",\"activation_id\":\"{}\"}}\n",
        Uuid::new_v4(),
        target().dataset_id,
        target().activation_id
    );
    writer.write_all(hello.as_bytes()).await.unwrap();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    let ready = lines.next_line().await.unwrap().expect("ready");
    assert!(ready.contains("ready"), "{ready}");
    let refused = lines.next_line().await.unwrap().expect("refusal");
    assert!(refused.contains("seed_session_deadline"), "{refused}");
    assert_eq!(task.await.unwrap(), Err(SessionEnd::Deadline));
}

fn walk(directory: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// A second recovery actor on the same store refuses while the first one
/// holds it, even when the first one's launcher is gone (item 2).
#[test]
fn a_second_actor_refuses_a_store_another_actor_holds() {
    let root = Root::new("hold");
    let config = root.config(MIN_FREE_BYTES);
    let own_uid = rustix::process::geteuid().as_raw();
    let first = SeedStore::open(&config, own_uid).unwrap();
    let second = SeedStore::open(&config, own_uid).unwrap();
    let held = first.hold().unwrap();
    assert_eq!(second.hold().err(), Some(Closed::Conflict));
    drop(held);
    second.hold().unwrap();
}
