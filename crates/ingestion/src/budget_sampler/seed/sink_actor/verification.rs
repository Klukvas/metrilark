//! Dedicated two-peer transport for verify 15. Only a trusted local launcher
//! can supply these pins. The UID-only socket unit and ordinary Put cannot
//! publish this kind. A single promotion needs an explicit parent boundary.
//! The ledger consumer still verifies the CP snapshot and segment digests,
//! the independent scope, window status and minimum required cut.
use super::super::{
    ArtifactKind, Binding, Closed, Cursor, MAX_FILE_BYTES, Origin, Position, Receipt, Record,
    stream::DigestState, types::is_hour,
};
use super::{
    Expected, SeedStore,
    store::{BodyReader, Slot},
    wire::{read_frame, write_frame},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};
use uuid::Uuid;

const FRAME: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HourKey {
    pub organization: Uuid,
    pub project: Uuid,
    pub environment: String,
    pub source: String,
    pub hour: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case", deny_unknown_fields)]
pub enum Part {
    Cp {
        binding: Binding,
        #[serde(deserialize_with = "explicit_cursor")]
        cut: Cursor,
        snapshot: [u8; 32],
    },
    Production {
        id: Uuid,
    },
    Actual {
        key: HourKey,
        open: i64,
        sealed: i64,
        late: i64,
        correction: i64,
    },
    Journal {
        binding: Binding,
        #[serde(deserialize_with = "explicit_cursor")]
        cut: Cursor,
        seed_generations: u32,
    },
    PromotedJournal {
        binding: Binding,
        #[serde(deserialize_with = "explicit_cursor")]
        cut: Cursor,
        parent: Origin,
        #[serde(deserialize_with = "Option::deserialize")]
        boundary: Option<Position>,
    },
    Segment {
        origin: Origin,
        from_hour: DateTime<Utc>,
        to_hour: DateTime<Utc>,
        #[serde(deserialize_with = "Option::deserialize")]
        from_cut: Option<Position>,
        #[serde(deserialize_with = "Option::deserialize")]
        to_cut: Option<Position>,
        sha256: [u8; 32],
    },
    Hourly {
        key: HourKey,
        billable: i64,
        diagnostic: i64,
    },
}

// A missing field must never deserialize as an attested null. Keep this
// stricter wire rule local to verification, including both header cursors.
pub(super) fn explicit_cursor<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Cursor, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Explicit {
        origin: Origin,
        #[serde(deserialize_with = "Option::deserialize")]
        position: Option<Position>,
    }
    let Explicit { origin, position } = Explicit::deserialize(d)?;
    Ok(Cursor { origin, position })
}

fn validate(binding: &Binding, cut: Cursor) -> Result<(), Closed> {
    binding.validate()?;
    cut.validate()?;
    if binding.kind != ArtifactKind::SeedVerification
        || binding.target != cut.origin
        || binding.scope.organization != super::super::OrganizationScope::All
        || cut.position.is_some_and(|p| !valid_position(p))
    {
        return Err(Closed::Provenance);
    }
    Ok(())
}
pub(super) fn valid_position(p: Position) -> bool {
    p.txid > 0 && p.txid <= i64::MAX as u64 && p.seq > 0
}

#[derive(Default)]
struct Section {
    journal: bool,
    header: bool,
    production: Option<Uuid>,
    last: Option<HourKey>,
    through: Option<Position>,
    segment: Option<(DateTime<Utc>, DateTime<Utc>)>,
    covered_until: Option<DateTime<Utc>>,
    transition: Option<(Origin, Option<Position>)>,
    digest: DigestState,
}
impl Section {
    fn expected_origin(&self, b: &Binding, to: Option<Position>) -> Option<Origin> {
        match self.transition {
            Some((parent, boundary)) if to <= boundary => Some(parent),
            // Even a null boundary needs an actual parent segment.
            Some((_, boundary)) if self.segment.is_none() || self.through < boundary => None,
            _ => Some(b.target),
        }
    }

    fn hour(&mut self, key: &HourKey, binding: &Binding) -> Result<(), Closed> {
        if key.organization.is_nil()
            || key.project.is_nil()
            || !matches!(key.environment.as_str(), "production" | "staging")
            || !matches!(key.source.as_str(), "public_browser" | "trusted_server")
            || !is_hour(key.hour)
            || key.hour < binding.scope.from_hour
            || key.hour >= binding.scope.to_hour
            || self
                .segment
                .is_some_and(|(first, end)| key.hour < first || key.hour >= end)
            || self.last.as_ref().is_some_and(|p| p >= key)
        {
            return Err(Closed::Envelope);
        }
        self.last = Some(key.clone());
        Ok(())
    }

