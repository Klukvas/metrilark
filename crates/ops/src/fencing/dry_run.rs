//! The dry-run provider (decision D5): a [`ProviderFence`] that fences
//! nothing. It keeps the node facts a real provider would read back in the
//! operator's state directory (`dry-run-provider/<slot>.json`), so a
//! failover or a rejoin can run end to end on a development or test stand
//! and resume after a stop, and so every verdict still comes from a
//! readback. No firewall, WireGuard, Tang, DNS or power call is made.
//!
//! It exists only where nobody's data depends on a fence: the module is
//! compiled only with the `fake-providers` feature, and [`select`] takes it
//! only with `METRILARK__ENV` development or test. Everything the operator
//! prints while it is in use names `provider=dry-run` ([`NAME`]). Against
//! real nodes a dry run would promote with the old writer unfenced, so
//! [`super::node_hosts::NodeHosts`] also needs every node to declare a
//! disposable environment before it changes anything.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::actor::create_private;
use super::provider::{Fact, FenceTags, ProviderError, ProviderFence, RebuildPeer};
use super::snapshot::atomic_write;
use crate::restore::core::host_record::Slot;

/// The provider's name in configuration and in every output line.
pub const NAME: &str = "dry-run";
/// Its directory under the operator's state directory.
pub const DIRECTORY: &str = "dry-run-provider";
/// The environments a dry run may serve (`DeployEnv`, serde names).
const UNDEPLOYED: [&str; 2] = ["development", "test"];

/// The provider `METRILARK__FENCING__PROVIDER` names, if the environment
/// (`METRILARK__ENV`) allows it.
pub fn select(name: &str, env: Option<&str>) -> Result<(), &'static str> {
    if name != NAME {
        return Err("fencing_provider_invalid");
    }
    if !env.is_some_and(|env| UNDEPLOYED.contains(&env)) {
        return Err("fencing_provider_unavailable");
    }
    Ok(())
}

/// One node as the dry run remembers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    tang_closed: bool,
    ingress_closed: bool,
    wireguard_removed: bool,
    dns_withdrawn: bool,
    powered_off: bool,
    operation: Option<Uuid>,
    rebuild: Option<Uuid>,
    peer_operation: Option<Uuid>,
    peer_new_key: bool,
    peer_old_key_absent: bool,
    peer_replication_only: bool,
    peer_long_term: bool,
}

/// The dry-run [`ProviderFence`]; build it only through [`select`].
#[derive(Debug)]
pub struct DryRunProvider {
    directory: PathBuf,
}

impl DryRunProvider {
    /// `state_dir` is the operator's state directory. Nothing is created
    /// here: the provider's own directory (0700) appears with its first
    /// write, so a run refused before its first step leaves no trace.
    pub fn open(state_dir: &Path, env: Option<&str>) -> Result<Self, &'static str> {
        select(NAME, env)?;
        Ok(Self {
            directory: state_dir.join(DIRECTORY),
        })
    }

    fn name(slot: Slot) -> String {
        format!("{}.json", slot.as_str())
    }

    fn load(&self, slot: Slot) -> Result<Stored, ProviderError> {
        match fs::read(self.directory.join(Self::name(slot))) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| ProviderError::Refused("dry_run_state_corrupt")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Stored::default()),
            Err(_) => Err(ProviderError::Unavailable("dry_run_state_unreadable")),
        }
    }

    fn save(&self, slot: Slot, node: &Stored) -> Result<(), ProviderError> {
        let bytes = serde_json::to_vec(node)
            .map_err(|_| ProviderError::Unavailable("dry_run_state_unwritable"))?;
        create_private(&self.directory)
            .map_err(|_| ProviderError::Unavailable("dry_run_state_unwritable"))?;
        atomic_write(&self.directory, &Self::name(slot), &bytes)
            .map_err(|_| ProviderError::Unavailable("dry_run_state_unwritable"))
    }

    fn change(&self, slot: Slot, edit: impl FnOnce(&mut Stored)) -> Result<(), ProviderError> {
        let mut node = self.load(slot)?;
        edit(&mut node);
        self.save(slot, &node)
    }
}

impl ProviderFence for DryRunProvider {
    async fn read_fact(&mut self, slot: Slot, fact: Fact) -> Result<bool, ProviderError> {
        let node = self.load(slot)?;
        Ok(match fact {
            Fact::TangClosed => node.tang_closed,
            Fact::IngressClosed => node.ingress_closed,
            Fact::WireguardRemoved => node.wireguard_removed,
            Fact::DnsWithdrawn => node.dns_withdrawn,
            Fact::PoweredOff => node.powered_off,
        })
    }

