//! Linux-only scenario. A different UID can reach the fixed fixture
//! endpoints through a local socket, but cannot open the supervisor's files.
//! The adapter carries bytes and the peer exit status, never a shell command.
use super::*;
use metrilark_ops::fencing::node::NodeStep;
use std::{
    io,
    os::unix::{
        fs::{PermissionsExt, chown},
        net::UnixStream,
    },
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};

pub(super) const UID: u32 = 23459;
pub(super) const SOCKET: &str = "node.sock";
pub(super) const SESSION_CALLS: &str = "hourly-session-calls";
const STEPS: [NodeStep; 6] = [
    NodeStep::RecoveryChoice(Slot::A),
    NodeStep::RecoveryChoice(Slot::B),
    NodeStep::RecoverySession(Slot::A),
    NodeStep::RecoveryQuiet(Slot::A),
    NodeStep::RecoveryQuiet(Slot::B),
    NodeStep::RecoveryProbe(Slot::A),
];

pub(super) struct Reader {
    pub home: Temp,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Reader {
    pub fn new(root: &Path) -> Self {
        assert_eq!(std::env::consts::OS, "linux");
        assert_eq!(rustix::process::geteuid().as_raw(), 0);
        assert_eq!(env::current_dir().unwrap(), root);
        let path = env::temp_dir().join(format!("reader-{}", Uuid::new_v4()));
        Self::install(root, path, UID)
    }

    pub(super) fn operator(root: &Path) -> Self {
        assert_eq!(std::env::consts::OS, "linux");
        assert!(rustix::process::geteuid().is_root());
        assert!(
            env::var("METRILARK_TEST_ISOLATED_ARCHIVE").as_deref() == Ok("yes")
                || env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref() == Ok("yes")
                || retained::session::enabled()
        );
        let reader = Self::install(
            root,
            PathBuf::from("/usr/local/bin/restore-operator"),
            22006,
        );
        let path = reader.home.0.join("nodes.json");
        fs::write(
            &path,
            serde_json::to_vec(&json!({"operator":22006, "slot_a":id(1), "slot_b":id(2)})).unwrap(),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o444)).unwrap();
        reader
    }

    fn install(root: &Path, path: PathBuf, uid: u32) -> Self {
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let home = Temp(path);
        let dir = &home.0;
        fs::create_dir(dir.join("known_hosts")).unwrap();
        for name in [
            "operator-node-key".to_owned(),
            format!("known_hosts/slot_a-{}", id(1)),
            format!("known_hosts/slot_b-{}", id(2)),
        ] {
            let path = dir.join(&name);
            fs::copy(root.join(name), &path).unwrap();
            chown(path, Some(uid), Some(uid)).unwrap();
        }
        symlink(env::current_exe().unwrap(), dir.join("client")).unwrap();
        let script = r#"#!/bin/sh
test -z "$METRILARK_TEST_PREFLIGHT_PARENT" || exit 1
for last do :; done
exec /usr/bin/env -i METRILARK_TEST_STEP9_PROCESS=relay MOCK_COMMAND="$last" ./client --ignored --exact held::remote::process::step_nine_across_process_exits --nocapture 2>&1 >/dev/null
"#;
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o755)
            .open(dir.join("ssh"))
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let socket = dir.join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        chown(socket, Some(uid), Some(uid)).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.join("out"))
            .unwrap();
        chown(dir.join("out"), Some(uid), Some(uid)).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o711)).unwrap();
        let task = tokio::spawn(async move {
            let mut active = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.unwrap();
                        if stream.peer_cred().unwrap().uid() != uid {continue;}
                        active.spawn(tokio::time::timeout(Duration::from_secs(30), serve(stream)));
                    }
                    Some(done) = active.join_next(), if !active.is_empty() => {
                        // A refused or interrupted session can close the socket early,
                        // so an error is expected on fault paths: `serve` logs it, and
                        // only the timeout, which `serve` cannot see, is logged here.
                        if let Err(join) = &done {
                            // A panic in the relay (its asserts) would otherwise leave no line.
                            eprintln!("restore relay: session task failed, panic {}: {join}", join.is_panic());
                        }
                        if let Err(elapsed) = done.unwrap() {
                            eprintln!("restore relay: session timed out: {elapsed}");
                        }
                    }
                }
            }
        });
        Self { home, task }
    }
}

