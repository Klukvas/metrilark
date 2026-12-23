//! Actor-side calls for the four supervised recovery sessions. The
//! supervisor receives only the phase and scope. The challenge travels
//! directly over the already authenticated local service connection.
//! Each producer uses its own credentials, never the operator's pool.
use super::{
    core::{adjudication::Position, hourly_evidence::HeldSource},
    cp_restore::ledger::held::{self, BeforeArchive, WorkerRequest},
    journal::exposure::ExposureSnapshot,
    verify::ledger::transport::{self, Inventory},
};
use metrilark_ingestion::budget_sampler::SESSION_USER;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Binding, Closed, Cursor, LedgerRow, Operation, Receipt, SeedControlPlane,
    sink_actor::{
        SeedStore, certified, confirmation,
        launch::{Activation, Channel, Peer, Phase, Plan, Program, Service},
        verification::Producers,
    },
};
use metrilark_metering::{HourlyEvidenceRequest, OrganizationScope, WindowConsistency};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::time::Duration;
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

pub mod profile;

pub(crate) mod frame;
pub(crate) mod inventory;
mod live_window;
pub(crate) mod retained;
mod retained_channel;
pub(crate) use live_window::confirm_live_window;
pub use live_window::hours::{capture_live_pair, journal_live_hours};
pub(super) use retained::retained_pin;
pub use retained::{capture_retained_source, reopen_retained_source};
pub use retained_channel::{RetainedActor, RetainedListener, RetainedReader};
const DEADLINE: Duration = Duration::from_secs(30);

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Challenge {
    Source {
        operation: Box<Operation>,
    },
    Confirm {
        operation: Box<Operation>,
        source: Box<Receipt>,
    },
    ConfirmWindow {
        check: Box<live_window::Check>,
    },
    Gap {
        request: Box<WorkerRequest>,
    },
    Verify {
        cut: Cursor,
    },
    Inventory {
        request: inventory::Range,
    },
    VerifyLive {
        request: Box<live_window::hours::Request>,
    },
}

fn position(cut: Cursor) -> Option<Position> {
    cut.position.map(|p| Position {
        txid: p.txid,
        seq: p.seq,
    })
}

fn active_request(binding: &Binding) -> HourlyEvidenceRequest {
    HourlyEvidenceRequest {
        operation_id: binding.operation_id,
        dataset_id: binding.target.dataset_id,
        activation_id: binding.target.activation_id,
        epoch: binding.target.epoch,
        from_hour: binding.scope.from_hour,
        to_hour: binding.scope.to_hour,
        organization_scope: OrganizationScope::All,
    }
}

impl Challenge {
    fn check(&self, binding: &Binding, phase: Phase) -> Result<(), Closed> {
        binding.validate()?;
        let expected = match (self, phase) {
            (Self::Source { operation }, Phase::Source) => {
                operation.validate()?;
                operation.binding(ArtifactKind::SeedSource)
            }
            (Self::Confirm { operation, source }, Phase::Confirm) => {
                operation.validate()?;
                if source.envelope.binding != *binding
                    || source.receipt_id.is_nil()
                    || source.envelope.sha256 == [0; 32]
                {
                    return Err(Closed::Provenance);
                }
                operation.binding(ArtifactKind::SeedSource)
            }
            (Self::ConfirmWindow { check }, Phase::Confirm) => {
                check.baseline(binding)?;
                binding.clone()
            }
            (Self::Gap { request }, Phase::Gap) => {
                request.original.operation.validate()?;
                if request.header.binding != *binding
                    || request.original.pin()? != request.header.exposure
                {
                    return Err(Closed::Provenance);
                }
                request
                    .original
                    .operation
                    .binding(ArtifactKind::SeedGapActuals)
            }
            (Self::Verify { cut }, Phase::Verify) => {
                let (expected, cursor) =
                    transport::challenge(&active_request(binding), position(*cut))?;
                if cursor != *cut {
                    return Err(Closed::Provenance);
                }
                expected
            }
            (Self::Inventory { request }, Phase::Verify) => {
                request.check(binding)?;
                binding.clone()
            }
            (Self::VerifyLive { request }, Phase::Verify) => {
                request.validate(binding)?;
                binding.clone()
            }
            _ => return Err(Closed::Session),
        };
        if expected != *binding {
            return Err(Closed::Scope);
        }
        Ok(())
    }

