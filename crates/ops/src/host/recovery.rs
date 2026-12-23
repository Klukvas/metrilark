//! Direct foreground recovery. This is a local service launcher, never an
//! SSH step. It reads a root-owned, non-secret registration for this node.
//! Only the selected producer reads its own password after mutual admission.
use super::recovery_hold::RecoveryHold;
use super::{Node, NodePaths, SlotOwners, handles::read_regular};
use crate::restore::{
    core::host_record::Slot,
    services::profile::{self, Login, Profile},
};
use metrilark_ingestion::{
    actor_socket::WORKER_UID,
    budget_sampler::seed::{
        Binding, Closed,
        sink_actor::launch::{Direct, Plan, Program},
    },
};
use serde::Deserialize;
use std::{
    fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
};

const CONFIG: &str = "/etc/metrilark/recovery.json";
const PROGRAM: &str = "/usr/local/bin/metrilark";
/// The registration format: version 2 names the sampler's group itself
/// (review of the recovery channel, item 5) instead of reusing its uid.
const VERSION: u8 = 2;
/// The lowest group a recovery child may run under. System groups sit
/// below it on Debian (`adm`, `sudo`, `disk`, `shadow`, …).
pub(super) const MIN_SERVICE_GID: u32 = 1000;

#[derive(Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Database {
    host: String,
    port: u16,
    database: String,
}

impl Database {
    fn fields(&self, login: Login) -> [(String, String); 3] {
        let prefix = format!("METRILARK__{}__", login.section().to_ascii_uppercase());
        [
            (format!("{prefix}HOST"), self.host.clone()),
            (format!("{prefix}PORT"), self.port.to_string()),
            (format!("{prefix}DATABASE"), self.database.clone()),
        ]
    }
}

#[derive(Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Registration {
    version: u8,
    slot: String,
    environment: String,
    sampler_uid: u32,
    sampler_gid: u32,
    ledger: Database,
    sampler: Database,
}

/// `gid` when a recovery child may run under it: never root's group nor
/// any system group below [`MIN_SERVICE_GID`].
pub(super) fn service_gid(gid: u32) -> Result<u32, Closed> {
    if gid < MIN_SERVICE_GID || gid == u32::MAX {
        return Err(Closed::Session);
    }
    Ok(gid)
}

fn trusted_parents(path: &Path) -> Result<(), Closed> {
    for parent in path.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(parent).map_err(|_| Closed::Session)?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(Closed::Session);
        }
    }
    Ok(())
}

fn file(path: &Path, owner: u32, allowed: &[u32]) -> Result<(), Closed> {
    trusted_parents(path)?;
    let m = fs::symlink_metadata(path).map_err(|_| Closed::Session)?;
    if !m.is_file()
        || m.uid() != owner
        || m.nlink() != 1
        || m.len() == 0
        || !allowed.contains(&(m.mode() & 0o7777))
    {
        return Err(Closed::Session);
    }
    Ok(())
}

impl Registration {
    fn parse(bytes: &[u8], slot: Slot, owners: SlotOwners) -> Result<Self, Closed> {
        // serde also accepts a struct as a positional array. Require a
        // named object so a reordered registration cannot change an account.
        let shape: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| Closed::Session)?;
        if !shape["ledger"].is_object() || !shape["sampler"].is_object() {
            return Err(Closed::Session);
        }
        let r: Self = serde_json::from_slice(bytes).map_err(|_| Closed::Session)?;
        if r.version != VERSION
            || Slot::parse(&r.slot) != Some(slot)
            || !matches!(
                r.environment.as_str(),
                "production" | "staging" | "staging-local" | "test"
            )
            || matches!(r.sampler_uid, 0 | u32::MAX | WORKER_UID)
            || [owners.slot_a, owners.slot_b].contains(&r.sampler_uid)
            || service_gid(r.sampler_gid).is_err()
            || [WORKER_UID, owners.slot_a, owners.slot_b].contains(&r.sampler_gid)
        {
            return Err(Closed::Session);
        }
        Ok(r)
    }

    /// uid, gid and database of a login. The worker's group has the
    /// worker's id (infra `worker_gid`).
    fn account(&self, login: Login) -> (u32, u32, &Database) {
        match login {
            Login::Ledger => (WORKER_UID, WORKER_UID, &self.ledger),
            Login::Sampler => (self.sampler_uid, self.sampler_gid, &self.sampler),
        }
    }

    fn command(&self, program: Program) -> Result<Command, Closed> {
        let mut command = self.base_command(program)?;
        command.args([
            "recovery-service",
            profile::mode(program).ok_or(Closed::Session)?,
        ]);
        Ok(command)
    }
    fn base_command(&self, program: Program) -> Result<Command, Closed> {
        let login = Login::for_program(program).ok_or(Closed::Provenance)?;
        let (uid, gid, db) = self.account(login);
        let fields = db.fields(login);
        Profile::parse(program, fields.clone()).ok_or(Closed::Session)?;
        let mut command = Command::new(PROGRAM);
        command
            .env_clear()
            .env("METRILARK__ENV", &self.environment)
            .envs(fields)
            .current_dir("/")
            .uid(uid)
            .gid(service_gid(gid)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(command)
    }

    fn check(
        &self,
        plan: Plan,
        mut check_secret: impl FnMut(Login, u32) -> Result<(), Closed>,
    ) -> Result<(), Closed> {
        // Check the whole plan before looking up even the first credential.
        for mode in plan.programs() {
            self.command(mode)?;
        }
        for mode in plan.programs() {
            let login = Login::for_program(mode).ok_or(Closed::Provenance)?;
            check_secret(login, self.account(login).0)?;
        }
        Ok(())
    }
}

