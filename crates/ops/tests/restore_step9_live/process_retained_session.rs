//! Exercise the registered source from an operator with no database access.
//! The disposable relay carries only the node session and its exit status.
use super::super::origin::preflight::{Loopback, stop_loopback};
use super::*;
use metrilark_ops::host::recovery::{registered_readers, retained_source};
use metrilark_ops::restore::journal::exposure::ExposureSnapshot;
use std::{path::Path, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Child};

#[path = "process_retained_cli.rs"]
pub(super) mod cli;

const DIR: &str = "/usr/local/bin/restore-operator";
const UID: u32 = 22006;
type Request = (Operation, ExposureSnapshot, Uuid, Option<[u8; 32]>);
type Response = Result<Option<[u8; 32]>, ()>;

pub(in super::super) fn enabled() -> bool {
    commit::installed()
        && env::var("PAIR_FIXTURE").as_deref() == Ok("linux-retained-v1")
        && env::var("PAIR_SSH").as_deref() == Ok("yes")
}

pub(super) struct Link {
    _reader: reader::Reader,
    ssh: Loopback<'static>,
    server: Child,
}

impl Link {
    pub(super) async fn open() -> Option<Self> {
        if !enabled() {
            return None;
        }
        let reader = reader::Reader::operator(&env::current_dir().unwrap());
        assert_eq!(reader.home.0, Path::new(DIR));
        let ssh = Loopback::install(Path::new(DIR)).unwrap();
        fs::write(reader::SESSION_CALLS, []).unwrap();
        let server = ssh.start().await;
        Some(Self {
            _reader: reader,
            ssh,
            server,
        })
    }

    pub(super) async fn close(self) {
        stop_loopback(self.server).await;
    }

    pub(super) async fn interrupt(
        self,
        op: &Operation,
        snapshot: &ExposureSnapshot,
        pause: Uuid,
        pin: Option<[u8; 32]>,
    ) -> Self {
        let Self {
            _reader,
            ssh,
            server,
        } = self;
        stop_loopback(server).await;
        assert!(remote(op, snapshot, pause, pin, false).await.is_err());
        let server = ssh.start().await;
        if pin.is_some() {
            fs::write("retained-drop", []).unwrap();
            assert!(remote(op, snapshot, pause, pin, true).await.is_err());
            assert!(fs::exists("retained-dropped").unwrap());
        }
        Self {
            _reader,
            ssh,
            server,
        }
    }
}

pub(super) async fn request(
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
    pin: Option<[u8; 32]>,
) -> Response {
    if enabled() {
        return remote(op, journal, pause, pin, true).await;
    }
    Box::pin(retained_source(
        Endpoint::Local(Slot::A),
        op,
        crate::id(77),
        journal.clone(),
        pause,
        pin,
    ))
    .await
    .map_err(|_| ())
}

/// Positive control for the expected refusals around it: a wrong volume is
/// refused as `Provenance` only after the node gate, the hold and the
/// registration have loaded. An unloadable registration answers `Session`
/// instead, so it can no longer satisfy an expected refusal by accident.
/// Nothing is spawned or reserved on this path.
pub(super) async fn registration_loads(op: &Operation, journal: &ExposureSnapshot, pause: Uuid) {
    assert_eq!(
        wrong_volume(op, journal, pause).await,
        Err(seed::Closed::Provenance)
    );
}

pub(super) async fn wrong_volume(
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
) -> Result<Option<[u8; 32]>, seed::Closed> {
    Box::pin(retained_source(
        Endpoint::Local(Slot::A),
        op,
        crate::id(78),
        journal.clone(),
        pause,
        None,
    ))
    .await
}

async fn remote(
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
    pin: Option<[u8; 32]>,
    dispatched: bool,
) -> Response {
    assert!(enabled());
    assert_eq!(op.operation_id, crate::id(76));
    let calls = || fs::metadata(reader::SESSION_CALLS).unwrap().len();
    let before = calls();
    let mut child = tokio::process::Command::new(env::current_exe().unwrap())
        .uid(UID)
        .gid(UID)
        .current_dir(DIR)
        .env_clear()
        .env("METRILARK__ENV", "test")
        .env("PATH", DIR)
        .env(MODE, "retained-session")
        .args(["--ignored", "--exact", TEST, "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let data = serde_json::to_vec(&(op, journal, pause, pin)).unwrap();
    child.stdin.take().unwrap().write_all(&data).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success());
    assert_eq!(calls(), before + u64::from(dispatched));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut replies = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("retained-answer="));
    let response: Response = serde_json::from_str(replies.next().unwrap()).unwrap();
    assert!(replies.next().is_none());
    response
}

pub(in super::super) async fn client() {
    assert_eq!(rustix::process::geteuid().as_raw(), UID);
    assert!(env::vars_os().all(|(k, _)| k == MODE || k == "PATH" || k == "METRILARK__ENV"));
    let nodes = registered_readers().unwrap();
    let (op, journal, pause, pin): Request =
        serde_json::from_reader(std::io::stdin().lock()).unwrap();
    let reply: Response = Box::pin(retained_source(
        Endpoint::Remote(&nodes, Slot::A),
        &op,
        crate::id(77),
        journal,
        pause,
        pin,
    ))
    .await
    .map_err(|_| ());
    writeln!(
        std::io::stdout().lock(),
        "\nretained-answer={}",
        serde_json::to_string(&reply).unwrap()
    )
    .unwrap();
}