    fn push(&mut self, record: &Record, b: &Binding, c: Cursor) -> Result<bool, Closed> {
        match record {
            Record::VerificationSeal { rows, digest } => {
                let env = self.digest.envelope(b.clone(), c);
                if !self.header
                    || (self.journal
                        && (self.segment.is_none()
                            || self.through != c.position
                            || self.covered_until < Some(b.scope.to_hour)))
                    || (!self.journal && self.production.is_none())
                    || env.row_count != *rows
                    || env.sha256 != *digest
                {
                    return Err(Closed::Envelope);
                }
                return Ok(true);
            }
            Record::VerificationPart { part } => match &**part {
                Part::Cp {
                    binding,
                    cut,
                    snapshot,
                } if !self.journal
                    && !self.header
                    && binding == b
                    && *cut == c
                    && *snapshot != [0; 32] =>
                {
                    self.header = true
                }
                Part::Production { id }
                    if self.header
                        && !self.journal
                        && self.last.is_none()
                        && !id.is_nil()
                        && self.production < Some(*id) =>
                {
                    self.production = Some(*id)
                }
                Part::Actual {
                    key, open, sealed, ..
                } if !self.journal
                    && c.position.is_some()
                    && self.production.is_some()
                    && *open >= 0
                    && *sealed >= 0 =>
                {
                    self.hour(key, b)?
                }
                Part::Journal {
                    binding,
                    cut,
                    seed_generations: 0,
                } if self.journal && !self.header && binding == b && *cut == c => {
                    self.header = true
                }
                Part::PromotedJournal {
                    binding,
                    cut,
                    parent,
                    boundary,
                } if self.journal
                    && !self.header
                    && binding == b
                    && *cut == c
                    && parent.validate().is_ok()
                    && parent.dataset_id == b.target.dataset_id
                    && parent.activation_id != b.target.activation_id
                    && parent.epoch.checked_add(1) == Some(b.target.epoch)
                    && boundary.is_none_or(|p| {
                        valid_position(p) && p.seq <= i64::from(parent.epoch) * (1_i64 << 40)
                    })
                    && *boundary <= c.position =>
                {
                    self.transition = Some((*parent, *boundary));
                    self.header = true
                }
                Part::Segment {
                    origin,
                    from_hour,
                    to_hour,
                    from_cut,
                    to_cut,
                    sha256,
                } if self.journal
                    && self.header
                    && Some(*origin) == self.expected_origin(b, *to_cut)
                    && (self.segment.is_none() || *from_cut == self.through)
                    && from_cut.is_none_or(|p| {
                        valid_position(p) && p.seq <= i64::from(origin.epoch) * (1_i64 << 40)
                    })
                    && is_hour(*from_hour)
                    && is_hour(*to_hour)
                    && from_hour < to_hour
                    && *from_hour <= self.covered_until.unwrap_or(b.scope.from_hour)
                    // Only the original body can attest an empty journal.
                    // All increments advance strictly, including after bottom.
                    && match to_cut {
                        None => self.segment.is_none() && from_cut.is_none(),
                        Some(p) => valid_position(*p)
                            && p.seq <= i64::from(origin.epoch) * (1_i64 << 40)
                            && from_cut < to_cut,
                    }
                    && *to_cut <= c.position
                    && *sha256 != [0; 32] =>
                {
                    self.segment = Some((*from_hour, *to_hour));
                    self.covered_until = self.covered_until.max(Some(*to_hour));
                    self.through = *to_cut;
                    self.last = None;
                }
                Part::Hourly {
                    key,
                    billable,
                    diagnostic,
                } if self.journal
                    && self.through.is_some()
                    && *billable >= 0
                    && *diagnostic >= 0 =>
                {
                    self.hour(key, b)?
                }
                _ => return Err(Closed::Envelope),
            },
            _ => return Err(Closed::Envelope),
        }
        self.digest.add(record)?;
        Ok(false)
    }
}

/// One header, then sorted unique rows. Closing without the section seal
/// is always an incomplete stream, including for a zero-count interval.
pub async fn send_section(
    mut stream: UnixStream,
    parts: impl IntoIterator<Item = Part>,
) -> Result<(), Closed> {
    let mut digest = DigestState::default();
    let mut parts = parts.into_iter();
    let first = parts.next().ok_or(Closed::Envelope)?;
    let (b, c) = match &first {
        Part::Cp { binding, cut, .. }
        | Part::Journal { binding, cut, .. }
        | Part::PromotedJournal { binding, cut, .. } => (binding.clone(), *cut),
        _ => return Err(Closed::Envelope),
    };
    validate(&b, c)?;
    for part in std::iter::once(first).chain(parts) {
        let record = Record::VerificationPart {
            part: Box::new(part),
        };
        if super::super::encode(&record)?.len() > FRAME {
            return Err(Closed::Cap);
        }
        digest.add(&record)?;
        write_frame(&mut stream, &record).await?;
    }
    let env = digest.envelope(b, c);
    write_frame(
        &mut stream,
        &Record::VerificationSeal {
            rows: env.row_count,
            digest: env.sha256,
        },
    )
    .await?;
    stream.shutdown().await.map_err(|_| Closed::Session)
}

