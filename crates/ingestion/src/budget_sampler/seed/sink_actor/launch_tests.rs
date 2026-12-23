#![allow(clippy::unwrap_used)]
use super::*;
use crate::budget_sampler::seed::{OrganizationScope, Origin, Scope};
use uuid::Uuid;

fn binding(kind: ArtifactKind) -> Binding {
    Binding {
        version: 1,
        kind,
        operation_id: Uuid::from_u128(1),
        target: Origin {
            dataset_id: Uuid::from_u128(2),
            activation_id: Uuid::from_u128(3),
            epoch: 1,
        },
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: "2026-01-01T10:00:00Z".parse().unwrap(),
            to_hour: "2026-01-01T11:00:00Z".parse().unwrap(),
        },
    }
}

#[test]
fn each_phase_binds_the_exact_service_set_and_artifact() {
    for phase in [Phase::Source, Phase::Confirm, Phase::Gap, Phase::Verify] {
        let pair = Pids::Pair {
            worker: 7,
            journal: 8,
        };
        assert_eq!(
            pair.validate(phase, 1, 2).is_ok(),
            matches!(phase, Phase::Source | Phase::Verify)
        );
        assert_eq!(
            Pids::Worker { worker: 7 }.validate(phase, 1, 2).is_ok(),
            phase == Phase::Gap
        );
        assert_eq!(
            Pids::Journal { journal: 8 }.validate(phase, 1, 2).is_ok(),
            phase == Phase::Confirm
        );
        for kind in [
            ArtifactKind::SeedSource,
            ArtifactKind::SeedInput,
            ArtifactKind::SeedGapActuals,
            ArtifactKind::SeedOverlap,
            ArtifactKind::SeedVerification,
        ] {
            assert_eq!(
                Request::new(&binding(kind), phase).is_ok(),
                kind == phase.kind()
            );
        }
        for invalid in [-1, 0, 1, 2, 7] {
            assert!(
                Pids::Pair {
                    worker: 7,
                    journal: invalid
                }
                .validate(phase, 1, 2)
                .is_err()
            );
            assert!(
                Pids::Pair {
                    worker: invalid,
                    journal: 7
                }
                .validate(phase, 1, 2)
                .is_err()
            );
        }
    }
}

#[tokio::test]
async fn control_requires_one_canonical_frame_and_eof() {
    let request = Request::new(&binding(ArtifactKind::SeedSource), Phase::Source).unwrap();
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    send(&mut writer, &request).await.unwrap();
    assert!(single::<Request>(&mut reader).await.unwrap() == request);
    let canonical = serde_json::to_string(&request).unwrap();
    let positional = serde_json::to_string(&(&request.binding, request.phase)).unwrap();
    for bad in [
        String::new(),
        format!("{canonical}\n{canonical}\n"),
        format!("{positional}\n"),
        format!(" {canonical}\n"),
        " ".repeat(FRAME + 1),
        canonical,
    ] {
        let (mut w, mut r) = UnixStream::pair().unwrap();
        w.write_all(bad.as_bytes()).await.unwrap();
        w.shutdown().await.unwrap();
        assert!(single::<Request>(&mut r).await.is_err());
    }
}

/// A connection the kernel credentials do not admit is dropped and the
/// listener keeps waiting for the expected peer, so a stray local process
/// cannot end the session by connecting first (item 6).
#[tokio::test]
async fn a_stray_connection_is_dropped_and_the_expected_peer_still_admitted() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let path = std::env::temp_dir().join(format!("ml-accept-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let mut stray = UnixStream::connect(&path).await.unwrap();
    let mut expected = UnixStream::connect(&path).await.unwrap();
    std::fs::remove_file(&path).unwrap();
    expected.write_all(b"e").await.unwrap();
    let own = rustix::process::getpid().as_raw_nonzero().get();
    let mut seen = 0;
    let mut admitted = timeout(
        HANDSHAKE,
        accept_from(&listener, |pid, _| {
            seen += 1;
            // The first peer stands in for a stranger.
            seen > 1 && pid == Some(own)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(seen, 2);
    assert_eq!(admitted.read_u8().await.unwrap(), b'e');
    let mut rest = Vec::new();
    stray.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty(), "the stray connection is closed");
}

/// The pid of a `ready <pid>` line. With `--nocapture --test-threads=1`
/// libtest has already printed `test <name> ... ` without a newline when the
/// test body writes, so the marker is found anywhere in the line, not only at
/// its start.
#[cfg(target_os = "linux")]
fn ready_pid(line: &str) -> Option<i32> {
    let (_, pid) = line.split_once("ready ")?;
    pid.trim().parse().ok()
}

/// Whether `pid` still runs. A killed child is a zombie until whoever
/// inherited it reaps it, and a container's init may never do so; the kernel
/// kill is what is checked, so a zombie counts as ended.
#[cfg(target_os = "linux")]
fn is_running(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        // The state follows the command name, which may itself hold ") ".
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z'))
    })
}

/// The kernel kills a child whose launcher dies after the child set its
/// parent-death signal (item 2). Linux only; it re-runs this test binary
/// as a launcher and as its child.
#[test]
#[cfg(target_os = "linux")]
fn a_child_dies_with_its_launcher() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::process::{Command, Stdio};
    const ROLE: &str = "METRILARK_TEST_PARENT_DEATH_ROLE";
    const NAME: &str =
        "budget_sampler::seed::sink_actor::launch::tests::a_child_dies_with_its_launcher";
    let again = |role: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
            .env(ROLE, role)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    };
    match std::env::var(ROLE).as_deref() {
        Ok("child") => {
            die_with_parent().unwrap();
            // The launcher's reader is a pipe, not a test harness: write the
            // line directly so the workspace's print lints stay on.
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "ready {}", std::process::id()).unwrap();
            stdout.flush().unwrap();
            drop(stdout);
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        Ok("launcher") => {
            let mut child = again("child").stdout(Stdio::piped()).spawn().unwrap();
            // Passes the line on only once the child has set its signal, so
            // the launcher never dies before that (a fixed sleep raced a
            // slow child start on a loaded runner).
            let pid = BufReader::new(child.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .find_map(|line| ready_pid(&line))
                .unwrap();
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "ready {pid}").unwrap();
            stdout.flush().unwrap();
            // Leaves without reaping: the kernel must end the child.
            std::mem::forget(child);
            std::process::exit(0);
        }
        _ => {}
    }
    let mut launcher = again("launcher").stdout(Stdio::piped()).spawn().unwrap();
    let child = BufReader::new(launcher.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| ready_pid(&line))
        .unwrap();
    launcher.wait().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while is_running(child) {
        assert!(
            std::time::Instant::now() < deadline,
            "the child outlived its launcher"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