impl Registration {
    fn load(slot: Slot) -> Result<(Self, u32), Closed> {
        if !cfg!(target_os = "linux") || !rustix::process::geteuid().is_root() {
            return Err(Closed::Session);
        }
        let paths = NodePaths::production();
        let node = Node::load(&paths).map_err(|_| Closed::Session)?;
        node.own(slot).map_err(|_| Closed::Session)?;
        let path = Path::new(CONFIG);
        file(path, 0, &[0o400, 0o600])?;
        let bytes = read_regular(path, 4096)
            .map_err(|_| Closed::Session)?
            .ok_or(Closed::Session)?;
        let config = Registration::parse(&bytes, slot, paths.slot_owners)?;
        file(Path::new(PROGRAM), 0, &[0o555, 0o755])?;
        Ok((config, paths.slot_owners.of(slot)))
    }
}

#[path = "recovery_retained.rs"]
mod retained;
pub(crate) use retained::RegisteredRetained;
pub use retained::{reader as retained_reader, retained_source};
#[path = "recovery_probe.rs"]
mod probe;
pub use probe::ProbeWorker;
pub(super) use probe::probe_node;
pub(crate) use probe::read_seal;
#[path = "recovery_quiet.rs"]
mod quiet;
pub(super) use quiet::quiet_node;
pub(crate) use quiet::{QuietPair, QuietPin, check_cut};
#[path = "recovery_session.rs"]
mod session;
pub use session::Endpoint;
#[cfg(feature = "test-hooks")]
pub(crate) use session::RemoteAudit;
pub(super) use session::{REQUEST_LIMIT, bootstrap_record, serve};
#[path = "recovery_hours.rs"]
mod hours;
#[path = "recovery_actor.rs"]
mod storage;
pub use hours::worker as compare_worker;
pub(crate) use hours::{HoursJob, Summary};
#[path = "recovery_wire.rs"]
mod wire;
pub use crate::restore::cp_restore::ledger::held::Amendments;
pub use storage::{Frozen, Measured, actor};
pub(crate) use storage::{before_archive, gap_actuals, prepare, reopen};
#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;

/// Operator registration for the disposable two-node drill. The root
/// installation fixes the two local endpoints and the operator account.
pub fn registered_readers() -> Result<crate::fencing::node::SshNodes, &'static str> {
    use crate::fencing::node::{NodeTarget, NodeTargets, SshNodes};
    use std::net::Ipv4Addr;
    use uuid::Uuid;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Readers {
        operator: u32,
        slot_a: Uuid,
        slot_b: Uuid,
    }
    const INVALID: &str = "ledger_readers_unavailable";
    let root = Path::new("/usr/local/bin/restore-operator");
    if !cfg!(target_os = "linux")
        || std::env::var("METRILARK__ENV").as_deref() != Ok("test")
        || std::env::var_os("PATH").as_deref() != Some(root.as_os_str())
        || rustix::process::geteuid().is_root()
    {
        return Err(INVALID);
    }
    let path = root.join("nodes.json");
    file(&path, 0, &[0o444, 0o644]).map_err(|_| INVALID)?;
    file(&root.join("ssh"), 0, &[0o555, 0o755]).map_err(|_| INVALID)?;
    let bytes = read_regular(&path, 4096)
        .map_err(|_| INVALID)?
        .ok_or(INVALID)?;
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(INVALID);
    }
    let ids: Readers = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if ids.operator != rustix::process::geteuid().as_raw()
        || ids.slot_a.is_nil()
        || ids.slot_b.is_nil()
        || ids.slot_a == ids.slot_b
    {
        return Err(INVALID);
    }
    let target = |incarnation| NodeTarget {
        address: Ipv4Addr::LOCALHOST,
        incarnation,
    };
    SshNodes::new(
        Some("test"),
        NodeTargets {
            environment: "test".into(),
            slot_a: target(ids.slot_a),
            slot_b: target(ids.slot_b),
            state_dir: root.to_owned(),
        },
    )
}