async fn serve(mut socket: tokio::net::UnixStream) -> io::Result<()> {
    let code = socket.read_u8().await?;
    let Some(step) = STEPS.get(usize::from(code)) else {
        return Ok(());
    };
    let result = relay(*step, socket).await;
    if let Err(error) = &result {
        eprintln!("restore relay: step {step:?} ended with error: {error:?}");
    }
    result
}

/// Newest bytes of the node child's stderr, kept for diagnostics only.
const STDERR_TAIL: usize = 4096;

/// The relayed command may be `metrilark-host --ssh`, whose stderr carries
/// JSON `{"event","code"}` lines, but a panic's default hook text could land
/// there too. Only lines that start with `{"event"` are shown; others are
/// counted and withheld.
fn describe_tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let (events, other): (Vec<&str>, Vec<&str>) = text
        .lines()
        .filter(|line| !line.is_empty())
        .partition(|line| line.starts_with("{\"event\""));
    format!(
        "{} [{} other lines withheld]",
        events.join(" | "),
        other.len()
    )
}

/// Reads the pipe to its end, so the child can never block on a full pipe.
fn drain_tail(mut stderr: tokio::process::ChildStderr) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut chunk = [0u8; 1024];
        while let Ok(n) = stderr.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > STDERR_TAIL {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        tail
    })
}

