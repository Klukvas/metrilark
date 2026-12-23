//! Provider fencing of the old writer (ADR-0001 §4 step 3, §4а): before the
//! candidate is promoted, the old writer's node is cut off — Tang on the
//! other node refuses its IP (after a reboot it cannot unlock LUKS), 443 is
//! closed in the provider firewall, its WireGuard peer is removed and its
//! `ingest.` A record withdrawn — and the provider's own readback proves it
//! for this operation. Power-off is best effort ("if it responds") and no
//! part of the proof. Only that readback yields the [`FenceReceipt`] the
//! local promote actor requires; a request the provider accepted but cannot
//! show is not a fence. SQL cannot prove a hardware fence and is not asked.
//!
//! A fenced node stays fenced until its rejoin readmits it. The rejoin
//! opens it for its rebuild (powered on, every cut left in place) under its
//! own operation, taking the fence of the failover that retired it as it
//! is; admits a rebuild WireGuard peer (the reinstalled node's new key, the
//! old one still revoked, the replication port of the active writer only)
//! for the base backup; and after the register readmits the node as a
//! standby: Tang and the journal network back, the tags cleared, so the
//! next failover fences it under its own operation. Ingress and DNS stay
//! withdrawn: a standby serves neither.
//!
//! Every fact is read where it lives, never inferred from a request the
//! provider accepted (review of S19b): see [`Fact`].

use std::future::Future;

use super::{Deadlines, Stopped};
use crate::restore::core::host_record::{HostRecord, Slot, State};
use crate::restore::core::promote_actor::FenceReceipt;
use uuid::Uuid;

/// One fact of a node's fence and where the adapter reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    /// Tang on the surviving node refuses this node's IP: read on the
    /// surviving node (its firewall rule for the Tang port), never from
    /// the provider API.
    TangClosed,
    /// 443 of this node closed: read from the provider firewall's rules.
    IngressClosed,
    /// No long-term WireGuard peer of this node: read from the peer list of
    /// the surviving node (`wg show`). The rebuild peer, firewalled to the
    /// replication port, is not a long-term peer and leaves this true; only
    /// the readmit, which makes the reinstalled key the long-term peer,
    /// clears it (review of S19c, 4).
    WireguardRemoved,
    /// This node's `ingest.` A record absent: read from the DNS zone.
    DnsWithdrawn,
    /// Power state from the provider API; shown, never required.
    PoweredOff,
}

/// The operations that hold a node, kept by the adapter in the operator's
/// state directory (the provider has no such field).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FenceTags {
    pub operation: Option<Uuid>,
    pub rebuild: Option<Uuid>,
}

/// The reinstalled node's WireGuard peer, read on the active writer's node:
/// first the rebuild peer, then, after the readmit, its long-term peer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RebuildPeer {
    /// The rejoin that admitted it as the rebuild peer; `None`: none.
    pub operation: Option<Uuid>,
    /// The key is the one the reinstalled node generated.
    pub new_key: bool,
    /// The node's old key is not among the peers.
    pub old_key_absent: bool,
    /// The firewall lets it reach the replication port only.
    pub replication_only: bool,
    /// The new key is the node's long-term peer (readmitted).
    pub long_term: bool,
}

impl RebuildPeer {
    fn admitted_for(&self, operation: Uuid) -> bool {
        self.operation == Some(operation)
            && self.new_key
            && self.old_key_absent
            && self.replication_only
            && !self.long_term
    }

    /// The reinstalled key, and no other, is the node's long-term peer.
    fn readmitted(&self) -> bool {
        self.operation.is_none()
            && self.new_key
            && self.old_key_absent
            && self.long_term
            && !self.replication_only
    }
}

/// The node of a slot as read back, fact by fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeFence {
    pub slot: Slot,
    pub tang_closed: bool,
    pub ingress_closed: bool,
    pub wireguard_removed: bool,
    pub dns_withdrawn: bool,
    /// Reported, never required: the provider may not reach a dead node.
    pub powered_off: bool,
    /// The operation the fence is recorded under; `None` unfenced.
    pub operation: Option<Uuid>,
    /// The rejoin that opened the fenced node for its rebuild.
    pub rebuild: Option<Uuid>,
}

impl NodeFence {
    fn cut_off(&self) -> bool {
        self.tang_closed && self.ingress_closed && self.wireguard_removed && self.dns_withdrawn
    }

    /// Fenced, by one of the `accepted` operations.
    fn holds_for(&self, slot: Slot, accepted: &[Uuid]) -> bool {
        self.slot == slot
            && self.cut_off()
            && self
                .operation
                .is_some_and(|operation| accepted.contains(&operation))
    }

    /// A standby regains Tang and the journal network. Public traffic
    /// stays off until a separate decision opens ingress and restores DNS.
    fn readmitted(&self) -> bool {
        self.ingress_closed
            && self.dns_withdrawn
            && !self.tang_closed
            && !self.wireguard_removed
            && self.operation.is_none()
            && self.rebuild.is_none()
    }
}

