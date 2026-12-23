//! Reconfirm the actor's original status on an authenticated sampler
//! connection. Never issue a replacement baseline on retry.
use super::{
    Activation, ArtifactKind, Binding, Challenge, Closed, Cursor, DEADLINE, Operation, SeedStore,
    UnixStream, Uuid, WindowConsistency, frame, timeout,
};
use metrilark_ingestion::budget_sampler::seed::{LiveBaseline, OrganizationScope};
use metrilark_metering::{NotApplicable, OriginIdentity};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::io::AsyncWriteExt;

pub(super) mod hours;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    version: u8,
    nonce: Uuid,
    binding: Binding,
    cut: Cursor,
    status: Uuid,
    checkpoint: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Answer {
    version: u8,
    nonce: Uuid,
    operation: Uuid,
    status: Uuid,
    cut: Cursor,
}

impl Check {
    pub(super) fn baseline(&self, binding: &Binding) -> Result<LiveBaseline, Closed> {
        binding.validate()?;
        self.cut.validate()?;
        if self.version != 1
            || self.nonce.is_nil()
            || self.status.is_nil()
            || &self.binding != binding
            || binding.kind != ArtifactKind::SeedSource
            || binding.scope.organization != OrganizationScope::All
            || binding.target.epoch != 1
            || self.cut.origin != binding.target
            || self.cut.position.is_none_or(|p| p.txid > i64::MAX as u64)
        {
            return Err(Closed::Provenance);
        }
        let baseline = LiveBaseline::resume(
            self.checkpoint.as_bytes(),
            binding.operation_id,
            binding.target,
            self.status,
        )?;
        if !baseline.first_generation_at(self.cut) {
            return Err(Closed::Coverage);
        }
        Ok(baseline)
    }

    pub(super) fn expected(&self) -> WindowConsistency {
        let target = self.binding.target;
        WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: self.binding.operation_id,
            status_receipt_id: self.status,
            active: OriginIdentity {
                dataset_id: target.dataset_id,
                activation_id: target.activation_id,
                epoch: target.epoch,
            },
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: metrilark_metering::OrganizationScope::All,
        })
    }

    fn answer(&self) -> Answer {
        Answer {
            version: self.version,
            nonce: self.nonce,
            operation: self.binding.operation_id,
            status: self.status,
            cut: self.cut,
        }
    }

    async fn receive(&self, mut socket: UnixStream) -> Result<(), Closed> {
        socket.shutdown().await.map_err(|_| Closed::Session)?;
        let reply: Answer = frame::read(&mut socket).await?;
        frame::end(&mut socket).await?;
        if reply != self.answer() {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

fn prepare(
    store: &SeedStore,
    op: &Operation,
    pin: Uuid,
    status: &WindowConsistency,
) -> Result<Check, Closed> {
    let check = baseline_check(store, op, pin)?;
    if check.expected() != *status {
        return Err(Closed::Conflict);
    }
    Ok(check)
}

pub(super) fn baseline_check(
    store: &SeedStore,
    op: &Operation,
    pin: Uuid,
) -> Result<Check, Closed> {
    op.validate()?;
    let binding = op.binding(ArtifactKind::SeedSource);
    let check = Check {
        version: 1,
        nonce: Uuid::new_v4(),
        binding: binding.clone(),
        cut: op.source.frozen_cut,
        status: pin,
        checkpoint: store
            .read_live(op.operation_id, op.target, pin)?
            .checkpoint()?,
    };
    check.baseline(&binding)?;
    Ok(check)
}

/// Called by the actor. Activation authenticates the launched service's
/// PID, UID, role and operation before sending any checkpoint bytes.
pub(crate) async fn confirm_live_window(
    store: &SeedStore,
    op: &Operation,
    pin: Uuid,
    status: &WindowConsistency,
    activation: Activation,
) -> Result<(), Closed> {
    let check = prepare(store, op, pin, status)?;
    timeout(DEADLINE, async {
        let command = Challenge::ConfirmWindow {
            check: Box::new(check.clone()),
        };
        let (_, socket) = command.one(activation, &check.binding).await?;
        check.receive(socket).await
    })
    .await
    .map_err(|_| Closed::Session)??;
    if store
        .read_live(op.operation_id, op.target, pin)?
        .checkpoint()?
        != check.checkpoint
    {
        return Err(Closed::Conflict);
    }
    Ok(())
}

/// Only the checked journal-confirm service owns the database connection.
pub(super) async fn answer(
    mut socket: UnixStream,
    sampler: &PgPool,
    binding: &Binding,
    check: Check,
) -> Result<(), Closed> {
    let baseline = check.baseline(binding)?;
    timeout(DEADLINE, async {
        frame::end(&mut socket).await?;
        let actual = baseline
            .confirm(
                &sampler.connect_options(),
                binding.operation_id,
                binding.target,
                check.status,
            )
            .await?;
        if actual != check.expected() {
            return Err(Closed::SourceChanged);
        }
        frame::write(&mut socket, &check.answer()).await?;
        socket.shutdown().await.map_err(|_| Closed::Session)
    })
    .await
    .map_err(|_| Closed::Session)?
}

#[cfg(test)]
mod tests;