async fn relay(step: NodeStep, mut socket: tokio::net::UnixStream) -> io::Result<()> {
    let step = &step;
    if matches!(step, NodeStep::RecoveryProbe(_)) && fs::exists("plan-interrupt")? {
        fs::rename("plan-interrupt", "compare-interrupt")?;
    }
    // Delay the second fault until the worker has been dispatched, after
    // opening the archive and rebuilding the replay suffix.
    if matches!(step, NodeStep::RecoverySession(_)) {
        if fs::exists("worker-interrupt")? {
            fs::rename("worker-interrupt", "compare-interrupt")?;
        }
        if fs::exists(SESSION_CALLS)? {
            fs::OpenOptions::new()
                .append(true)
                .open(SESSION_CALLS)?
                .write_all(b"x")?;
        }
        // Only the completion guard follows the worker. Never arm this
        // fault on the reservation or on the check preceding dispatch.
        if fs::exists("collection-drop")? {
            fs::rename("collection-drop", "commit-drop")?;
        }
    }
    // Same condition the audit branch below tests, read once for diagnostics.
    let audit_phase = if matches!(step, NodeStep::RecoverySession(_)) {
        fs::read_to_string("audit-fault").ok()
    } else {
        None
    };
    let mut child = tokio::process::Command::new("./ssh")
        .arg(step.line(id(76)))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stderr_tail = drain_tail(child.stderr.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let (mut reader, mut writer) = socket.split();
    let inbound = async {
        tokio::io::copy(&mut reader, &mut input).await?;
        drop(input);
        Ok::<(), io::Error>(())
    };
    let outbound = async {
        if matches!(step, NodeStep::RecoverySession(_)) && fs::exists("audit-fault")? {
            // Forward a complete first read. Receiving the second frame
            // proves that the operator reached the pending write.
            assert!(retained::session::enabled());
            let phase = fs::read_to_string("audit-fault")?;
            let mut first = Vec::new();
            for last in [false, true] {
                let size = output.read_u32().await?;
                if !(1..=48 * 1024).contains(&size) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let mut packet = vec![0; size as usize + 4];
                packet[..4].copy_from_slice(&size.to_be_bytes());
                output.read_exact(&mut packet[4..]).await?;
                if !last {
                    // The owner must still hold the record between the two reads.
                    let lock = fs::File::open("/srv/journal/slot_a/host.lock")?;
                    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                    if matches!(phase.as_str(), "volume" | "registration") {
                        retained::commit::exchange(&phase).await;
                    }
                    first.clone_from(&packet);
                } else if phase == "second" {
                    continue;
                } else if phase == "replay" {
                    packet.clone_from(&first);
                }
                writer.write_u16(packet.len() as u16).await?;
                writer.write_all(&packet).await?;
                if !last && matches!(phase.as_str(), "volume" | "registration") {
                    let bytes = tokio::io::copy(&mut output, &mut tokio::io::sink()).await?;
                    assert!(!child.wait().await?.success() && bytes == 0);
                    retained::commit::exchange(&format!("{phase}-ok")).await;
                    fs::rename("audit-fault", "audit-interrupted")?;
                    writer.write_u16(0).await?;
                    return writer.write_u8(1).await;
                }
            }
            let mut trailer = Vec::new();
            output.take(4096).read_to_end(&mut trailer).await?;
            assert!(child.wait().await?.success() && !trailer.is_empty() && trailer.len() < 4096);
            fs::rename("audit-fault", "audit-interrupted")?;
            if matches!(phase.as_str(), "exit" | "replay") {
                writer.write_u16(trailer.len() as u16).await?;
                writer.write_all(&trailer).await?;
            }
            writer.write_u16(0).await?;
            return writer.write_u8(u8::from(phase == "exit")).await;
        }
        if matches!(step, NodeStep::RecoverySession(_)) && fs::exists("retained-drop")? {
            // Complete the registered command but withhold its reply and trailer.
            let n = tokio::io::copy(&mut output, &mut tokio::io::sink()).await?;
            if child.wait().await?.success() && n > 0 {
                fs::rename("retained-drop", "retained-dropped")?;
            }
            return Ok(());
        }
        if matches!(step, NodeStep::RecoverySession(_)) && fs::exists("verify-gate")? {
            assert!(retained::session::enabled());
            let mut answer = Vec::new();
            output.take(65536).read_to_end(&mut answer).await?;
            assert!(child.wait().await?.success() && (1..65536).contains(&answer.len()));
            fs::rename("verify-gate", "verify-ready")?;
            while fs::exists("verify-ready")? {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            for packet in answer.chunks(8192) {
                writer.write_u16(packet.len() as u16).await?;
                writer.write_all(packet).await?;
            }
            writer.write_u16(0).await?;
            return writer.write_u8(0).await;
        }
        let mut bytes = [0u8; 8192];
        loop {
            let n = output.read(&mut bytes).await?;
            if n == 0 {
                break;
            }
            writer.write_u16(n as u16).await?;
            writer.write_all(&bytes[..n]).await?;
        }
        let status = child.wait().await?;
        writer.write_u16(0).await?;
        writer.write_u8(u8::from(!status.success())).await
    };
    let relayed = tokio::try_join!(inbound, outbound);
    // A fault path whose marker was not renamed never reached its intended end.
    let marker_missing = audit_phase.is_some() && fs::exists("audit-fault").unwrap_or(false);
    // Close the peer's socket before any diagnostics, as before this logging
    // existed, so a fault path is not delayed by the stderr collection.
    drop(socket);
    if relayed.is_err() || marker_missing {
        // A cancelled relay can leave the child running; stop it so the pipe ends.
        let _ = child.start_kill();
        let tail = tokio::time::timeout(Duration::from_secs(2), stderr_tail).await;
        eprintln!(
            "restore relay: step {step:?} audit phase {audit_phase:?} marker missing {marker_missing} \
             child stderr tail: {}",
            match tail {
                Ok(Ok(bytes)) => describe_tail(&bytes),
                _ => "unavailable".to_owned(),
            }
        );
    }
    relayed.map(|_| ())
}

pub(super) fn client() {
    assert!(matches!(rustix::process::geteuid().as_raw(), UID | 22006));
    let command = env::var("MOCK_COMMAND").unwrap();
    let index = STEPS
        .iter()
        .position(|step| step.line(id(76)) == command)
        .unwrap();
    let mut stream = UnixStream::connect(SOCKET).unwrap();
    stream.write_all(&[index as u8]).unwrap();
    let mut request = stream.try_clone().unwrap();
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut request);
        let _ = request.shutdown(std::net::Shutdown::Write);
    });
    let mut out = io::stderr().lock();
    let mut bytes = [0; 8192];
    loop {
        let mut len = [0; 2];
        stream.read_exact(&mut len).unwrap();
        let n = usize::from(u16::from_be_bytes(len));
        if n == 0 {
            stream.read_exact(&mut bytes[..1]).unwrap();
            std::process::exit(i32::from(bytes[0]));
        }
        stream.read_exact(&mut bytes[..n]).unwrap();
        out.write_all(&bytes[..n]).unwrap();
    }
}
