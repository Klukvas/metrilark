//! Read a retained source on its registered first-generation node.
//! Hold the host record through both reads and the operator's commit.
use super::{
    Closed, Endpoint, Node, NodePaths, PROGRAM, Plan, RecoveryHold, Registration, Slot, session,
    storage,
    wire::{self, Intent, ResultPin, Step},
};
use crate::restore::{
    core::host_record::{HostRecord, RecordLock},
    journal::exposure::ExposureSnapshot,
    services::{self, RetainedActor, RetainedListener, RetainedReader},
};
use metrilark_ingestion::budget_sampler::seed::{
    Operation,
    sink_actor::{
        SeedStore,
        launch::{Activation, Phase},
    },
};
use serde::{Deserialize, Serialize};
use std::{os::fd::OwnedFd, os::unix::net::UnixStream as Pair, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, net::UnixStream, time::timeout};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    version: u8,
    operation: Uuid,
    sampler_uid: u32,
}

/// The record lock a registered read holds through both reads. A node
/// session already holds it in its [`RecoveryHold`]: `host.lock` is an
/// `flock`, so a second lock taken in the same process would be refused.
/// The local path takes the same whole gate as a node session (the
/// node's own test environment, then both locks), not the record alone.
/// The local path exists only for the live drills (`test-hooks`).
enum Lock<'a> {
    #[cfg(feature = "test-hooks")]
    Own(RecoveryHold),
    Held(&'a RecordLock),
}

impl Lock<'_> {
    fn record(&self) -> &RecordLock {
        match self {
            #[cfg(feature = "test-hooks")]
            Self::Own(hold) => hold.record(),
            Self::Held(lock) => lock,
        }
    }
}

pub(crate) struct RegisteredRetained<'a> {
    registration: Registration,
    lock: Lock<'a>,
    original: HostRecord,
    pub(crate) actor: RetainedActor,
}

#[cfg(feature = "test-hooks")]
impl RegisteredRetained<'static> {
    /// The local operator path, which takes the recovery hold itself.
    pub(crate) async fn start(op: &Operation, volume: Uuid) -> Result<Self, Closed> {
        Self::open(op, volume, own_hold).await
    }
}

/// Taken in [`RegisteredRetained::open`] before anything is spawned.
#[cfg(feature = "test-hooks")]
fn own_hold(node: &Node) -> Result<Lock<'static>, Closed> {
    RecoveryHold::local(node, Slot::A).map(Lock::Own)
}

impl<'a> RegisteredRetained<'a> {
    /// The node session path, under the hold its gate already took.
    pub(crate) async fn start_held(
        op: &Operation,
        volume: Uuid,
        hold: &'a RecoveryHold,
    ) -> Result<Self, Closed> {
        Self::open(op, volume, |_| Ok(Lock::Held(hold.record()))).await
    }

