//! Local host side of step 9. The supervisor owns the job socketpair,
//! creates the actor itself and waits for every exit before returning a pin.
//! Only the actor opens the slot's artifact directory.
use super::{
    Closed, Direct, Endpoint, PROGRAM, Plan, Registration, Slot, file,
    wire::{self, Intent, Job, ResultPin, Step},
};
use crate::host::NodePaths;
use crate::restore::cp_restore::ledger::held::{Amendments, CorrectionPin, HeldWindow};
use crate::restore::{
    cp_restore::ledger::held::BeforeArchive, journal::exposure::ExposureSnapshot, services,
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::{
    actor_socket::{self, WORKER_UID},
    budget_sampler::seed::{
        Operation, Receipt,
        sink_actor::{
            self, SeedStore,
            gap::ReceiptRef,
            launch::{Activation, Phase},
        },
    },
    journal_readback::NodeSlot,
};
use std::{
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream as StdStream, process::CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::timeout,
};
use uuid::Uuid;

const TURN: Duration = Duration::from_secs(30);

/// Can only be produced after a confirmed journal hold and a second read
/// of the actor's files. Keep this pin in the independent restore audit.
#[derive(Debug)]
pub struct Frozen {
    operation: Operation,
    source: ReceiptRef,
    pub(crate) window: Option<HeldWindow>,
    sealed_until: DateTime<Utc>,
    journal: Option<Box<ExposureSnapshot>>,
}

impl Frozen {
    pub fn reopen(store: &SeedStore, op: &Operation, source: ReceiptRef) -> Result<Self, Closed> {
        store.check_source_intent(op, source.id)?;
        Self::local(store, op, source)
    }

    pub(crate) fn local(
        store: &SeedStore,
        op: &Operation,
        source: ReceiptRef,
    ) -> Result<Self, Closed> {
        let (decision, seal) = BeforeArchive::resume(store, op, source)?;
        Ok(Self {
            operation: op.clone(),
            source,
            window: decision.held_window()?,
            sealed_until: seal.sealed_until,
            journal: Some(Box::new(decision.snapshot()?)),
        })
    }
    pub(crate) fn confirms(&self, journal: &ExposureSnapshot) -> bool {
        self.journal.as_deref() == Some(journal)
    }
    pub fn operation(&self) -> &Operation {
        &self.operation
    }
    pub fn source(&self) -> ReceiptRef {
        self.source
    }
    pub fn sealed_until(&self) -> DateTime<Utc> {
        self.sealed_until
    }
}

pub async fn before_archive(
    slot: Endpoint<'_>,
    op: &Operation,
    journal: ExposureSnapshot,
    exposure_id: Uuid,
    volume: Option<Uuid>,
) -> Result<Frozen, Closed> {
    let step = Step::Before {
        journal: Box::new(journal.clone()),
        exposure_id,
    };
    let ResultPin::Before {
        source,
        window,
        sealed_until,
    } = invoke(slot, op, step, volume).await?
    else {
        return Err(Closed::Conflict);
    };
    Ok(Frozen {
        operation: op.clone(),
        source,
        window,
        sealed_until,
        journal: Some(Box::new(journal)),
    })
}

pub async fn reopen(
    slot: Endpoint<'_>,
    op: &Operation,
    source: ReceiptRef,
    volume: Option<Uuid>,
) -> Result<Frozen, Closed> {
    let ResultPin::Before {
        source,
        window,
        sealed_until,
    } = invoke(slot, op, Step::Reopen { source }, volume).await?
    else {
        return Err(Closed::Conflict);
    };
    Ok(Frozen {
        operation: op.clone(),
        source,
        window,
        sealed_until,
        journal: None,
    })
}

/// Evidence returned only after the actor recomputes the corrections.
#[derive(Debug)]
pub struct Measured {
    operation: Operation,
    source: ReceiptRef,
    archive: Option<ReceiptRef>,
    receipt: Receipt,
    corrections: CorrectionPin,
}

impl Measured {
    pub fn reopen(
        store: &SeedStore,
        op: &Operation,
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        expected: Option<&Receipt>,
    ) -> Result<Self, Closed> {
        store.check_source_intent(op, source.id)?;
        let (before, _) = BeforeArchive::resume(store, op, source)?;
        let pass = before.after_archive(store, source, archive)?;
        let receipt = match expected {
            Some(pin) => pin.clone(),
            None => store
                .gap_body(&pass.worker_request().header)?
                .ok_or(Closed::Partial)?
                .receipt()
                .clone(),
        };
        let corrections = pass.verify_capture(store, &receipt)?;
        Ok(Self {
            operation: op.clone(),
            source,
            archive,
            receipt,
            corrections,
        })
    }

    pub(crate) fn into_receipt(
        self,
        op: &Operation,
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
    ) -> Result<(Receipt, CorrectionPin), Closed> {
        if self.operation != *op || self.source != source || self.archive != archive {
            return Err(Closed::Conflict);
        }
        Ok((self.receipt, self.corrections))
    }
}

pub async fn gap_actuals(
    slot: Endpoint<'_>,
    op: &Operation,
    source: ReceiptRef,
    archive: Option<ReceiptRef>,
    expected: Option<Receipt>,
    volume: Option<Uuid>,
) -> Result<Measured, Closed> {
    let ResultPin::Gap {
        receipt,
        corrections,
    } = invoke(
        slot,
        op,
        Step::Gap {
            source,
            archive,
            expected: expected.map(Box::new),
        },
        volume,
    )
    .await?
    else {
        return Err(Closed::Conflict);
    };
    Ok(Measured {
        operation: op.clone(),
        source,
        archive,
        receipt: *receipt,
        corrections,
    })
}

pub(crate) async fn prepare(
    slot: Endpoint<'_>,
    op: &Operation,
    source: ReceiptRef,
    archive: Option<ReceiptRef>,
    receipt: Receipt,
    corrections: CorrectionPin,
    volume: Option<Uuid>,
) -> Result<Amendments, Closed> {
    let step = Step::Prepare {
        source,
        archive,
        receipt: Box::new(receipt.clone()),
        corrections,
    };
    let ResultPin::Prepared { original, rows } = invoke(slot, op, step, volume).await? else {
        return Err(Closed::Conflict);
    };
    Ok(Amendments::from_actor(*original, archive, receipt, rows))
}

pub(super) async fn invoke(
    slot: Endpoint<'_>,
    op: &Operation,
    step: Step,
    volume: Option<Uuid>,
) -> Result<ResultPin, Closed> {
    match slot {
        Endpoint::Local(slot) => {
            // The ssh path's gate first, before the registration and any lock.
            let node = super::Node::load(&NodePaths::production()).map_err(|_| Closed::Session)?;
            let hold = super::RecoveryHold::local(&node, slot)?;
            let (config, actor_uid) = Registration::load(slot)?;
            let job = Job {
                slot: config.slot.clone(),
                sampler_uid: config.sampler_uid,
                op: op.clone(),
                step,
            };
            super::session::run_local(&node, &hold, &config, actor_uid, &job, volume).await
        }
        Endpoint::Remote(nodes, slot) => {
            super::session::request(nodes, slot, op, step, volume).await
        }
    }
}

pub(super) async fn run(
    config: &Registration,
    actor_uid: u32,
    op: &Operation,
    step: Step,
) -> Result<ResultPin, Closed> {
    let job = Job {
        slot: config.slot.clone(),
        sampler_uid: config.sampler_uid,
        op: op.clone(),
        step,
    };
    let binding = job.binding()?;
    let direct = Direct::listen()?;
    let (parent, child) = StdStream::pair().map_err(|_| Closed::Session)?;
    parent.set_nonblocking(true).map_err(|_| Closed::Session)?;
    let mut socket = UnixStream::from_std(parent).map_err(|_| Closed::Session)?;
    let (output, mut verifier) = super::hours::launch::start(config, &job).await?;
    let actor = Command::new(PROGRAM)
        .arg("recovery-actor")
        .current_dir("/")
        .env_clear()
        .env("METRILARK__ENV", &config.environment)
        // The slot owner's own group: infra/hosts/apply.sh creates each
        // slot account with a group of the same id.
        .gid(super::service_gid(actor_uid)?)
        .uid(actor_uid)
        .stdin(Stdio::from(OwnedFd::from(child)))
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Closed::Session)?;
    let supervisor = direct.supervise(actor, actor_uid, config.sampler_uid);
    timeout(sink_actor::SESSION_LIMIT, async {
        wire::write(&mut socket, &job).await?;
        let intent: Intent = wire::read(&mut socket).await?;
        let plan = job.authorize(intent)?;
        if let Some(plan) = plan {
            plan.check(&binding)?;
            config.check(plan, |login, uid| {
                file(Path::new(login.password_file()), uid, &[0o400])
            })?;
        }
        // Only this acknowledgement permits an actor to create a reservation.
        socket.write_u8(1).await.map_err(|_| Closed::Session)?;
        socket.shutdown().await.map_err(|_| Closed::Session)?;
        let wait = async {
            match plan {
                None => supervisor.read_only().await,
                Some(plan) => {
                    supervisor
                        .run(&binding, plan, |mode| {
                            config.command(mode)?.spawn().map_err(|_| Closed::Session)
                        })
                        .await
                }
            }
        };
        let collect = job.receive_result(&mut socket);
        let ((), pin) = tokio::try_join!(wait, collect)?;
        if let Some(worker) = verifier.as_mut()
            && !worker.wait().await.map_err(|_| Closed::Session)?.success()
        {
            return Err(Closed::Session);
        }
        Ok(pin)
    })
    .await
    .map_err(|_| Closed::Session)?
}

