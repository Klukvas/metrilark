//! Detect a stop/start cycle even if the same container is stopped at both
//! observations. Only the local project's journal and writers are inspected.
//! This does not exclude a concurrent manual deployment.
use super::{APPLICATIONS, Compose, HostError, Slot, guard, journal};
use chrono::DateTime;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

const INVALID: HostError = HostError::Refused("recovery_instances_unconfirmed");
const SOCKET: &str = "unix:///var/run/docker.sock";
/// The node's Compose project: `name: metrilark` of `deploy/main.yml` and
/// `deploy/secondary.yml`, also the basename of `deploy_dir`
/// (`/opt/metrilark`) that `infra/hosts/compose.sh` passes as the project
/// directory; `infra/hosts/backup.sh` names its containers the same way.
const PROJECT: &str = "metrilark";
const LIST: &[&str] = &["ps", "--all", "--format", "{{.Service}} {{.State}} {{.ID}}"];
const INSPECT: &str = r#"{{.Id}} {{index .Config.Labels "com.docker.compose.project"}} {{index .Config.Labels "com.docker.compose.service"}} {{.State.Status}} {{.State.StartedAt}} {{.State.FinishedAt}} {{.HostConfig.RestartPolicy.Name}} {{.State.Running}} {{.State.Paused}} {{.State.Restarting}} {{.State.Dead}} {{.State.Pid}} {{.RestartCount}}"#;

/// The launcher of every Compose and Docker call of the node program: a
/// cleared environment with only a fixed `PATH`, root's `HOME`, the local
/// Docker socket and the project name, nothing inherited from ssh.
pub(super) fn local(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        // root's home, as sshd sets it for the forced command: the Docker
        // CLI then finds its configuration directory without a lookup.
        .env("HOME", "/root")
        .env("DOCKER_HOST", SOCKET)
        .env("COMPOSE_PROJECT_NAME", PROJECT);
    cmd
}

pub(super) fn observe(compose: &Compose, slot: Slot) -> Result<[u8; 32], HostError> {
    let listing = compose.capture(local(compose.program).args(LIST), Some(65536))?;
    let selected = instances(slot, &listing)?;
    // No ID from the caller or SSH input. At most eight fixed services.
    let output = compose.capture(
        local("/usr/bin/docker")
            .args(["container", "inspect", "--format", INSPECT, "--"])
            .args(selected.values()),
        Some(8192),
    )?;
    verify(slot, &selected, &output)
}

fn instances(slot: Slot, listing: &str) -> Result<BTreeMap<&str, &str>, HostError> {
    let other = if slot == Slot::A { Slot::B } else { Slot::A };
    let active = journal(slot);
    let inactive = [journal(other), guard(slot), guard(other)];
    let mut ids = BTreeSet::new();
    let mut pinned = BTreeMap::new();
    for line in listing.lines() {
        let mut fields = line.split(' ');
        let (Some(name), Some(state), Some(id), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(INVALID);
        };
        if name.is_empty()
            || state.is_empty()
            || line.contains(['\t', '\r', '\0'])
            || id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !ids.insert(id)
        {
            return Err(INVALID);
        }
        let required = if name == active {
            "running"
        } else if APPLICATIONS.contains(&name) || inactive.iter().any(|entry| entry == name) {
            "exited"
        } else {
            continue;
        };
        if state != required || pinned.insert(name, id).is_some() {
            return Err(INVALID);
        }
    }
    if !pinned.contains_key(active.as_str()) {
        return Err(INVALID);
    }
    Ok(pinned)
}

fn verify(
    slot: Slot,
    selected: &BTreeMap<&str, &str>,
    output: &str,
) -> Result<[u8; 32], HostError> {
    let active = journal(slot);
    let mut observations = BTreeMap::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split(' ').collect();
        let [
            id,
            "metrilark",
            service,
            status,
            start,
            end,
            policy,
            running,
            "false",
            "false",
            "false",
            pid,
            restarts,
        ] = fields.as_slice()
        else {
            return Err(INVALID);
        };
        if selected.get(service) != Some(id)
            || observations.insert(*service, line).is_some()
            || restarts.parse::<u64>().is_err()
        {
            return Err(INVALID);
        }
        let pid = pid.parse::<u32>().map_err(|_| INVALID)?;
        let parse = |text: &str| {
            if !text.ends_with('Z') || text.len() > 30 {
                return Err(INVALID);
            }
            DateTime::parse_from_rfc3339(text).map_err(|_| INVALID)
        };
        let started = parse(start)?;
        let finished = parse(end)?;
        if started.timestamp() <= 0 {
            return Err(INVALID);
        }
        let valid = if *service == active {
            *status == "running"
                && *running == "true"
                && pid > 0
                && matches!(*policy, "no" | "unless-stopped")
                && (*end == "0001-01-01T00:00:00Z"
                    || (finished.timestamp() > 0 && finished <= started))
        } else {
            *status == "exited"
                && *running == "false"
                && pid == 0
                && *policy == "no"
                && finished >= started
        };
        if !valid {
            return Err(INVALID);
        }
    }
    if selected.len() != observations.len() || !observations.contains_key(active.as_str()) {
        return Err(INVALID);
    }
    let mut hash = Sha256::new().chain_update(b"metrilark-recovery-instances-v2\0");
    serde_json::to_writer(&mut hash, &observations).map_err(|_| INVALID)?;
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests;