async fn receive(
    stream: UnixStream,
    journal: bool,
    b: &Binding,
    c: Cursor,
    mut add: impl FnMut(&Record) -> Result<(), Closed>,
) -> Result<(), Closed> {
    let mut reader = BufReader::new(stream);
    let mut section = Section {
        journal,
        ..Default::default()
    };
    loop {
        let record = read_frame::<_, Record>(&mut reader, FRAME)
            .await?
            .ok_or(Closed::Partial)?;
        let done = section.push(&record, b, c)?;
        add(&record)?;
        if done {
            if read_frame::<_, Record>(&mut reader, FRAME).await?.is_some() {
                return Err(Closed::Envelope);
            }
            return Ok(());
        }
    }
}

async fn compare_streams(
    expected: &Receipt,
    worker: UnixStream,
    journal: UnixStream,
) -> Result<(), Closed> {
    let env = &expected.envelope;
    let mut digest = DigestState::default();
    for (stream, source) in [(worker, false), (journal, true)] {
        receive(stream, source, &env.binding, env.cursor, |row| {
            digest.add(row)
        })
        .await?;
    }
    if digest.envelope(env.binding.clone(), env.cursor) != *env {
        return Err(Closed::Conflict);
    }
    Ok(())
}

/// The slot socket accepts only the worker. A recovery launcher needs a
/// distinct sampler account from the private actor configuration. Never
/// learn the worker identity from a request, a test override or the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Roles {
    pub(super) worker: u32,
    pub(super) journal: u32,
}

impl SeedStore {
    pub(super) fn recovery_roles(&self) -> Result<Roles, Closed> {
        let actor = rustix::process::geteuid().as_raw();
        let worker = crate::actor_socket::WORKER_UID;
        let journal = self.ingestion_uid;
        if matches!(journal, 0 | u32::MAX)
            || journal == worker
            || actor == journal
            || actor == worker
        {
            return Err(Closed::Session);
        }
        Ok(Roles { worker, journal })
    }
}

pub(super) fn pin(
    peer: &(Expected, UnixStream),
    binding: &Binding,
    uid: u32,
) -> Result<(), Closed> {
    let (expected, socket) = peer;
    let cred = socket.peer_cred().map_err(|_| Closed::Session)?;
    if expected.producer_pid <= 0
        || expected.producer_uid != uid
        || cred.pid() != Some(expected.producer_pid)
        || cred.uid() != uid
        || expected.operation_id != binding.operation_id
        || expected.dataset_id != binding.target.dataset_id
        || expected.activation_id != binding.target.activation_id
    {
        return Err(Closed::Session);
    }
    Ok(())
}

/// Supplied only by the fixed launcher, using child PIDs and service UIDs.
#[derive(Debug)]
pub struct Producers {
    pub worker: (Expected, UnixStream),
    pub journal: (Expected, UnixStream),
}

impl SeedStore {
    pub(super) fn authenticate(
        &self,
        binding: &Binding,
        Producers { worker, journal }: Producers,
    ) -> Result<(UnixStream, UnixStream), Closed> {
        let roles = self.recovery_roles()?;
        pin(&worker, binding, roles.worker)?;
        pin(&journal, binding, roles.journal)?;
        if worker.0.producer_pid == journal.0.producer_pid {
            return Err(Closed::Session);
        }
        Ok((worker.1, journal.1))
    }

    /// For an actor whose two children are already connected.
    pub async fn capture_verification(
        &self,
        binding: &Binding,
        cut: Cursor,
        worker: (Expected, UnixStream),
        journal: (Expected, UnixStream),
    ) -> Result<Receipt, Closed> {
        validate(binding, cut)?;
        let peers = self.authenticate(binding, Producers { worker, journal })?;
        self.capture_pinned(binding, cut, || async { Ok(peers) })
            .await
    }