    async fn open(
        op: &Operation,
        volume: Uuid,
        lock: impl FnOnce(&Node) -> Result<Lock<'a>, Closed>,
    ) -> Result<Self, Closed> {
        op.validate()?;
        let (registration, owner) = Registration::load(Slot::A)?;
        if registration.environment != "test" {
            return Err(Closed::Session);
        }
        let node = Node::load(&NodePaths::production()).map_err(|_| Closed::Session)?;
        node.own(Slot::A).map_err(|_| Closed::Session)?;
        let lock = lock(&node)?;
        let original = lock
            .record()
            .read()
            .map_err(|_| Closed::Session)?
            .ok_or(Closed::Provenance)?;
        session::active(&original, Slot::A, op, Some(volume))?;
        let listener = RetainedListener::bind()?;
        let (parent, child) = Pair::pair().map_err(|_| Closed::Session)?;
        parent.set_nonblocking(true).map_err(|_| Closed::Session)?;
        let mut socket = UnixStream::from_std(parent).map_err(|_| Closed::Session)?;
        let ticket = Ticket {
            version: 1,
            operation: op.operation_id,
            sampler_uid: registration.sampler_uid,
        };
        // This fixed, bounded first frame is queued before the child exists.
        wire::write(&mut socket, &ticket).await?;
        socket.shutdown().await.map_err(|_| Closed::Session)?;
        let process = tokio::process::Command::new(PROGRAM)
            .arg("recovery-retained")
            .current_dir("/")
            .env_clear()
            .env("METRILARK__ENV", "test")
            .uid(owner)
            // The slot owner's own group, as for every recovery child:
            // never root's group nor a system group.
            .gid(super::service_gid(owner)?)
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Closed::Session)?;
        let actor = listener.accept(process, owner).await?;
        Ok(Self {
            registration,
            lock,
            original,
            actor,
        })
    }

    pub(crate) fn check(&self) -> Result<(), Closed> {
        if self
            .lock
            .record()
            .read()
            .map_err(|_| Closed::Session)?
            .as_ref()
            != Some(&self.original)
            || Registration::load(Slot::A)?.0 != self.registration
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

/// Private child of the local test supervisor. Never create missing
/// files or ask a producer to issue another receipt.
pub async fn reader() -> Result<(), Closed> {
    if std::env::var("METRILARK__ENV").as_deref() != Ok("test") {
        return Err(Closed::Session);
    }
    let mut socket = storage::parent_socket()?;
    let ticket: Ticket = timeout(Duration::from_secs(5), async {
        let data = wire::read(&mut socket).await?;
        wire::end(&mut socket).await?;
        Ok::<Ticket, Closed>(data)
    })
    .await
    .map_err(|_| Closed::Session)??;
    if ticket.version != 1 || ticket.operation.is_nil() {
        return Err(Closed::Provenance);
    }
    let store = storage::open_slot(
        Slot::A.as_str(),
        ticket.sampler_uid,
        rustix::process::geteuid().as_raw(),
    )?;
    let reader = Box::pin(RetainedReader::begin(&store, ticket.operation)).await?;
    Box::pin(reader.finish()).await
}

/// Capture never returns the audit pin. The independent reader must commit
/// it before replay. A later check returns only the digest of the held hours.
pub async fn retained_source(
    endpoint: Endpoint<'_>,
    op: &Operation,
    volume: Uuid,
    journal: ExposureSnapshot,
    pause: Uuid,
    expected: Option<[u8; 32]>,
) -> Result<Option<[u8; 32]>, Closed> {
    let step = Step::Retained {
        pause,
        journal: Box::new(journal),
        expected,
    };
    match storage::invoke(endpoint, op, step, Some(volume)).await? {
        ResultPin::Retained { digest, .. } => Ok(digest),
        _ => Err(Closed::Conflict),
    }
}

pub(super) async fn execute(
    store: &SeedStore,
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
    expected: Option<[u8; 32]>,
    socket: &mut UnixStream,
) -> Result<ResultPin, Closed> {
    let digest = match (store.source_plan(op)?, expected) {
        (Plan::BeforeArchive, None) => {
            storage::request(socket, Intent::CaptureSource).await?;
            store.pin_source_intent(op, pause)?;
            let source = Activation::direct(store, Phase::Source).await?;
            let confirm = Activation::direct(store, Phase::Confirm).await?;
            Box::pin(services::capture_retained_source(
                store, op, journal, pause, source, confirm,
            ))
            .await?;
            None
        }
        (Plan::ConfirmOnly, Some(pin)) => {
            store.check_source_intent(op, pause)?;
            storage::request(socket, Intent::ConfirmOnly).await?;
            let confirm = Activation::direct(store, Phase::Confirm).await?;
            let held = Box::pin(services::reopen_retained_source(
                store, op, journal, pause, pin, confirm,
            ))
            .await?;
            Some(held.body.ok_or(Closed::Partial)?.sha256)
        }
        _ => return Err(Closed::Conflict),
    };
    Ok(ResultPin::Retained {
        operation: op.operation_id,
        pause,
        digest,
    })
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "test-hooks")]
    use super::{Closed, own_hold};
    use super::{Lock, RecoveryHold, Slot};
    use crate::fencing::fake::{Scratch, writer};
    use crate::host::tests::{node, say_environment};
    use crate::restore::core::host_record::RecordError;

    /// The local start takes the whole recovery gate before it spawns the
    /// reader: without the node's own test environment it is refused and
    /// leaves `host.lock` free; with it, both locks are held.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn the_local_read_takes_the_gated_hold() {
        let scratch = Scratch::new("retained-own");
        let node = node(&scratch, "journal-a\n").expect("node");
        let record = writer(Slot::A, 11);
        node.store()
            .lock()
            .expect("lock")
            .replace(&record)
            .expect("record");
        assert!(matches!(own_hold(&node), Err(Closed::Session)));
        assert!(node.store().lock().is_ok());
        say_environment(&scratch, "test\n");
        let own = own_hold(&node).expect("gated hold");
        assert_eq!(node.store().lock().err(), Some(RecordError::Busy));
        assert_eq!(own.record().read(), Ok(Some(record)));
        drop(own);
        assert!(node.store().lock().is_ok());
    }

    /// A node session already holds `host.lock`, an flock: the registered
    /// read must reuse that lock, since taking it again in the same
    /// process is refused.
    #[test]
    fn the_registered_read_reuses_the_session_hold() {
        let scratch = Scratch::new("retained-hold");
        let node = node(&scratch, "journal-a\n").expect("node");
        say_environment(&scratch, "test\n");
        let record = writer(Slot::A, 11);
        node.store()
            .lock()
            .expect("lock")
            .replace(&record)
            .expect("record");
        let hold = RecoveryHold::local(&node, Slot::A).expect("gated hold");
        assert_eq!(node.store().lock().err(), Some(RecordError::Busy));
        let held = Lock::Held(hold.record());
        assert_eq!(held.record().read(), Ok(Some(record)));
        drop(hold);
        assert!(node.store().lock().is_ok());
    }
}
