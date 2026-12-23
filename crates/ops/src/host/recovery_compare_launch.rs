//! Test registration for the local drill. No endpoint, path, login or
//! secret is part of an operator request. Only the two children inherit
//! the socket ends. On Linux peer credentials identify the root creator.
use crate::host::recovery::{
    Closed, NodePaths, PROGRAM, Registration, WORKER_UID, file, read_regular,
    wire::{Job, Step},
};
use metrilark_storage::{
    backup_store::S3Bucket, clickhouse::AnalyticsHttp, ledger_archive::S3LedgerArchive,
};
use serde::Deserialize;
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream as Pair, process::CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
};
use tokio::{net::UnixStream, process::Child};

const PROFILE: &str = "/etc/metrilark/recovery-compare.json";
const KEYS: &str = "/run/secrets/recovery-compare";

#[derive(Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Profile {
    uid: u32,
    archive_port: u16,
    analytics_port: u16,
    database: String,
}

impl Profile {
    fn check(&self) -> Result<(), Closed> {
        let owners = NodePaths::production().slot_owners;
        if matches!(self.uid, 0 | u32::MAX | WORKER_UID)
            || [owners.slot_a, owners.slot_b].contains(&self.uid)
            || self.archive_port == 0
            || self.analytics_port == 0
            || self.archive_port == self.analytics_port
            || self.database.is_empty()
            || self.database.len() > 63
            || !self
                .database
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }

    fn load() -> Result<Self, Closed> {
        let profile: Self = load(PROFILE, 0, &[0o644, 0o444])?;
        profile.check()?;
        Ok(profile)
    }
}

fn load<T: serde::de::DeserializeOwned>(name: &str, uid: u32, modes: &[u32]) -> Result<T, Closed> {
    let path = Path::new(name);
    file(path, uid, modes)?;
    let bytes = read_regular(path, 4096)
        .map_err(|_| Closed::Session)?
        .ok_or(Closed::Session)?;
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Closed::Envelope);
    }
    serde_json::from_slice(&bytes).map_err(|_| Closed::Session)
}

/// The root supervisor writes the first frame before passing either
/// descriptor to a child. The actor can only append the original evidence.
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ticket {
    profile: Profile,
    challenge: [u8; 32],
}

