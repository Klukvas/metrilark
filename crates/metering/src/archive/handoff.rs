//! One scheduled archive per connected local socket. The publisher knows
//! the original start object and the two cursors. The writer only receives
//! their binding and cannot choose a backup id, prefix or date range.
use super::{ArchiveRun, LedgerArchiveWriter, writer::scheduled_days};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::timeout,
};
use uuid::Uuid;

const LIMIT: usize = 2048;
const EXCHANGE: Duration = Duration::from_secs(300);
const VERSION: u8 = 1;

#[derive(Debug, thiserror::Error)]
#[error("ledger_archive_handoff_unconfirmed")]
pub struct Unconfirmed;
type Result<T> = std::result::Result<T, Unconfirmed>;

/// Supplied by the supervisor from the process it started. No peer
/// identities, filenames, login details or database URLs cross the wire.
#[derive(Clone, Copy, Debug)]
pub struct Peer {
    pub uid: u32,
    pub pid: u32,
}

impl Peer {
    fn check(self, socket: &UnixStream) -> Result<()> {
        let cred = socket.peer_cred().map_err(|_| Unconfirmed)?;
        if self.pid == 0
            || self.pid == std::process::id()
            || self.uid != cred.uid()
            || cred.pid().and_then(|p| u32::try_from(p).ok()) != Some(self.pid)
        {
            return Err(Unconfirmed);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub start_sha256: [u8; 32],
    pub dataset: Uuid,
    pub activation: Uuid,
    pub epoch: i32,
    pub sealed_until: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    nonce: Uuid,
    target: Target,
}

impl Request {
    fn validate(&self, now: DateTime<Utc>) -> Result<()> {
        let t = &self.target;
        let seal = t.sealed_until;
        if self.version != VERSION
            || self.nonce.is_nil()
            || t.start_sha256 == [0; 32]
            || t.dataset.is_nil()
            || t.activation.is_nil()
            || !(1..=8_388_607).contains(&t.epoch)
            || seal > now
            || seal.minute() != 0
            || seal.second() != 0
            || seal.nanosecond() != 0
        {
            return Err(Unconfirmed);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request: Request,
    as_of: DateTime<Utc>,
    from: NaiveDate,
    through: NaiveDate,
}

/// Not deserializable. The transport must authenticate the worker and
/// observe the end of its response before a completion becomes available.
#[derive(Debug)]
pub struct Completion(Reply);

impl Completion {
    pub fn target(&self) -> &Target {
        &self.0.request.target
    }
    pub fn as_of(&self) -> DateTime<Utc> {
        self.0.as_of
    }
    pub fn from_day(&self) -> NaiveDate {
        self.0.from
    }
    pub fn through_day(&self) -> NaiveDate {
        self.0.through
    }
}

impl Reply {
    fn confirm(
        self,
        request: &Request,
        issued: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Completion> {
        request.validate(issued)?;
        if &self.request != request
            || self.as_of < issued
            || self.as_of > now
            || scheduled_days(self.as_of, request.target.sealed_until)
                != Some((self.from, self.through))
        {
            return Err(Unconfirmed);
        }
        Ok(Completion(self))
    }
}

async fn send(stream: &mut UnixStream, message: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(message).map_err(|_| Unconfirmed)?;
    if bytes.len() > LIMIT {
        return Err(Unconfirmed);
    }
    stream.write_all(&bytes).await.map_err(|_| Unconfirmed)?;
    stream.shutdown().await.map_err(|_| Unconfirmed)
}

// Each direction has one message and a mandatory half-close. No second
// message or unbounded buffer is allowed, even on a trusted socket.
async fn receive<T: DeserializeOwned + Serialize>(stream: &mut UnixStream) -> Result<T> {
    let mut bytes = Vec::new();
    stream
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Unconfirmed)?;
    if bytes.len() > LIMIT {
        return Err(Unconfirmed);
    }
    let value: T = serde_json::from_slice(&bytes).map_err(|_| Unconfirmed)?;
    if serde_json::to_vec(&value).map_err(|_| Unconfirmed)? != bytes {
        return Err(Unconfirmed);
    }
    Ok(value)
}

/// Publisher endpoint. The nonce belongs to this connection only.
pub async fn request(mut socket: UnixStream, worker: Peer, target: Target) -> Result<Completion> {
    worker.check(&socket)?;
    let issued = Utc::now();
    let request = Request {
        version: VERSION,
        nonce: Uuid::new_v4(),
        target,
    };
    request.validate(issued)?;
    timeout(EXCHANGE, async {
        send(&mut socket, &request).await?;
        let reply: Reply = receive(&mut socket).await?;
        reply.confirm(&request, issued, Utc::now())
    })
    .await
    .map_err(|_| Unconfirmed)?
}

/// Writer endpoint. Scheduled execution reads the actual source before
/// the first archive access and checks it again after the last day.
pub async fn serve(
    mut socket: UnixStream,
    publisher: Peer,
    writer: &LedgerArchiveWriter,
) -> Result<ArchiveRun> {
    publisher.check(&socket)?;
    timeout(EXCHANGE, async {
        let request: Request = receive(&mut socket).await?;
        request.validate(Utc::now())?;
        let target = &request.target;
        let run = Box::pin(writer.run_checked(|origin, seal| {
            origin.dataset_id == target.dataset
                && origin.activation_id == target.activation
                && origin.epoch == target.epoch
                && seal == Some(target.sealed_until)
        }))
        .await
        .map_err(|_| Unconfirmed)?
        .ok_or(Unconfirmed)?;
        let reply = Reply {
            request,
            as_of: run.as_of(),
            from: run.from_day(),
            through: run.through_day(),
        };
        send(&mut socket, &reply).await?;
        Ok(run)
    })
    .await
    .map_err(|_| Unconfirmed)?
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