pub(super) fn open_slot(name: &str, sampler_uid: u32, uid: u32) -> Result<SeedStore, Closed> {
    let slot = Slot::parse(name).ok_or(Closed::Session)?;
    let owners = NodePaths::production().slot_owners;
    if uid != owners.of(slot)
        || matches!(sampler_uid, 0 | u32::MAX | WORKER_UID)
        || [owners.slot_a, owners.slot_b].contains(&sampler_uid)
    {
        return Err(Closed::Session);
    }
    let slot = NodeSlot::parse(name).ok_or(Closed::Session)?;
    let path = actor_socket::slot_config_path(actor_socket::SEED_SINK_ACTOR, slot);
    let mut cfg = sink_actor::load_config(Path::new(&path), uid).map_err(|_| Closed::Session)?;
    if cfg.producer_uid != WORKER_UID {
        return Err(Closed::Session);
    }
    // This private in-memory view applies only to the direct role pair.
    cfg.producer_uid = sampler_uid;
    SeedStore::open(&cfg, uid)
}

pub(super) async fn request(socket: &mut UnixStream, intent: Intent) -> Result<(), Closed> {
    timeout(TURN, async {
        wire::write(socket, &intent).await?;
        if socket.read_u8().await.map_err(|_| Closed::Session)? != 1 {
            return Err(Closed::Session);
        }
        wire::end(socket).await
    })
    .await
    .map_err(|_| Closed::Session)?
}