impl Ticket {
    pub(super) fn check(&self, challenge: [u8; 32]) -> Result<(), Closed> {
        if self.challenge != challenge
            || self.profile != Profile::load()?
            || self.profile.uid != rustix::process::geteuid().as_raw()
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

pub(in crate::host::recovery) async fn start(
    config: &Registration,
    request: &Job,
) -> Result<(Stdio, Option<Child>), Closed> {
    let challenge = match &request.step {
        Step::Hours { job } if job.compares() && !job.closing() => job.challenge(&request.op)?,
        _ => return Ok((Stdio::null(), None)),
    };
    if !cfg!(target_os = "linux")
        || !rustix::process::geteuid().is_root()
        || config.environment != "test"
        || config.slot != "slot_a"
    {
        return Err(Closed::Session);
    }
    let profile = Profile::load()?;
    if profile.uid == config.sampler_uid {
        return Err(Closed::Session);
    }
    file(Path::new(KEYS), profile.uid, &[0o400])?;
    let (actor, worker) = Pair::pair().map_err(|_| Closed::Session)?;
    actor.set_nonblocking(true).map_err(|_| Closed::Session)?;
    let mut actor = UnixStream::from_std(actor).map_err(|_| Closed::Session)?;
    let ticket = Ticket { profile, challenge };
    crate::host::recovery::wire::write(&mut actor, &ticket).await?;
    let actor = actor.into_std().map_err(|_| Closed::Session)?;
    let profile = ticket.profile;
    let mut command = Command::new(PROGRAM);
    command
        .arg("recovery-compare")
        .current_dir("/")
        .env_clear()
        .env("METRILARK__ENV", "test")
        .uid(profile.uid)
        // The test drill's verifier account has a group of the same id;
        // never a system group.
        .gid(crate::host::recovery::service_gid(profile.uid)?)
        .stdin(Stdio::from(OwnedFd::from(worker)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let verifier = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Closed::Session)?;
    Ok((Stdio::from(OwnedFd::from(actor)), Some(verifier)))
}

fn inherited(fd: impl AsFd) -> Result<UnixStream, Closed> {
    if !cfg!(target_os = "linux")
        || rustix::process::geteuid().is_root()
        || std::env::var("METRILARK__ENV").as_deref() != Ok("test")
    {
        return Err(Closed::Session);
    }
    let stat = rustix::fs::fstat(fd.as_fd()).map_err(|_| Closed::Session)?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::Socket {
        return Err(Closed::Session);
    }
    let socket = Pair::from(
        fd.as_fd()
            .try_clone_to_owned()
            .map_err(|_| Closed::Session)?,
    );
    socket.set_nonblocking(true).map_err(|_| Closed::Session)?;
    let socket = UnixStream::from_std(socket).map_err(|_| Closed::Session)?;
    // Set before the parent check below, which then also refuses a
    // launcher that died first (item 2).
    metrilark_ingestion::budget_sampler::seed::sink_actor::launch::die_with_parent()?;
    let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
    let parent = rustix::process::getppid()
        .ok_or(Closed::Session)?
        .as_raw_nonzero()
        .get();
    if peer.uid() != 0 || peer.pid() != Some(parent) {
        return Err(Closed::Session);
    }
    Ok(socket)
}

pub(super) fn actor_socket() -> Result<UnixStream, Closed> {
    if rustix::process::geteuid().as_raw() != NodePaths::production().slot_owners.slot_a {
        return Err(Closed::Session);
    }
    inherited(std::io::stdout())
}

pub(super) fn worker_socket() -> Result<UnixStream, Closed> {
    let socket = inherited(std::io::stdin())?;
    if Profile::load()?.uid != rustix::process::geteuid().as_raw() {
        return Err(Closed::Session);
    }
    Ok(socket)
}

pub(super) struct Readers {
    pub evidence: S3Bucket,
    pub versions: S3Bucket,
    pub archive: S3LedgerArchive,
    pub analytics: AnalyticsHttp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Keys {
    access: String,
    secret: String,
    analytics: String,
}

pub(super) fn readers(ticket: &Ticket) -> Result<Readers, Closed> {
    let profile = &ticket.profile;
    if profile.uid != rustix::process::geteuid().as_raw() {
        return Err(Closed::Session);
    }
    let keys: Keys = load(KEYS, profile.uid, &[0o400])?;
    if keys.analytics.trim().is_empty() {
        return Err(Closed::Session);
    }
    let env = Some(serde_json::from_str("\"test\"").map_err(|_| Closed::Session)?);
    let mut settings = serde_json::json!({
        "endpoint":format!("http://127.0.0.1:{}",profile.archive_port),
        "region":"us-east-1","bucket":"restore",
        "access_key_id":{"value":keys.access},"secret_access_key":{"value":keys.secret}
    });
    let config = serde_json::from_value(settings.clone()).map_err(|_| Closed::Session)?;
    let evidence = S3Bucket::versioned_evidence(&config, env).map_err(|_| Closed::Session)?;
    let versions = S3Bucket::ledger_versions(&config, env).map_err(|_| Closed::Session)?;
    settings["enabled"] = true.into();
    let config = serde_json::from_value(settings).map_err(|_| Closed::Session)?;
    let archive = S3LedgerArchive::from_config(&config, env).map_err(|_| Closed::Session)?;
    let analytics = AnalyticsHttp::default()
        .with_url(format!("http://127.0.0.1:{}", profile.analytics_port))
        .with_database(profile.database.clone())
        .with_user("worker")
        .with_password(keys.analytics);
    Ok(Readers {
        evidence,
        versions,
        archive,
        analytics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comparison_has_a_separate_identity_and_fixed_local_endpoints() {
        let mut profile = Profile {
            uid: 22003,
            archive_port: 8080,
            analytics_port: 8123,
            database: "normal".into(),
        };
        profile.check().expect("local test registration");
        let owners = NodePaths::production().slot_owners;
        for uid in [0, u32::MAX, WORKER_UID, owners.slot_a, owners.slot_b] {
            profile.uid = uid;
            assert!(profile.check().is_err());
        }
        profile.uid = 22003;
        for name in ["", "a/b", "a?user=x", "0.0.0.0", "a b"] {
            profile.database = name.into();
            assert!(profile.check().is_err());
        }
        profile.database = "normal".into();
        for port in [0, profile.analytics_port] {
            profile.archive_port = port;
            assert!(profile.check().is_err());
        }
    }
}