    /// Reserve before starting either service. Only the reservation owner
    /// runs the launcher. Replays authenticate the entire durable pair even
    /// when the original producers are no longer available.
    pub async fn capture_or_replay<F>(
        &self,
        binding: &Binding,
        cut: Cursor,
        launch: impl FnOnce() -> F,
    ) -> Result<Receipt, Closed>
    where
        F: std::future::Future<Output = Result<Producers, Closed>>,
    {
        self.capture_pinned(binding, cut, || async {
            self.authenticate(binding, launch().await?)
        })
        .await
    }

    async fn capture_pinned<F>(
        &self,
        b: &Binding,
        c: Cursor,
        connect: impl FnOnce() -> F,
    ) -> Result<Receipt, Closed>
    where
        F: std::future::Future<Output = Result<(UnixStream, UnixStream), Closed>>,
    {
        validate(b, c)?;
        let mut file = match self.begin(b)? {
            Slot::Existing(_, _) => {
                return self
                    .verification_body(b, c)?
                    .map(|body| body.receipt().clone())
                    .ok_or(Closed::Partial);
            }
            Slot::New(file) => file,
        };
        let collected = tokio::time::timeout(super::server::SESSION_LIMIT, async {
            let (worker, journal) = connect().await?;
            receive(worker, false, b, c, |row| file.add(row)).await?;
            receive(journal, true, b, c, |row| file.add(row)).await
        })
        .await
        .unwrap_or(Err(Closed::Session));
        if let Err(error) = collected {
            file.abandon();
            return Err(error);
        }
        file.publish(c)
    }

    /// Re-read both producers without opening a new slot. The original
    /// receipt is mandatory, including the two independently sealed sections.
    pub async fn recheck_verification(
        &self,
        expected: &Receipt,
        peers: Producers,
    ) -> Result<(), Closed> {
        let env = &expected.envelope;
        validate(&env.binding, env.cursor)?;
        let (worker, journal) = self.authenticate(&env.binding, peers)?;
        tokio::time::timeout(
            super::server::SESSION_LIMIT,
            compare_streams(expected, worker, journal),
        )
        .await
        .map_err(|_| Closed::Session)?
    }

    /// Probe before asking either producer for a new snapshot. Only an
    /// absent reservation permits capture, at the same externally held cut.
    /// The entire artifact must validate before even its receipt is reused.
    pub fn verification_body(
        &self,
        b: &Binding,
        c: Cursor,
    ) -> Result<Option<VerificationBody>, Closed> {
        validate(b, c)?;
        let Some(receipt) = self.find(b.target.dataset_id, b.operation_id, b.kind)? else {
            return Ok(None);
        };
        let env = &receipt.envelope;
        if &env.binding != b || env.cursor != c {
            return Err(Closed::Conflict);
        }
        if env.byte_count > MAX_FILE_BYTES || env.row_count > env.byte_count {
            return Err(Closed::Cap);
        }
        self.check_body(&receipt)?;
        let open = || -> Result<VerificationBody, Closed> {
            Ok(VerificationBody {
                inner: self.open_body(&receipt)?,
                section: Section::default(),
                digest: DigestState::default(),
                sealed: false,
                complete: false,
            })
        };
        let mut reader = open()?;
        while reader.next_page()?.is_some() {}
        open().map(Some)
    }
}

/// A validated two-section artifact. Consume through None before using a
/// replay, since the replay itself also checks ordering, counts and digest.
pub struct VerificationBody {
    inner: BodyReader,
    section: Section,
    digest: DigestState,
    sealed: bool,
    complete: bool,
}

impl std::fmt::Debug for VerificationBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerificationBody").finish_non_exhaustive()
    }
}

impl VerificationBody {
    pub fn receipt(&self) -> &Receipt {
        &self.inner.receipt
    }

    pub fn next_page(&mut self) -> Result<Option<Vec<Part>>, Closed> {
        if self.complete {
            return Ok(None);
        }
        let (records, done) = self.inner.page()?;
        let env = &self.inner.receipt.envelope;
        let mut parts = Vec::with_capacity(records.len());
        for record in records {
            if self.sealed {
                return Err(Closed::Envelope);
            }
            self.digest.add(&record)?;
            if self.section.push(&record, &env.binding, env.cursor)? {
                if self.section.journal {
                    self.sealed = true;
                } else {
                    self.section = Section {
                        journal: true,
                        ..Default::default()
                    };
                }
            } else if let Record::VerificationPart { part } = record {
                parts.push(*part);
            }
        }
        if done {
            if !self.sealed || self.digest.envelope(env.binding.clone(), env.cursor) != *env {
                return Err(Closed::Partial);
            }
            self.complete = true;
        }
        Ok(Some(parts))
    }
}

#[path = "verification_replay.rs"]
mod replay;
pub use replay::PairReplay;

#[cfg(test)]
#[path = "verification_tests.rs"]
mod tests;