async fn execute(
    store: &SeedStore,
    job: &Job,
    socket: &mut UnixStream,
) -> Result<ResultPin, Closed> {
    let op = &job.op;
    match &job.step {
        Step::RetainedAudit { .. } => Err(Closed::Session),
        Step::Hours { job } => Box::pin(job.execute(op, store, socket)).await,
        Step::Retained {
            pause,
            journal,
            expected,
        } => {
            Box::pin(super::retained::execute(
                store, op, journal, *pause, *expected, socket,
            ))
            .await
        }
        Step::Prepare {
            source,
            archive,
            receipt,
            ..
        } => {
            store.check_source_intent(op, source.id)?;
            request(socket, Intent::Prepare).await?;
            let plan = Amendments::reopen(store, op, *source, *archive, receipt)?;
            let (original, rows) = plan.into_parts();
            Ok(ResultPin::Prepared {
                original: Box::new(original),
                rows,
            })
        }
        Step::Before {
            exposure_id,
            journal,
        } => {
            let source = match store.source_plan(op)? {
                Plan::BeforeArchive => {
                    request(socket, Intent::CaptureSource).await?;
                    store.pin_source_intent(op, *exposure_id)?;
                    Some(Activation::direct(store, Phase::Source).await?)
                }
                Plan::ConfirmOnly => {
                    store.check_source_intent(op, *exposure_id)?;
                    request(socket, Intent::ConfirmOnly).await?;
                    None
                }
                _ => return Err(Closed::Session),
            };
            let confirm = Activation::direct(store, Phase::Confirm).await?;
            let held =
                services::before_archive(store, op, journal, *exposure_id, source, confirm).await?;
            let source = held.freeze(store)?;
            let (before, seal) = BeforeArchive::resume(store, op, source)?;
            if before.snapshot()? != **journal {
                return Err(Closed::Conflict);
            }
            Ok(ResultPin::Before {
                source,
                window: before.held_window()?,
                sealed_until: seal.sealed_until,
            })
        }
        Step::Reopen { source } => {
            store.check_source_intent(op, source.id)?;
            request(socket, Intent::Reopen).await?;
            let frozen = Frozen::reopen(store, op, *source)?;
            Ok(ResultPin::Before {
                source: *source,
                window: frozen.window,
                sealed_until: frozen.sealed_until(),
            })
        }
        Step::Gap {
            source,
            archive,
            expected,
        } => {
            store.check_source_intent(op, source.id)?;
            let (before, _) = BeforeArchive::resume(store, op, *source)?;
            let pass = before.after_archive(store, *source, *archive)?;
            let receipt = match store.gap_body(&pass.worker_request().header)? {
                Some(body) => {
                    request(socket, Intent::ReplayGap).await?;
                    body.receipt().clone()
                }
                None if expected.is_some() => return Err(Closed::Partial),
                None => {
                    request(socket, Intent::CaptureGap).await?;
                    let activation = Activation::direct(store, Phase::Gap).await?;
                    pass.capture(store, |r| services::gap(activation, r))
                        .await?
                }
            };
            let corrections = pass.verify_capture(store, &receipt)?;
            Ok(ResultPin::Gap {
                receipt: Box::new(receipt),
                corrections,
            })
        }
    }
}

