//! Split the privilege to spawn the two services from permission to publish.
//! The parent keeps the writer's PID reserved until the publisher has read
//! the reply. Its private socketpair carries no archive data or credentials.
use super::{
    CLOSED, Child, Completion, Duration, ManifestHistory, ManifestSink, ManifestWriteError, Peer,
    PgPool, RestoreReader, ScheduledLedger, StartManifest, Store, Target, UnixListener, bound,
    handoff, sha256, timeout, validate_start,
};
use metrilark_ingestion::actor_socket::WORKER_UID;
use rustix::process::{geteuid, getppid};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use uuid::Uuid;

#[path = "ledger_installation.rs"]
mod installation;
pub use installation::{ArchiveLogin, Installation, PUBLISHER_UID, Program};

const VERSION: &[u8; 4] = b"LAR1";
const WINDOW: Duration = Duration::from_secs(335);

fn parent(control: &UnixStream) -> Result<(), ManifestWriteError> {
    let peer = control.peer_cred().map_err(|_| CLOSED)?;
    let parent = getppid().ok_or(CLOSED)?.as_raw_nonzero().get();
    if !cfg!(target_os = "linux")
        || peer.uid() != 0
        || peer.pid() != Some(parent)
        || geteuid().as_raw() != PUBLISHER_UID
    {
        return Err(CLOSED);
    }
    Ok(())
}

async fn last(control: &mut UnixStream) -> Result<[u8; 16], ManifestWriteError> {
    let mut tag = [0; 16];
    control.read_exact(&mut tag).await.map_err(|_| CLOSED)?;
    if tag == [0; 16] || control.read(&mut [0]).await.map_err(|_| CLOSED)? != 0 {
        return Err(CLOSED);
    }
    Ok(tag)
}

async fn finish(control: &mut UnixStream, tag: [u8; 16]) -> Result<(), ManifestWriteError> {
    control.write_all(&tag).await.map_err(|_| CLOSED)?;
    control.shutdown().await.map_err(|_| CLOSED)
}

/// Root supervisor half. Use a fresh private socketpair created by this
/// process, and a direct, kill-on-drop child under the fixed writer account.
/// Never wait on the writer elsewhere or reuse the channel for another job.
/// Recheck the original registration before releasing a successful exit.
pub async fn oversee(
    mut control: UnixStream,
    writer: &mut Child,
    start: &StartManifest,
    installation: &Installation,
) -> Result<(), ManifestWriteError> {
    let work = async {
        if !cfg!(target_os = "linux")
            || !geteuid().is_root()
            || installation.check_job().is_err()
            || start.store != Store::Ledger
        {
            return Err(CLOSED);
        }
        validate_start(start)?;
        let pid = writer.id().ok_or(CLOSED)?;
        let digest = sha256(&serde_json::to_vec(start).map_err(|_| CLOSED)?);
        control.write_all(VERSION).await.map_err(|_| CLOSED)?;
        control.write_u32(pid).await.map_err(|_| CLOSED)?;
        control.write_all(&digest).await.map_err(|_| CLOSED)?;
        let challenge = last(&mut control).await?;
        if !writer.wait().await.map_err(|_| CLOSED)?.success() || installation.check_job().is_err()
        {
            return Err(CLOSED);
        }
        finish(&mut control, challenge).await
    };
    let result = timeout(WINDOW, work).await.unwrap_or(Err(CLOSED));
    if writer.id().is_some() {
        let _ = writer.kill().await;
    }
    result
}

async fn ticket(
    control: &mut UnixStream,
    start_sha256: [u8; 32],
) -> Result<Peer, ManifestWriteError> {
    let mut magic = [0; 4];
    control.read_exact(&mut magic).await.map_err(|_| CLOSED)?;
    let pid = control.read_u32().await.map_err(|_| CLOSED)?;
    let mut digest = [0; 32];
    control.read_exact(&mut digest).await.map_err(|_| CLOSED)?;
    if &magic != VERSION || pid == 0 || pid == std::process::id() || digest != start_sha256 {
        return Err(CLOSED);
    }
    Ok(Peer {
        uid: WORKER_UID,
        pid,
    })
}

async fn receive(
    control: &mut UnixStream,
    listener: UnixListener,
    target: Target,
) -> Result<Completion, ManifestWriteError> {
    let peer = ticket(control, target.start_sha256).await?;
    // EOF or an unsolicited confirmation cancels a pending connection
    // and an incomplete worker response, including a missing half-close.
    let mut unexpected = [0];
    let completion = tokio::select! {
        biased;
        _ = control.read(&mut unexpected) => return Err(CLOSED),
        result = async {
            let (socket, _) = listener.accept().await.map_err(|_| CLOSED)?;
            handoff::request(socket, peer, target).await.map_err(|_| CLOSED)
        } => result?,
    };
    let challenge = *Uuid::new_v4().as_bytes();
    finish(control, challenge).await?;
    if last(control).await? != challenge {
        return Err(CLOSED);
    }
    parent(control)?;
    Ok(completion)
}

/// Publisher half. Only a separate, unprivileged Linux process can use
/// this route. The writer must connect directly to the publisher's listener.
pub async fn collect(
    evidence: &(impl ManifestHistory + ManifestSink),
    restore: &RestoreReader,
    journal: &PgPool,
    start: &StartManifest,
    listener: UnixListener,
    mut control: UnixStream,
    installation: Installation,
) -> Result<ScheduledLedger, ManifestWriteError> {
    parent(&control)?;
    installation.check_job()?;
    installation.verify_process(Program::Publisher)?;
    let mut run = bound(evidence, restore, journal, start, async move |target| {
        receive(&mut control, listener, target).await
    })
    .await?;
    installation.check()?;
    run.installation = Some(installation);
    Ok(run)
}

#[cfg(test)]
#[path = "ledger_supervision_tests.rs"]
mod tests;