    async fn read_tags(&mut self, slot: Slot) -> Result<FenceTags, ProviderError> {
        let node = self.load(slot)?;
        Ok(FenceTags {
            operation: node.operation,
            rebuild: node.rebuild,
        })
    }

    async fn read_rebuild_peer(&mut self, slot: Slot) -> Result<RebuildPeer, ProviderError> {
        let node = self.load(slot)?;
        Ok(RebuildPeer {
            operation: node.peer_operation,
            new_key: node.peer_new_key,
            old_key_absent: node.peer_old_key_absent,
            replication_only: node.peer_replication_only,
            long_term: node.peer_long_term,
        })
    }

    async fn fence(&mut self, slot: Slot, operation: Uuid) -> Result<(), ProviderError> {
        self.save(
            slot,
            &Stored {
                tang_closed: true,
                ingress_closed: true,
                wireguard_removed: true,
                dns_withdrawn: true,
                powered_off: true,
                operation: Some(operation),
                ..Stored::default()
            },
        )
    }

    async fn open_for_rebuild(&mut self, slot: Slot, operation: Uuid) -> Result<(), ProviderError> {
        self.change(slot, |node| {
            node.powered_off = false;
            node.rebuild = Some(operation);
        })
    }

    async fn admit_rebuild_peer(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> Result<(), ProviderError> {
        self.change(slot, |node| {
            node.peer_operation = Some(operation);
            node.peer_new_key = true;
            node.peer_old_key_absent = true;
            node.peer_replication_only = true;
            node.peer_long_term = false;
        })
    }

    async fn readmit(&mut self, slot: Slot, _: Uuid) -> Result<(), ProviderError> {
        self.change(slot, |node| {
            node.tang_closed = false;
            node.wireguard_removed = false;
            node.operation = None;
            node.rebuild = None;
            node.peer_operation = None;
            node.peer_replication_only = false;
            node.peer_long_term = true;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DryRunProvider, NAME, select};
    use crate::fencing::fake::{DEADLINES, Scratch, id, writer};
    use crate::fencing::provider::{Fenced, fence_holds, fence_slot, fence_writer};
    use crate::restore::core::host_record::Slot;

    /// D5: every environment but development and test is refused (the
    /// build without `fake-providers` has no module to select: the CLI's
    /// `settings::nodes` tests cover that side).
    #[test]
    fn only_development_or_test_selects_it() {
        for env in ["development", "test"] {
            assert_eq!(select(NAME, Some(env)), Ok(()));
        }
        for env in [
            None,
            Some("staging"),
            Some("staging-local"),
            Some("production"),
        ] {
            assert_eq!(
                select(NAME, env),
                Err("fencing_provider_unavailable"),
                "{env:?}"
            );
        }
        assert_eq!(
            select("hetzner", Some("test")),
            Err("fencing_provider_invalid")
        );
        let scratch = Scratch::new("dry-run-select");
        let refused = DryRunProvider::open(&scratch.0, Some("production"));
        assert_eq!(refused.err(), Some("fencing_provider_unavailable"));
        DryRunProvider::open(&scratch.0, Some("test")).expect("opened");
        assert!(
            !scratch.0.join(super::DIRECTORY).exists(),
            "nothing on disk before the first write"
        );
    }

    /// The fence is a readback of what the dry run stored, and survives a
    /// new provider over the same directory (a resumed run).
    #[tokio::test]
    async fn a_dry_run_fence_is_read_back_and_kept_across_runs() {
        let scratch = Scratch::new("dry-run-fence");
        let mut provider = DryRunProvider::open(&scratch.0, Some("test")).expect("provider");
        let old = writer(Slot::A, 1);
        let receipt = fence_writer(&mut provider, &old, Slot::B, id(9), None, &DEADLINES)
            .await
            .expect("fenced");
        assert_eq!(receipt.fenced_slot, Slot::A);
        let mut again = DryRunProvider::open(&scratch.0, Some("test")).expect("again");
        fence_holds(&mut again, Slot::A, id(9), &DEADLINES)
            .await
            .expect("still fenced");
        let by_slot = fence_slot(
            &mut again,
            Fenced {
                slot: Slot::A,
                activation: old.activation,
            },
            Slot::B,
            id(9),
            None,
            &DEADLINES,
        )
        .await
        .expect("taken as it is");
        assert_eq!(by_slot, receipt);
    }
}