/// The inherited descriptor is used only to authenticate the root creator
/// and carry the typed job. Each producer still has a separate PID-pinned
/// connection to the actor and to that same parent.
pub async fn actor() -> Result<(), Closed> {
    let mut socket = parent_socket()?;
    let job: Job = timeout(TURN, wire::read(&mut socket))
        .await
        .map_err(|_| Closed::Session)??;
    job.binding()?;
    let store = open_slot(
        &job.slot,
        job.sampler_uid,
        rustix::process::geteuid().as_raw(),
    )?;
    // Held until this process ends: a second actor on this store refuses.
    let _hold = store.hold()?;
    let pin = execute(&store, &job, &mut socket).await?;
    job.send_result(&mut socket, &pin).await?;
    socket.shutdown().await.map_err(|_| Closed::Session)
}

pub(super) fn parent_socket() -> Result<UnixStream, Closed> {
    if !cfg!(target_os = "linux") || rustix::process::geteuid().is_root() {
        return Err(Closed::Session);
    }
    let stdin = actor_socket::stdin_socket().map_err(|_| Closed::Session)?;
    let socket = UnixStream::from_std(stdin).map_err(|_| Closed::Session)?;
    // Set before the parent check below, which then also refuses a
    // launcher that died first (item 2).
    metrilark_ingestion::budget_sampler::seed::sink_actor::launch::die_with_parent()?;
    let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
    let parent = rustix::process::getppid()
        .ok_or(Closed::Session)?
        .as_raw_nonzero()
        .get();
    if peer.uid() != 0 || peer.pid() != Some(parent) {
        return Err(Closed::Session);
    }
    Ok(socket)
}