    async fn send(&self, socket: &mut UnixStream) -> Result<(), Closed> {
        timeout(DEADLINE, frame::write(socket, self))
            .await
            .map_err(|_| Closed::Session)?
    }

    async fn read(
        socket: &mut UnixStream,
        binding: &Binding,
        phase: Phase,
    ) -> Result<Self, Closed> {
        // Read exactly the challenge. Source capture continues with an
        // independent worker header and the actor's framed seed protocol.
        let value: Self = frame::read(socket).await?;
        value.check(binding, phase)?;
        Ok(value)
    }

    async fn receive(
        channel: Channel,
        role: Service,
    ) -> Result<(Self, Binding, UnixStream), Closed> {
        let (binding, phase, mut socket) = channel.into_parts(role)?;
        let command = timeout(DEADLINE, Self::read(&mut socket, &binding, phase))
            .await
            .map_err(|_| Closed::Session)??;
        Ok((command, binding, socket))
    }

    async fn pair(self, activation: Activation, binding: &Binding) -> Result<Producers, Closed> {
        let mut peers = activation.pair(binding).await?;
        tokio::try_join!(
            self.send(&mut peers.worker.1),
            self.send(&mut peers.journal.1)
        )?;
        Ok(peers)
    }

    async fn one(self, activation: Activation, binding: &Binding) -> Result<Peer, Closed> {
        let mut peer = activation.single(binding).await?;
        self.send(&mut peer.1).await?;
        Ok(peer)
    }
}

/// A replay omits the two source producers. The fresh status reader
/// must still confirm that the journal transaction actually committed.
pub async fn before_archive(
    store: &SeedStore,
    op: &Operation,
    journal: &ExposureSnapshot,
    exposure_id: Uuid,
    source: Option<Activation>,
    confirm: Activation,
) -> Result<BeforeArchive, Closed> {
    if source.is_some() != (store.source_plan(op)? == Plan::BeforeArchive) {
        return Err(Closed::Conflict);
    }
    let binding = op.binding(ArtifactKind::SeedSource);
    BeforeArchive::capture(
        store,
        op,
        journal,
        exposure_id,
        source.map(|start| {
            || async {
                Challenge::Source {
                    operation: Box::new(op.clone()),
                }
                .pair(start, &binding)
                .await
            }
        }),
        |receipt| async {
            Challenge::Confirm {
                operation: Box::new(op.clone()),
                source: Box::new(receipt),
            }
            .one(confirm, &binding)
            .await
        },
    )
    .await
}

/// Callback for GapRun::capture. Only invoked when the actor reserved
/// a new worker snapshot. The ledger pool remains in the worker.
pub async fn gap(activation: Activation, request: WorkerRequest) -> Result<Peer, Closed> {
    let binding = request.header.binding.clone();
    Challenge::Gap {
        request: Box::new(request),
    }
    .one(activation, &binding)
    .await
}

/// A present, valid receipt is replayed without a launch. A missing
/// activation only probes for a replay and never reserves the slot.
pub async fn verification(
    store: &SeedStore,
    inventory: &Inventory,
    through: Option<Position>,
    activation: Option<Activation>,
) -> Result<Receipt, Closed> {
    transport::capture_pair(
        store,
        inventory,
        through,
        activation.map(|start| {
            |binding, cut| async move { Challenge::Verify { cut }.pair(start, &binding).await }
        }),
    )
    .await
}

