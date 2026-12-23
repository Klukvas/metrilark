//! Two independent reads of actor-private inputs around a pending audit
//! write. The operator receives only the ordinary seal and a digest.
use super::{
    Closed, DEADLINE, ExposureSnapshot, Operation, SeedStore, UnixStream, Uuid, frame,
    retained_pin, timeout,
};
use metrilark_metering::restore_capture::RecoverySeal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, net::UnixListener, process::Child};

fn address(parent: i32) -> String {
    format!("\0metrilark-retained-v1.{parent}")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    nonce: Uuid,
    final_read: bool,
    operation: Operation,
    pause: Uuid,
    journal: ExposureSnapshot,
}

impl Request {
    fn challenge(&self) -> Result<[u8; 32], Closed> {
        if self.version != 1 || self.nonce.is_nil() || self.pause.is_nil() {
            return Err(Closed::Provenance);
        }
        let mut hash = Sha256::new().chain_update(b"metrilark-retained-session-v1\0");
        serde_json::to_writer(&mut hash, self).map_err(|_| Closed::Envelope)?;
        Ok(hash.finalize().into())
    }

    fn answer(&self, store: &SeedStore) -> Result<Answer, Closed> {
        let challenge = self.challenge()?;
        let verified = retained_pin(store, &self.operation, &self.journal, self.pause)?;
        Ok(Answer {
            challenge,
            seal: verified.seal,
            pin: verified.pin,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    challenge: [u8; 32],
    seal: RecoverySeal,
    pin: [u8; 32],
}

/// Bind before launching the registered actor. The abstract name is
/// discoverable, so verify both kernel credentials on each end.
#[derive(Debug)]
pub struct RetainedListener(UnixListener);

impl RetainedListener {
    pub fn bind() -> Result<Self, Closed> {
        if !cfg!(target_os = "linux") || !rustix::process::geteuid().is_root() {
            return Err(Closed::Session);
        }
        let pid = rustix::process::getpid().as_raw_nonzero().get();
        UnixListener::bind(address(pid))
            .map(Self)
            .map_err(|_| Closed::Session)
    }

    /// The caller supplies its own foreground child and the registered
    /// account from local configuration. Neither comes from wire input.
    pub async fn accept(self, mut child: Child, uid: u32) -> Result<RetainedActor, Closed> {
        let result = timeout(DEADLINE, async {
            let pid = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .ok_or(Closed::Session)?;
            let (socket, _) = tokio::select! {
                accepted = self.0.accept()=>accepted.map_err(|_| Closed::Session)?,
                _ = child.wait()=>return Err(Closed::Session),
            };
            let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
            if matches!(uid, 0 | u32::MAX)
                || peer.uid() != uid
                || peer.pid() != Some(pid)
                || child.try_wait().map_err(|_| Closed::Session)?.is_some()
            {
                return Err(Closed::Session);
            }
            Ok(socket)
        })
        .await
        .unwrap_or(Err(Closed::Session));
        match result {
            Ok(socket) => Ok(RetainedActor { socket, child }),
            Err(err) => {
                let _ = child.kill().await;
                Err(err)
            }
        }
    }
}

/// A single connected process. A replacement child cannot finish an
/// interrupted exchange, even when it runs under the same account.
pub struct RetainedActor {
    socket: UnixStream,
    child: Child,
}

impl Drop for RetainedActor {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            let _ = self.child.start_kill();
        }
    }
}

impl RetainedActor {
    pub(crate) async fn close(&mut self) {
        if self.child.id().is_some() {
            let _ = self.socket.shutdown().await;
            if timeout(std::time::Duration::from_secs(1), self.child.wait())
                .await
                .is_err()
            {
                let _ = self.child.kill().await;
            }
        }
    }

    pub(crate) async fn read(
        &mut self,
        operation: &Operation,
        journal: &ExposureSnapshot,
        pause: Uuid,
        final_read: bool,
    ) -> Result<([u8; 32], RecoverySeal), Closed> {
        timeout(DEADLINE, async {
            let request = Request {
                version: 1,
                nonce: Uuid::new_v4(),
                operation: operation.clone(),
                journal: journal.clone(),
                pause,
                final_read,
            };
            let challenge = request.challenge()?;
            frame::write(&mut self.socket, &request).await?;
            if final_read {
                self.socket.shutdown().await.map_err(|_| Closed::Session)?;
            }
            let answer: Answer = frame::read(&mut self.socket).await?;
            if answer.challenge != challenge || answer.pin == [0; 32] {
                return Err(Closed::Conflict);
            }
            if final_read {
                frame::end(&mut self.socket).await?;
                if !self
                    .child
                    .wait()
                    .await
                    .map_err(|_| Closed::Session)?
                    .success()
                {
                    return Err(Closed::Session);
                }
            }
            Ok((answer.pin, answer.seal))
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

/// The child gets no database login. The operation must already have
/// its private source intent, paired receipts and original window.
pub struct RetainedReader<'a> {
    socket: UnixStream,
    store: &'a SeedStore,
    first: Request,
    answer: Answer,
}

impl<'a> RetainedReader<'a> {
    pub async fn begin(store: &'a SeedStore, operation: Uuid) -> Result<Self, Closed> {
        if !cfg!(target_os = "linux") || rustix::process::geteuid().is_root() || operation.is_nil()
        {
            return Err(Closed::Session);
        }
        timeout(DEADLINE, async {
            let parent = rustix::process::getppid()
                .ok_or(Closed::Session)?
                .as_raw_nonzero()
                .get();
            let mut socket = UnixStream::connect(address(parent))
                .await
                .map_err(|_| Closed::Session)?;
            let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
            if peer.uid() != 0 || peer.pid() != Some(parent) {
                return Err(Closed::Session);
            }
            let first: Request = frame::read(&mut socket).await?;
            if first.final_read || first.operation.operation_id != operation {
                return Err(Closed::Provenance);
            }
            let answer = first.answer(store)?;
            frame::write(&mut socket, &answer).await?;
            Ok(Self {
                socket,
                store,
                first,
                answer,
            })
        })
        .await
        .map_err(|_| Closed::Session)?
    }

    pub async fn finish(mut self) -> Result<(), Closed> {
        timeout(DEADLINE, async {
            let next: Request = frame::read(&mut self.socket).await?;
            frame::end(&mut self.socket).await?;
            if !next.final_read
                || next.nonce == self.first.nonce
                || next.operation != self.first.operation
                || next.pause != self.first.pause
                || next.journal != self.first.journal
            {
                return Err(Closed::Conflict);
            }
            let answer = next.answer(self.store)?;
            if answer.pin != self.answer.pin || answer.seal != self.answer.seal {
                return Err(Closed::Conflict);
            }
            frame::write(&mut self.socket, &answer).await?;
            self.socket.shutdown().await.map_err(|_| Closed::Session)
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

impl std::fmt::Debug for RetainedActor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedActor").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RetainedReader<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedReader").finish_non_exhaustive()
    }
}
