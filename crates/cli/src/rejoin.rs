//! `metrilark rejoin --slot a|b --operation <uuid> --assignment <uuid>`
//! (4-08 S19c; ADR-0001 §4 step 9): rebuild a retired slot as the new
//! standby through `metrilark_ops::fencing::rejoin`. It runs on the one
//! operator host that holds the K-6 logins, the provider adapter and the
//! state directory with the rejoin snapshot (decision 2026-12-18 (2)); two
//! operator hosts would not see each other's locks.
//!
//! Until O-1/O-9 there is no real provider adapter, only the dry run of
//! decision D5, and the SSH node channel is unproven. The command checks
//! its arguments, the provider setting, the environment, the nodes and the
//! pinned keys, and then refuses before anything is fenced or wiped: the
//! node's base backup cannot run until the replicator LOGIN exists (R-14,
//! decision D6), so a run would wipe the slot and dead-end. No secret is
//! read and no connection opened.
use metrilark_ingestion::journal_init::host_record::Slot;
use metrilark_ops::fencing::node::{NodeTargets, SshNodes};
use uuid::Uuid;

use crate::settings::{self, NodesSettings};

/// D6: the refusal that stands until R-14 lands.
const BASEBACKUP_UNAVAILABLE: &str = "rejoin_basebackup_unavailable";

pub fn command(args: &[&str]) -> Result<(), &'static str> {
    if !valid(args) {
        return Err("invalid_arguments");
    }
    let env = settings::deploy_env("rejoin_configuration_invalid")?;
    let env_name = settings::env_name(env);
    // Fail fast on a provider this build or environment may not use.
    let provider = settings::load_fencing_provider(env_name)?;
    if env.is_some_and(|env| env.is_deployed()) {
        return Err("rejoin_adapter_unproven");
    }
    let nodes = settings::load_nodes()?.ok_or("rejoin_nodes_unconfigured")?;
    node_channel(env_name, &nodes)?;
    let provider = provider.ok_or("rejoin_provider_adapter_missing")?;
    crate::output(&format!(
        "rejoin stopped: step=preflight provider={provider}\n"
    ))?;
    Err(BASEBACKUP_UNAVAILABLE)
}

/// The SSH channel to both nodes, its keys checked; nothing runs yet.
pub(crate) fn node_channel(
    env: Option<&str>,
    nodes: &NodesSettings,
) -> Result<SshNodes, &'static str> {
    let channel = SshNodes::new(
        env,
        NodeTargets {
            environment: env.unwrap_or_default().to_owned(),
            slot_a: nodes.slot_a,
            slot_b: nodes.slot_b,
            state_dir: nodes.state_dir.clone(),
        },
    )?;
    channel.check_pinned()?;
    Ok(channel)
}

/// The slot to rebuild, the rejoin's operation and the new assignment:
/// canonical, non-nil, distinct ids.
fn valid(args: &[&str]) -> bool {
    let [
        "--slot",
        slot,
        "--operation",
        operation,
        "--assignment",
        assignment,
    ] = args
    else {
        return false;
    };
    let id = |text: &str| {
        Uuid::parse_str(text)
            .ok()
            .filter(|id| !id.is_nil() && id.hyphenated().to_string() == text)
    };
    let slot = match *slot {
        "a" => Some(Slot::A),
        "b" => Some(Slot::B),
        _ => None,
    };
    matches!((slot, id(operation), id(assignment)), (Some(_), Some(op), Some(new)) if op != new)
}

#[cfg(test)]
mod tests {
    use super::valid;

    const OPERATION: &str = "00000000-0000-0000-0000-000000000050";
    const ASSIGNMENT: &str = "00000000-0000-0000-0000-000000000041";

    #[test]
    fn only_a_slot_and_two_distinct_canonical_ids_are_a_rejoin() {
        assert!(valid(&[
            "--slot",
            "a",
            "--operation",
            OPERATION,
            "--assignment",
            ASSIGNMENT
        ]));
        for args in [
            vec![
                "--slot",
                "c",
                "--operation",
                OPERATION,
                "--assignment",
                ASSIGNMENT,
            ],
            vec![
                "--slot",
                "a",
                "--operation",
                OPERATION,
                "--assignment",
                OPERATION,
            ],
            vec![
                "--slot",
                "a",
                "--operation",
                "x",
                "--assignment",
                ASSIGNMENT,
            ],
            vec![
                "--slot",
                "b",
                "--operation",
                "00000000-0000-0000-0000-000000000000",
                "--assignment",
                ASSIGNMENT,
            ],
            vec![
                "--slot",
                "b",
                "--operation",
                "00000000-0000-0000-0000-0000000000AB",
                "--assignment",
                ASSIGNMENT,
            ],
            vec![
                "--slot",
                "a",
                "--assignment",
                ASSIGNMENT,
                "--operation",
                OPERATION,
            ],
        ] {
            assert!(!valid(&args), "{args:?}");
        }
    }
}
