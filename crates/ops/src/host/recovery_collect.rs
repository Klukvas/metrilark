//! First pair on the registered node. The service order has no CP counts,
//! exclusions, worker credentials or precomputed scope. Only commitments
//! leave the actor after an exact reread of the published files.
use super::{
    Activation, Closed, Endpoint, HoursJob, HoursSource, Input, LiveCheckpoint, Manifest,
    Operation, Phase, Proof, ResultPin, SeedStore, Step, storage,
};
use crate::restore::{
    services::inventory::Order,
    verify::ledger::transport::{LiveReplay, capture_pair},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::host::recovery) struct Collection {
    binding: [u8; 32],
    scope: [u8; 32],
    manifest: [u8; 32],
    proof: Proof,
}

impl HoursJob {
    fn collection_digest(
        &self,
        op: &Operation,
        scope: [u8; 32],
        manifest: [u8; 32],
        proof: &Proof,
    ) -> Result<[u8; 32], Closed> {
        let mut hash = Sha256::new().chain_update(b"metrilark-first-inventory-v1\0");
        serde_json::to_writer(&mut hash, &(op, self, scope, manifest, proof))
            .map_err(|_| Closed::Envelope)?;
        Ok(hash.finalize().into())
    }

    pub(in crate::host::recovery) fn validate_collection(
        &self,
        op: &Operation,
        value: &Collection,
    ) -> Result<LiveCheckpoint, Closed> {
        if !matches!(self.inventory, Input::Collect { .. })
            || self.prior.is_some()
            || self.compares()
            || value.manifest == [0; 32]
            || value.scope == [0; 32]
            || value.binding
                != self.collection_digest(op, value.scope, value.manifest, &value.proof)?
        {
            return Err(Closed::Conflict);
        }
        LiveCheckpoint::resume(
            value.proof.checkpoint.as_bytes(),
            value.proof.pin,
            op,
            self.exposure,
            self.status,
            value.scope,
        )
    }

    pub(super) async fn collect(
        &self,
        op: &Operation,
        store: &SeedStore,
        order: &Order,
    ) -> Result<ResultPin, Closed> {
        let activation = Activation::direct(store, Phase::Verify).await?;
        let (input, peers) =
            Box::pin(order.start(store, op, self.exposure, self.status, activation, None)).await?;
        let scope = input.scope_pin;
        let manifest = Manifest::take(&input, op, self.status)?;
        let bytes = manifest.bytes()?;
        let pin = manifest.pin()?;
        store.reserve_hours_manifest(op, self.exposure, &bytes)?;
        let mut supplied = Some(peers);
        let receipt = capture_pair(
            store,
            &input,
            input.required_cut,
            Some(|_, _| std::future::ready(supplied.take().ok_or(Closed::Conflict))),
        )
        .await?;
        if supplied.is_some() || store.read_hours_manifest(op, self.exposure, pin)? != bytes {
            return Err(Closed::Conflict);
        }
        let checkpoint = LiveReplay {
            operation: op,
            exposure: self.exposure,
            status_pin: self.status,
            receipt: &receipt,
        }
        .checkpoint(store, input)?;
        let proof = Proof::encode(&checkpoint)?;
        Ok(ResultPin::Collected {
            receipt: Box::new(Collection {
                binding: self.collection_digest(op, scope, pin, &proof)?,
                manifest: pin,
                scope,
                proof,
            }),
        })
    }

    /// Re-open the original pair before asking the two services to read
    /// independently. No reservation or publication is allowed on this path.
    pub(super) async fn recheck(
        &self,
        op: &Operation,
        store: &SeedStore,
        prior: &LiveCheckpoint,
        inventory: crate::restore::verify::ledger::transport::Inventory,
    ) -> Result<(), Closed> {
        let order = Order {
            reservation: self.recheck_nonce().ok_or(Closed::Provenance)?,
            archive: inventory.archive_digests.clone(),
            organizations: inventory.organizations.clone(),
        };
        let replay = LiveReplay {
            operation: op,
            exposure: self.exposure,
            status_pin: self.status,
            receipt: prior.pair(),
        };
        replay.check_files(store, inventory)?;
        let activation = Activation::direct(store, Phase::Verify).await?;
        let (current, peers) = Box::pin(order.start(
            store,
            op,
            self.exposure,
            self.status,
            activation,
            Some(prior.pair()),
        ))
        .await?;
        if current.scope_pin != self.scope()
            || Manifest::take(&current, op, self.status)?.pin()? != self.manifest_pin()?
        {
            return Err(Closed::SourceChanged);
        }
        store.recheck_verification(prior.pair(), peers).await?;
        replay.check_files(store, current)
    }

    pub(crate) async fn collect_on(
        source: &HoursSource,
        order: Order,
        endpoint: Endpoint<'_>,
    ) -> Result<(LiveCheckpoint, [u8; 32], [u8; 32]), Closed> {
        if source.volume.is_nil() || source.scope != [0; 32] {
            return Err(Closed::Provenance);
        }
        let job = Self {
            exposure: source.exposure,
            status: source.status,
            inventory: Input::Collect {
                order: Box::new(order),
            },
            prior: None,
            comparison: None,
        };
        let op = &source.operation;
        job.kind(op)?;
        let step = Step::Hours {
            job: Box::new(job.clone()),
        };
        let ResultPin::Collected { receipt } =
            Box::pin(storage::invoke(endpoint, op, step, Some(source.volume))).await?
        else {
            return Err(Closed::Conflict);
        };
        Ok((
            job.validate_collection(op, &receipt)?,
            receipt.scope,
            receipt.manifest,
        ))
    }
}

#[cfg(test)]
#[path = "recovery_collect_tests.rs"]
mod tests;
