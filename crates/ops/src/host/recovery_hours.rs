//! Authenticated first-generation pair capture and readback. Ordinary
//! retries start only the status service. A verification attempt requests
//! both producers again without replacing the original audit record.
use super::{
    Closed, Endpoint, Plan, storage,
    wire::{Intent, ResultPin, Step},
};
use crate::restore::{
    cp_failover::ledger_gap::HoursSource,
    services,
    verify::ledger::transport::{Inventory, LiveCheckpoint},
};
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Operation,
    sink_actor::{
        SeedStore,
        gap::ReceiptRef,
        launch::{Activation, Phase},
    },
};
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;
use uuid::Uuid;

#[path = "recovery_collect.rs"]
mod collect;
#[path = "recovery_inventory.rs"]
mod inventory;
pub(super) use collect::Collection;
use inventory::Manifest;
#[path = "recovery_compare.rs"]
mod compare;
pub(super) use compare::Reply;
pub(crate) use compare::Summary;
pub(in crate::host::recovery) use compare::launch;
pub use compare::worker;

#[cfg(test)]
#[path = "recovery_hours_tests.rs"]
mod tests;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    checkpoint: String,
    pin: ReceiptRef,
}

impl Proof {
    fn encode(confirmed: &LiveCheckpoint) -> Result<Self, Closed> {
        let (bytes, pin) = confirmed.encode()?;
        Ok(Self {
            checkpoint: String::from_utf8(bytes).map_err(|_| Closed::Envelope)?,
            pin,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HoursJob {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comparison: Option<Box<compare::Check>>,
    exposure: ReceiptRef,
    status: Uuid,
    inventory: Input,
    #[serde(deserialize_with = "Option::deserialize")]
    prior: Option<Proof>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Input {
    Collect {
        order: Box<services::inventory::Order>,
    },
    First {
        manifest: Box<Manifest>,
    },
    Stored {
        scope: [u8; 32],
        pin: [u8; 32],
    },
}

impl HoursJob {
    pub(crate) fn new(
        source: &HoursSource,
        input: &Inventory,
        prior: Option<&LiveCheckpoint>,
    ) -> Result<Self, Closed> {
        if source.volume.is_nil() || source.scope != input.scope_pin {
            return Err(Closed::Provenance);
        }
        let manifest = Manifest::take(input, &source.operation, source.status)?;
        if let Some(prior) = prior {
            return Self::reopen(source, manifest.pin()?, prior);
        }
        let job = Self {
            exposure: source.exposure,
            status: source.status,
            inventory: Input::First {
                manifest: Box::new(manifest),
            },
            prior: None,
            comparison: None,
        };
        job.kind(&source.operation)?;
        Ok(job)
    }

    pub(crate) fn reopen(
        source: &HoursSource,
        pin: [u8; 32],
        prior: &LiveCheckpoint,
    ) -> Result<Self, Closed> {
        if source.volume.is_nil() {
            return Err(Closed::Provenance);
        }
        let job = Self {
            exposure: source.exposure,
            status: source.status,
            inventory: Input::Stored {
                scope: source.scope,
                pin,
            },
            prior: Some(Proof::encode(prior)?),
            comparison: None,
        };
        job.kind(&source.operation)?;
        Ok(job)
    }

    fn scope(&self) -> [u8; 32] {
        match &self.inventory {
            Input::First { manifest } => manifest.scope,
            Input::Collect { .. } => [0; 32],
            Input::Stored { scope, .. } => *scope,
        }
    }

    pub(crate) fn manifest_pin(&self) -> Result<[u8; 32], Closed> {
        match (&self.inventory, &self.prior) {
            (Input::First { manifest }, None) => manifest.pin(),
            (Input::Stored { pin, .. }, Some(_)) if *pin != [0; 32] => Ok(*pin),
            _ => Err(Closed::Conflict),
        }
    }

    pub(super) fn compares(&self) -> bool {
        self.comparison.is_some()
    }

    pub(super) fn kind(&self, op: &Operation) -> Result<ArtifactKind, Closed> {
        if let Input::Collect { order } = &self.inventory {
            if self.prior.is_some() || self.compares() {
                return Err(Closed::Conflict);
            }
            order.check(op)?;
        } else {
            self.manifest_pin()?;
        }
        if let Some(check) = self.comparison.as_ref() {
            if self.prior.is_none() {
                return Err(Closed::Conflict);
            }
            check.validate()?;
        }
        if self.exposure.id.is_nil()
            || self.exposure.sha256 == [0; 32]
            || op.live_window_reference(op.source.frozen_cut)? != Some(self.status)
        {
            return Err(Closed::Provenance);
        }
        if let Some(prior) = &self.prior {
            self.validate(op, prior)?;
            Ok(if self.recheck_nonce().is_some() {
                ArtifactKind::SeedVerification
            } else {
                ArtifactKind::SeedSource
            })
        } else {
            Ok(ArtifactKind::SeedVerification)
        }
    }

    pub(super) fn intent(&self) -> Intent {
        if self.recheck_nonce().is_some() {
            Intent::RecheckHours
        } else if self.prior.is_some() {
            Intent::ConfirmHours
        } else {
            Intent::CaptureHours
        }
    }

    pub(super) fn plan(&self) -> Plan {
        if self.prior.is_some() && self.recheck_nonce().is_none() {
            Plan::ConfirmOnly
        } else {
            Plan::Verify
        }
    }

    pub(super) fn validate(&self, op: &Operation, proof: &Proof) -> Result<LiveCheckpoint, Closed> {
        if self
            .prior
            .as_ref()
            .is_some_and(|expected| expected != proof)
        {
            return Err(Closed::Conflict);
        }
        LiveCheckpoint::resume(
            proof.checkpoint.as_bytes(),
            proof.pin,
            op,
            self.exposure,
            self.status,
            self.scope(),
        )
    }

    pub(super) async fn execute(
        &self,
        op: &Operation,
        store: &SeedStore,
        socket: &mut UnixStream,
    ) -> Result<ResultPin, Closed> {
        self.kind(op)?;
        if let Input::Collect { order } = &self.inventory {
            storage::request(socket, self.intent()).await?;
            return Box::pin(self.collect(op, store, order)).await;
        }
        let pin = self.manifest_pin()?;
        if let Input::First { manifest } = &self.inventory {
            store.reserve_hours_manifest(op, self.exposure, &manifest.bytes()?)?;
        }
        let read = || store.read_hours_manifest(op, self.exposure, pin);
        let bytes = read()?;
        let manifest = Manifest::decode(&bytes, self.scope())?;
        let inventory = manifest.inventory(op, self.status)?;
        storage::request(socket, self.intent()).await?;
        let mut answer = None;
        let proof = if let Some(prior) = &self.prior {
            let saved = self.validate(op, prior)?;
            if self.recheck_nonce().is_some() {
                Box::pin(self.recheck(op, store, &saved, inventory)).await?;
            } else {
                let activation = Activation::direct(store, Phase::Confirm).await?;
                Box::pin(saved.read(store, inventory, activation)).await?;
            }
            if self.compares() && !self.closing() {
                answer = Some(Box::pin(self.exchange(op, &manifest, &saved, store)).await?);
            }
            prior.clone()
        } else {
            let activation = Activation::direct(store, Phase::Verify).await?;
            let saved = Box::pin(services::capture_live_pair(
                store,
                op,
                self.exposure,
                self.status,
                inventory,
                activation,
            ))
            .await?;
            Proof::encode(&saved)?
        };
        if read()? != bytes {
            return Err(Closed::Conflict);
        }
        if self.closing() {
            return Ok(ResultPin::Rechecked {
                proof: Box::new(proof),
                challenge: self.challenge(op)?,
            });
        }
        if let Some(reply) = answer {
            return Ok(ResultPin::Compared {
                proof: Box::new(proof),
                reply: Box::new(reply),
            });
        }
        Ok(ResultPin::Hours {
            proof: Box::new(proof),
        })
    }

    pub(crate) async fn run(
        self,
        endpoint: Endpoint<'_>,
        source: &HoursSource,
    ) -> Result<LiveCheckpoint, Closed> {
        let step = Step::Hours {
            job: Box::new(self.clone()),
        };
        let ResultPin::Hours { proof } = Box::pin(storage::invoke(
            endpoint,
            &source.operation,
            step,
            Some(source.volume),
        ))
        .await?
        else {
            return Err(Closed::Conflict);
        };
        self.validate(&source.operation, &proof)
    }
}
