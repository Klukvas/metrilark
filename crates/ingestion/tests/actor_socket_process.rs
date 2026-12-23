//! 4-08 S19a: the two actor binaries started the way their socket units start
//! them — `--config <slot path>`, the accepted connection as stdin and
//! stdout — on a socket pair. Offline: the readback runs stop at the peer or
//! the configuration, the seed sink session runs on a scratch root.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const READBACK: &str = env!("CARGO_BIN_EXE_metrilark-journal-readback");
const SLOT_A: &str = "/etc/metrilark/slot_a/journal-readback.conf";

fn own_uid() -> String {
    rustix::process::geteuid().as_raw().to_string()
}

/// Starts `program args` with one end of a socket pair as stdin and stdout.
fn start(program: &str, args: &[&str], env: &[(&str, &str)]) -> (std::process::Child, UnixStream) {
    let (mine, theirs) = UnixStream::pair().expect("pair");
    let stdout = theirs.try_clone().expect("clone");
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::from(OwnedFd::from(stdout)))
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    (command.spawn().expect("spawn"), mine)
}

/// One readback request over the connection: the header and the exit code.
async fn readback(env: &[(&str, &str)]) -> (String, i32, String) {
    let (child, mine) = start(READBACK, &["--config", SLOT_A], env);
    mine.set_nonblocking(true).expect("nonblocking");
    let mut stream = tokio::net::UnixStream::from_std(mine).expect("stream");
    stream
        .write_all(
            b"{\"operation_id\":\"00000000-0000-0000-0000-000000000007\",\"phase\":\"standby\"}\n",
        )
        .await
        .expect("request");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.expect("answer");
    let output = child.wait_with_output().expect("exit");
    (
        answer,
        output.status.code().expect("code"),
        String::from_utf8(output.stderr).expect("stderr"),
    )
}

#[tokio::test]
async fn the_readback_unit_refuses_a_peer_other_than_the_worker_uid() {
    let (answer, code, stderr) = readback(&[]).await;
    assert_eq!(answer, "{\"exit_code\":4,\"receipt_bytes\":0}\n");
    assert_eq!(code, 4);
    assert!(stderr.contains("\"code\":\"peer_uid\""), "{stderr}");
}

#[tokio::test]
async fn the_readback_unit_answers_the_exit_code_over_the_connection() {
    let uid = own_uid();
    let (answer, code, stderr) = readback(&[
        ("METRILARK__ENV", "test"),
        ("METRILARK_TEST_ACTOR_PEER_UID", &uid),
        (
            "METRILARK_TEST_READBACK_CONFIG",
            "/nonexistent/journal-readback.conf",
        ),
    ])
    .await;
    assert_eq!(answer, "{\"exit_code\":3,\"receipt_bytes\":0}\n");
    assert_eq!(code, 3);
    assert!(stderr.contains("\"code\":\"config_open\""), "{stderr}");
}

#[test]
fn a_peer_uid_override_is_refused_outside_a_test_environment() {
    let uid = own_uid();
    for env in [
        &[("METRILARK_TEST_ACTOR_PEER_UID", uid.as_str())][..],
        &[
            ("METRILARK__ENV", "production"),
            ("METRILARK_TEST_ACTOR_PEER_UID", uid.as_str()),
        ],
    ] {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let (answer, code, _) = runtime.block_on(readback(env));
        assert_eq!(
            (answer.as_str(), code),
            ("{\"exit_code\":4,\"receipt_bytes\":0}\n", 4)
        );
    }
}

#[test]
fn only_the_slot_config_paths_start_the_socket_mode() {
    for args in [
        &["--config", "/etc/metrilark/journal-readback.conf"][..],
        &["--config", "/tmp/journal-readback.conf"],
        &["--config", "/etc/metrilark/slot_a/seed-sink.conf"],
    ] {
        let (child, _mine) = start(READBACK, args, &[]);
        let output = child.wait_with_output().expect("exit");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    for program in [READBACK, env!("CARGO_BIN_EXE_metrilark-seed-sink")] {
        let output = Command::new(program)
            .args(["--config", "/etc/metrilark/slot_a/journal-readback.conf"])
            .env_clear()
            .stdin(Stdio::null())
            .output()
            .expect("run");
        assert_ne!(
            output.status.code(),
            Some(0),
            "{program}: stdin is not a socket"
        );
    }
}

const SEED_SINK: &str = env!("CARGO_BIN_EXE_metrilark-seed-sink");
const SINK_SLOT_B: &str = "/etc/metrilark/slot_b/seed-sink.conf";

/// A scratch store root and its config, as the slot's unit would read them.
struct SinkRoot(std::path::PathBuf);

impl SinkRoot {
    fn new(label: &str, producer_uid: u32) -> Self {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let directory =
            std::env::temp_dir().join(format!("mlk-sink-unit-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(directory.join("root"))
            .expect("root");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join("seed-sink.conf"))
            .expect("config");
        let text = format!(
            "root={}\nproducer_uid={producer_uid}\n",
            directory.join("root").display()
        );
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("config text");
        Self(directory)
    }

    /// One session with `worker` as the expected worker uid (`None`: the
    /// production one): the first line back and the exit code.
    async fn session(&self, hello: &str, worker: Option<u32>) -> (String, i32, String) {
        let config = self.0.join("seed-sink.conf");
        let config = config.to_str().expect("utf-8");
        let worker = worker.map(|uid| uid.to_string());
        let mut env = vec![
            ("METRILARK_TEST_SEED_SINK_CONFIG", config),
            ("METRILARK_TEST_SEED_SINK_SAME_UID", "1"),
        ];
        if let Some(uid) = worker.as_deref() {
            env.extend([
                ("METRILARK__ENV", "test"),
                ("METRILARK_TEST_ACTOR_PEER_UID", uid),
            ]);
        }
        let (child, mine) = start(SEED_SINK, &["--config", SINK_SLOT_B], &env);
        mine.set_nonblocking(true).expect("nonblocking");
        let mut stream = tokio::net::UnixStream::from_std(mine).expect("stream");
        // The actor may refuse before reading: a failed write is part of that answer.
        let _ = stream.write_all(hello.as_bytes()).await;
        let _ = stream.shutdown().await;
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        let output = child.wait_with_output().expect("exit");
        (
            answer,
            output.status.code().expect("code"),
            String::from_utf8(output.stderr).expect("stderr"),
        )
    }
}

impl Drop for SinkRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("seed sink unit test cleanup failed: {error:?}");
        }
    }
}