/// Why the provider gave no answer to rely on. Static codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// Timeout, rate limit, 5xx: nothing is known about the node.
    Unavailable(&'static str),
    /// The provider refused the request.
    Refused(&'static str),
}

/// The provider, the surviving node and the DNS zone of the two journal
/// nodes; the adapter maps a slot to its server and keeps the credentials
/// (O-1/O-9). Requests only ask; every verdict comes from the reads. Each
/// call is bounded by [`Deadlines`] here, not by the adapter.
pub trait ProviderFence {
    fn read_fact(
        &mut self,
        slot: Slot,
        fact: Fact,
    ) -> impl Future<Output = Result<bool, ProviderError>> + Send;
    fn read_tags(
        &mut self,
        slot: Slot,
    ) -> impl Future<Output = Result<FenceTags, ProviderError>> + Send;
    fn read_rebuild_peer(
        &mut self,
        slot: Slot,
    ) -> impl Future<Output = Result<RebuildPeer, ProviderError>> + Send;
    /// Cut the slot's node off (Tang, firewall, WireGuard, DNS), power it
    /// off if it answers, tagged with the operation.
    fn fence(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
    /// Power the fenced node on for its rebuild, every cut left in place.
    fn open_for_rebuild(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
    /// Add the reinstalled node's new key as a peer of the active writer,
    /// firewalled to its replication port; the old key stays revoked.
    fn admit_rebuild_peer(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
    /// After the register: Tang and the journal network back (the rebuild
    /// peer becomes the node's peer), the tags cleared.
    fn readmit(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
}

/// Fences the node of `writer`, the host record of the old writer, for
/// `operation`, never `keep` (the candidate or the active slot). A fence
/// already in place for `operation` or for `fenced_by` (the failover that
/// activated the current writer) is taken as it is, without a call.
pub async fn fence_writer(
    provider: &mut impl ProviderFence,
    writer: &HostRecord,
    keep: Slot,
    operation: Uuid,
    fenced_by: Option<Uuid>,
    deadlines: &Deadlines,
) -> Result<FenceReceipt, Stopped> {
    if writer.slot == keep {
        return Err(Stopped::Closed("fence_target_is_kept"));
    }
    if !matches!(writer.state, State::Active | State::Retired) {
        return Err(Stopped::Closed("fence_target_not_a_writer"));
    }
    let target = Fenced {
        slot: writer.slot,
        activation: writer.activation,
    };
    fence_slot(provider, target, keep, operation, fenced_by, deadlines).await
}

/// The old writer to fence when its host record is out of reach (decision
/// D7): a failover fences a dead node, so the slot and the activation it
/// served come from the journal's `Meta` on the candidate replica, never
/// from a record made up for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fenced {
    pub slot: Slot,
    pub activation: Uuid,
}

/// [`fence_writer`] by slot and activation (D7).
pub async fn fence_slot(
    provider: &mut impl ProviderFence,
    writer: Fenced,
    keep: Slot,
    operation: Uuid,
    fenced_by: Option<Uuid>,
    deadlines: &Deadlines,
) -> Result<FenceReceipt, Stopped> {
    if writer.slot == keep {
        return Err(Stopped::Closed("fence_target_is_kept"));
    }
    let accepted: Vec<Uuid> = std::iter::once(operation).chain(fenced_by).collect();
    let before = readback(provider, writer.slot, deadlines).await?;
    let node = if before.holds_for(writer.slot, &accepted) {
        before
    } else {
        if before
            .operation
            .is_some_and(|other| !accepted.contains(&other))
        {
            return Err(Stopped::Closed("fenced_by_another_operation"));
        }
        let requested = within(
            deadlines.provider_call,
            provider.fence(writer.slot, operation),
        )
        .await;
        // A request that ran out of time may still have landed: read back.
        let after = readback(provider, writer.slot, deadlines).await?;
        match requested {
            _ if after.holds_for(writer.slot, &accepted) => after,
            Err(timeout) => return Err(timeout),
            Ok(()) => return Err(Stopped::Closed("fence_unproven")),
        }
    };
    Ok(FenceReceipt {
        operation: node.operation.unwrap_or(operation),
        fenced_slot: writer.slot,
        fenced_activation: writer.activation,
    })
}

/// Opens the fenced node of `slot` for the rebuild of `operation`; the
/// fence must still hold, by `operation` or by `fenced_by`.
pub async fn open_rebuild(
    provider: &mut impl ProviderFence,
    slot: Slot,
    operation: Uuid,
    fenced_by: Option<Uuid>,
    deadlines: &Deadlines,
) -> Result<(), Stopped> {
    let accepted: Vec<Uuid> = std::iter::once(operation).chain(fenced_by).collect();
    let before = readback(provider, slot, deadlines).await?;
    if !before.holds_for(slot, &accepted) {
        return Err(Stopped::Closed("fence_lost"));
    }
    match before.rebuild {
        Some(opened) if opened == operation => return Ok(()),
        Some(_) => return Err(Stopped::Closed("rebuild_opened_by_another_operation")),
        None => {}
    }
    let requested = within(
        deadlines.provider_call,
        provider.open_for_rebuild(slot, operation),
    )
    .await;
    let after = readback(provider, slot, deadlines).await?;
    if !after.holds_for(slot, &accepted) {
        return Err(Stopped::Closed("fence_lost"));
    }
    match requested {
        _ if after.rebuild == Some(operation) => Ok(()),
        Err(timeout) => Err(timeout),
        Ok(()) => Err(Stopped::Closed("rebuild_open_unproven")),
    }
}

/// Admits the rebuild peer of the opened node for `operation`, after its
/// reinstall and before the base backup.
pub async fn admit_peer(
    provider: &mut impl ProviderFence,
    slot: Slot,
    operation: Uuid,
    deadlines: &Deadlines,
) -> Result<(), Stopped> {
    let node = readback(provider, slot, deadlines).await?;
    if node.rebuild != Some(operation) || !node.cut_off() {
        return Err(Stopped::Closed("rebuild_not_open"));
    }
    let peer = read(deadlines, provider.read_rebuild_peer(slot)).await?;
    if peer.admitted_for(operation) {
        return Ok(());
    }
    if peer.operation.is_some_and(|other| other != operation) {
        return Err(Stopped::Closed("rebuild_peer_of_another_operation"));
    }
    let requested = within(
        deadlines.provider_call,
        provider.admit_rebuild_peer(slot, operation),
    )
    .await;
    let peer = read(deadlines, provider.read_rebuild_peer(slot)).await?;
    match requested {
        _ if peer.admitted_for(operation) => Ok(()),
        Err(timeout) => Err(timeout),
        Ok(()) => Err(Stopped::Closed("rebuild_peer_unproven")),
    }
}

/// Readmits the registered node of `slot` as a standby after the rejoin
/// `operation`; idempotent.
pub async fn readmit_node(
    provider: &mut impl ProviderFence,
    slot: Slot,
    operation: Uuid,
    deadlines: &Deadlines,
) -> Result<(), Stopped> {
    let before = readback(provider, slot, deadlines).await?;
    if before.readmitted() {
        let peer = read(deadlines, provider.read_rebuild_peer(slot)).await?;
        return if peer.readmitted() {
            Ok(())
        } else {
            Err(Stopped::Closed("readmitted_with_another_key"))
        };
    }
    if before.rebuild != Some(operation) {
        return Err(Stopped::Closed("rebuild_not_open"));
    }
    let requested = within(deadlines.provider_call, provider.readmit(slot, operation)).await;
    let after = readback(provider, slot, deadlines).await?;
    let peer = read(deadlines, provider.read_rebuild_peer(slot)).await?;
    match requested {
        _ if after.readmitted() && peer.readmitted() => Ok(()),
        Err(timeout) => Err(timeout),
        Ok(()) => Err(Stopped::Closed("readmit_unproven")),
    }
}

/// The fence of `operation` on `slot` still holds (before admission).
pub async fn fence_holds(
    provider: &mut impl ProviderFence,
    slot: Slot,
    operation: Uuid,
    deadlines: &Deadlines,
) -> Result<(), Stopped> {
    let node = readback(provider, slot, deadlines).await?;
    if node.holds_for(slot, &[operation]) {
        Ok(())
    } else {
        Err(Stopped::Closed("fence_lost"))
    }
}

/// The node, every fact read on its own.
async fn readback(
    provider: &mut impl ProviderFence,
    slot: Slot,
    deadlines: &Deadlines,
) -> Result<NodeFence, Stopped> {
    let mut fact = async |fact| read(deadlines, provider.read_fact(slot, fact)).await;
    let tang_closed = fact(Fact::TangClosed).await?;
    let ingress_closed = fact(Fact::IngressClosed).await?;
    let wireguard_removed = fact(Fact::WireguardRemoved).await?;
    let dns_withdrawn = fact(Fact::DnsWithdrawn).await?;
    let powered_off = fact(Fact::PoweredOff).await?;
    let tags = read(deadlines, provider.read_tags(slot)).await?;
    Ok(NodeFence {
        slot,
        tang_closed,
        ingress_closed,
        wireguard_removed,
        dns_withdrawn,
        powered_off,
        operation: tags.operation,
        rebuild: tags.rebuild,
    })
}

async fn read<T>(
    deadlines: &Deadlines,
    call: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, Stopped> {
    tokio::time::timeout(deadlines.readback, call)
        .await
        .map_err(|_| Stopped::Retry("provider_readback_timeout"))?
        .map_err(stopped)
}

async fn within(
    deadline: std::time::Duration,
    call: impl Future<Output = Result<(), ProviderError>>,
) -> Result<(), Stopped> {
    tokio::time::timeout(deadline, call)
        .await
        .map_err(|_| Stopped::Retry("provider_call_timeout"))?
        .map_err(stopped)
}

fn stopped(error: ProviderError) -> Stopped {
    match error {
        ProviderError::Unavailable(code) => Stopped::Retry(code),
        ProviderError::Refused(code) => Stopped::Closed(code),
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
