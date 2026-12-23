//! First capture of a live first-generation pair. Neither database
//! service receives the other service's evidence or credentials.
use super::{Answer, Check, prepare};
use crate::restore::services::{
    Activation, ArtifactKind, Binding, Challenge, Channel, Closed, DEADLINE, Inventory, Operation,
    PgPool, Program, SESSION_USER, SeedStore, Service, UnixStream, Uuid, active_request, frame,
    login, position, timeout, transport,
};
use metrilark_ingestion::budget_sampler::seed::{LiveBaseline, sink_actor::gap::ReceiptRef};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::restore::services) struct Request {
    pub(super) check: Check,
    pub(super) digest: [u8; 32],
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Ready {
    pub(super) answer: Answer,
    pub(super) digest: [u8; 32],
}

impl Request {
    pub(in crate::restore::services) fn validate(
        &self,
        binding: &Binding,
    ) -> Result<LiveBaseline, Closed> {
        binding.validate()?;
        if binding.kind != ArtifactKind::SeedVerification || self.digest == [0; 32] {
            return Err(Closed::Provenance);
        }
        let mut original = binding.clone();
        original.kind = ArtifactKind::SeedSource;
        self.check.baseline(&original)
    }

    pub(super) fn ready(&self) -> Ready {
        Ready {
            answer: self.check.answer(),
            digest: self.digest,
        }
    }

    /// The actor has already checked both peer identities. Do not start
    /// the CP query until the journal has proven the exact original cut.
    pub(super) async fn dispatch(
        self,
        worker: &mut UnixStream,
        journal: &mut UnixStream,
    ) -> Result<(), Closed> {
        let cut = self.check.cut;
        self.release(journal).await?;
        timeout(DEADLINE, Challenge::Verify { cut }.send(worker))
            .await
            .map_err(|_| Closed::Session)?
    }

    pub(in crate::restore::services) fn first(check: Check, digest: [u8; 32]) -> Self {
        Self { check, digest }
    }

    pub(in crate::restore::services) async fn release(
        self,
        journal: &mut UnixStream,
    ) -> Result<(), Closed> {
        let expected = self.ready();
        timeout(DEADLINE, async {
            Challenge::VerifyLive {
                request: Box::new(self),
            }
            .send(journal)
            .await?;
            journal.shutdown().await.map_err(|_| Closed::Session)?;
            let ready: Ready = frame::read(journal).await?;
            if ready != expected {
                return Err(Closed::Conflict);
            }
            Ok(())
        })
        .await
        .map_err(|_| Closed::Session)?
    }

    pub(super) async fn answer(
        self,
        mut socket: UnixStream,
        sampler: &PgPool,
        binding: &Binding,
    ) -> Result<(), Closed> {
        let options = sampler.connect_options();
        login(options.get_username(), options.get_options(), SESSION_USER)?;
        let baseline = self.validate(binding)?;
        let request = active_request(binding);
        let through = position(self.check.cut);
        let (source, window) = timeout(DEADLINE, async {
            frame::end(&mut socket).await?;
            let result = transport::read_current_hours(
                sampler,
                &baseline,
                self.check.status,
                &request,
                through,
                self.digest,
            )
            .await?;
            if result.1 != self.check.expected() {
                return Err(Closed::Conflict);
            }
            frame::write(&mut socket, &self.ready()).await?;
            Ok(result)
        })
        .await
        .map_err(|_| Closed::Session)??;
        // The store drains the worker first. Do not apply a handshake
        // deadline to this back-pressured stream; the actor bounds the session.
        transport::send_journal(socket, &request, through, source, &window).await
    }
}

/// Only a supervised journal-hours process can answer this request.
pub async fn journal_live_hours(channel: Channel, sampler: &PgPool) -> Result<(), Closed> {
    channel.check_program(Program::JournalHours)?;
    let (Challenge::VerifyLive { request }, binding, socket) =
        Challenge::receive(channel, Service::Journal).await?
    else {
        return Err(Closed::Session);
    };
    request.answer(socket, sampler, &binding).await
}

/// Return only a newly captured checkpoint, after checking the whole pair.
/// Existing pairs require their independently recorded LiveReplay pins.
pub async fn capture_live_pair(
    store: &SeedStore,
    op: &Operation,
    exposure: ReceiptRef,
    status_pin: Uuid,
    inventory: Inventory,
    activation: Activation,
) -> Result<transport::LiveCheckpoint, Closed> {
    let check = prepare(store, op, status_pin, &inventory.window)?;
    let through = position(check.cut);
    let (binding, cut) = inventory.challenge(through)?;
    if inventory.required_cut != through || cut != check.cut || inventory.scope_pin == [0; 32] {
        return Err(Closed::Provenance);
    }
    let source = transport::read_live_hours(
        store,
        op,
        exposure,
        status_pin,
        &inventory.request,
        through,
        &inventory.window,
    )?;
    let request = Request {
        check,
        digest: source.body.ok_or(Closed::Partial)?.sha256,
    };
    request.validate(&binding)?;
    let mut launch = Some(activation);
    let receipt = transport::capture_pair(
        store,
        &inventory,
        through,
        Some(|binding: Binding, _| {
            let activation = launch.take();
            async move {
                let mut peers = activation.ok_or(Closed::Conflict)?.pair(&binding).await?;
                request
                    .dispatch(&mut peers.worker.1, &mut peers.journal.1)
                    .await?;
                Ok(peers)
            }
        }),
    )
    .await?;
    if launch.is_some() {
        return Err(Closed::Conflict);
    }
    transport::LiveReplay {
        operation: op,
        exposure,
        status_pin,
        receipt: &receipt,
    }
    .checkpoint(store, inventory)
}