fn hello(operation: &str) -> String {
    format!(
        "{{\"frame\":\"hello\",\"operation_id\":\"{operation}\",\
         \"dataset_id\":\"00000000-0000-0000-0000-00000000000d\",\
         \"activation_id\":\"00000000-0000-0000-0000-00000000000a\"}}\n"
    )
}

#[tokio::test]
async fn the_seed_sink_unit_binds_the_peer_uid_and_an_exact_hello() {
    let uid = rustix::process::geteuid().as_raw();
    let own = SinkRoot::new("own", uid);
    let (answer, code, _) = own
        .session(&hello("00000000-0000-0000-0000-000000000007"), Some(uid))
        .await;
    assert_eq!((answer.as_str(), code), ("{\"frame\":\"ready\"}\n", 0));
    let (answer, code, _) = own
        .session(&hello("00000000-0000-0000-0000-000000000000"), Some(uid))
        .await;
    assert_eq!(
        (answer.as_str(), code),
        ("", 5),
        "a nil operation in the Hello"
    );
}

const REFUSED_PRODUCER: &str = "\"code\":\"producer_uid_not_worker\"";

/// Review F3: a slot config whose producer is not the worker is refused
/// before any session, whoever connects.
#[tokio::test]
async fn the_seed_sink_unit_refuses_a_producer_other_than_the_worker() {
    let uid = rustix::process::geteuid().as_raw();
    let foreign = SinkRoot::new("foreign", uid.wrapping_add(1));
    let (answer, code, stderr) = foreign
        .session(&hello("00000000-0000-0000-0000-000000000007"), Some(uid))
        .await;
    assert_eq!((answer.as_str(), code), ("", 3), "config names another uid");
    assert!(stderr.contains(REFUSED_PRODUCER), "{stderr}");
    // Without the test override the worker is 65532, not this uid.
    let own = SinkRoot::new("production-worker", uid);
    let (answer, code, stderr) = own
        .session(&hello("00000000-0000-0000-0000-000000000007"), None)
        .await;
    assert_eq!(
        (answer.as_str(), code),
        ("", 3),
        "config names a non-worker uid"
    );
    assert!(stderr.contains(REFUSED_PRODUCER), "{stderr}");
}

/// Review of S19b, item 6: the worker is the configured producer, but the
/// peer on the socket is another uid: refused before the Hello is answered.
#[tokio::test]
async fn the_seed_sink_unit_refuses_a_peer_that_is_not_the_producer() {
    let uid = rustix::process::geteuid().as_raw();
    let worker = uid.wrapping_add(1);
    let other = SinkRoot::new("peer", worker);
    let (answer, code, stderr) = other
        .session(&hello("00000000-0000-0000-0000-000000000007"), Some(worker))
        .await;
    assert_eq!((answer.as_str(), code), ("", 5), "{stderr}");
    assert!(
        !stderr.contains(REFUSED_PRODUCER),
        "past the config check: {stderr}"
    );
    assert!(stderr.contains("\"code\":\"seed_session\""), "{stderr}");
}

/// Review F5: a request reaching the unit of one slot with the other slot's
/// config is refused at the config, before the actor runs.
#[tokio::test]
async fn the_readback_unit_refuses_the_other_slots_config() {
    use std::os::unix::fs::OpenOptionsExt as _;
    let uid = own_uid();
    let directory = std::env::temp_dir().join(format!("mlk-readback-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("dir");
    let mut codes = Vec::new();
    for slot in ["slot_b", "slot_a"] {
        let path = directory.join(format!("{slot}.conf"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .expect("config");
        let text = format!(
            "pgdata=/nonexistent/pgdata\nnode_slot={slot}\n\
             node_incarnation=11111111-1111-4111-8111-111111111111\n\
             receipts_dir=/nonexistent/receipts\nsocket_dir=/nonexistent/run\ndatabase=journal\n"
        );
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("config text");
        let (answer, code, stderr) = readback(&[
            ("METRILARK__ENV", "test"),
            ("METRILARK_TEST_ACTOR_PEER_UID", &uid),
            (
                "METRILARK_TEST_READBACK_CONFIG",
                path.to_str().expect("utf-8"),
            ),
        ])
        .await;
        codes.push((
            slot,
            answer,
            code,
            stderr.contains("\"code\":\"config_slot\""),
        ));
    }
    let _ = std::fs::remove_dir_all(&directory);
    let (_, answer, code, slot_refused) = &codes[0];
    assert_eq!(
        (answer.as_str(), *code),
        ("{\"exit_code\":3,\"receipt_bytes\":0}\n", 3)
    );
    assert!(slot_refused, "slot_b config on the slot_a unit");
    assert!(!codes[1].3, "the slot's own config passes the slot check");
}