fn login(user: &str, options: Option<&str>, required: &str) -> Result<(), Closed> {
    if user != required || options.is_some() {
        return Err(Closed::Session);
    }
    Ok(())
}

/// Worker endpoint. No sampler login, actor filesystem, or operator session.
pub async fn worker(
    channel: Channel,
    program: Program,
    ledger_writer: &PgPool,
) -> Result<(), Closed> {
    channel.check_program(program)?;
    let options = ledger_writer.connect_options();
    login(
        options.get_username(),
        options.get_options(),
        profile::LEDGER_WRITER,
    )?;
    let (challenge, binding, socket) = Challenge::receive(channel, Service::Worker).await?;
    match challenge {
        Challenge::Source { operation } => {
            certified::send_worker(socket, ledger_writer, &operation).await
        }
        Challenge::Gap { request } => held::send_worker(socket, ledger_writer, *request).await,
        Challenge::Inventory { request } => request.answer(socket, ledger_writer, &binding).await,
        Challenge::Verify { cut } => {
            transport::send_worker(
                socket,
                ledger_writer,
                &active_request(&binding),
                position(cut),
            )
            .await
        }
        Challenge::Confirm { .. }
        | Challenge::ConfirmWindow { .. }
        | Challenge::VerifyLive { .. } => Err(Closed::Session),
    }
}

/// Holding the old source never opens the later quota_seed snapshot. If
/// the capture ever starts needing CP, refuse instead of lending a login.
struct NoLedger;

impl SeedControlPlane for NoLedger {
    async fn ready(&mut self) -> Result<(), Closed> {
        Err(Closed::Provenance)
    }
    async fn start(&mut self, _: Cursor) -> Result<(), Closed> {
        Err(Closed::Provenance)
    }
    async fn next(&mut self) -> Result<Option<LedgerRow>, Closed> {
        Err(Closed::Provenance)
    }
    fn release(&mut self) {}
}

/// The sampler takes the lazy profile's options for its dedicated session.
/// It never acquires a pooled connection or receives worker credentials.
pub async fn journal_source(channel: Channel, sampler: &PgPool) -> Result<(), Closed> {
    channel.check_program(Program::JournalHold)?;
    let options = sampler.connect_options();
    login(options.get_username(), options.get_options(), SESSION_USER)?;
    let (Challenge::Source { operation }, _, socket) =
        Challenge::receive(channel, Service::Journal).await?
    else {
        return Err(Closed::Session);
    };
    certified::send_journal(socket, &options, NoLedger, &operation)
        .await
        .map(|_| ())
}

/// A new sampler connection checks the hold, without a CP login.
pub async fn journal_confirmation(channel: Channel, sampler: &PgPool) -> Result<(), Closed> {
    channel.check_program(Program::JournalConfirm)?;
    let options = sampler.connect_options();
    login(options.get_username(), options.get_options(), SESSION_USER)?;
    let (command, binding, socket) = Challenge::receive(channel, Service::Journal).await?;
    match command {
        Challenge::Confirm { operation, source } => {
            confirmation::send(socket, &options, &operation, &source).await
        }
        Challenge::ConfirmWindow { check } => {
            live_window::answer(socket, sampler, &binding, *check).await
        }
        _ => Err(Closed::Session),
    }
}

/// Parent identity and held segments must be the journal's independently
/// pinned input. A challenge can only narrow the permitted scope and cut.
pub async fn journal_verification(
    channel: Channel,
    request: &HourlyEvidenceRequest,
    source: HeldSource,
    window: &WindowConsistency,
) -> Result<(), Closed> {
    channel.check_program(Program::JournalHours)?;
    let (Challenge::Verify { cut }, binding, socket) =
        Challenge::receive(channel, Service::Journal).await?
    else {
        return Err(Closed::Session);
    };
    let through = position(cut);
    if transport::journal_challenge(request, window, through)? != (binding, cut) {
        return Err(Closed::Provenance);
    }
    transport::send_journal(socket, request, through, source, window).await
}
