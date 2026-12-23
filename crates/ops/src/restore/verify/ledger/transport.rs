//! The two producer sections across at most one promotion. Only the local
//! actor opens its store. The operator never receives a worker credential.
//! A successful read binds a snapshot, not an authorization to unpause.
use super::{LedgerSnapshot, Position, Receipt, WorkerSection, hourly};
use crate::restore::core::hourly_evidence::{HeldSource, SegmentKind, SourceSegment};
use crate::restore::cp_restore::ledger::sha256;
use chrono::NaiveDate;
use metrilark_ingestion::budget_sampler::seed::{
    self, ArtifactKind, Binding, Closed, Cursor, Origin, Scope,
    sink_actor::{
        SeedStore,
        verification::{HourKey, Part},
    },
};
use metrilark_metering::{
    ExclusionSpan, HourlyEvidenceRequest, HourlyRow, OrganizationScope, OriginIdentity,
    WindowConsistency,
    restore_capture::{self, Capture, Totals},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// From the independently authenticated operation and status readback.
/// The actor's body cannot fill in missing inventory or issue its own pin.
#[derive(Debug)]
pub struct Inventory {
    pub request: HourlyEvidenceRequest,
    pub required_cut: Option<Position>,
    pub scope_pin: [u8; 32],
    pub window: WindowConsistency,
    pub archive_from: NaiveDate,
    pub archive_through: NaiveDate,
    pub archive_digests: BTreeMap<NaiveDate, [u8; 32]>,
    pub sealed_usage: Vec<Value>,
    pub organizations: BTreeSet<Uuid>,
    pub exclusions: Vec<ExclusionSpan>,
}

fn position(p: seed::Position) -> Position {
    Position {
        txid: p.txid,
        seq: p.seq,
    }
}
fn wire_position(p: Position) -> seed::Position {
    seed::Position {
        txid: p.txid,
        seq: p.seq,
    }
}

fn origin(o: Origin) -> OriginIdentity {
    OriginIdentity {
        dataset_id: o.dataset_id,
        activation_id: o.activation_id,
        epoch: o.epoch,
    }
}

pub fn challenge(
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
) -> Result<(Binding, Cursor), Closed> {
    if request.organization_scope != OrganizationScope::All
        || !hourly::valid_cut(through, request.epoch)
    {
        return Err(Closed::Scope);
    }
    let target = Origin {
        dataset_id: request.dataset_id,
        activation_id: request.activation_id,
        epoch: request.epoch,
    };
    let binding = Binding {
        version: 1,
        kind: ArtifactKind::SeedVerification,
        operation_id: request.operation_id,
        target,
        scope: Scope {
            organization: seed::OrganizationScope::All,
            from_hour: request.from_hour,
            to_hour: request.to_hour,
        },
    };
    let cut = Cursor {
        origin: target,
        position: through.map(wire_position),
    };
    binding.validate()?;
    cut.validate()?;
    Ok((binding, cut))
}

/// A promoted journal reports through its active generation but still
/// reads the original request up to the independently pinned boundary.
pub(crate) fn journal_challenge(
    request: &HourlyEvidenceRequest,
    window: &WindowConsistency,
    through: Option<Position>,
) -> Result<(Binding, Cursor), Closed> {
    challenge(&route(request, window, through)?.active, through)
}

/// Worker side. Its own read-only capture supplies the cursor, the
/// production environment list and counts from one database transaction.
pub fn worker_parts(capture: Capture) -> Result<impl Iterator<Item = Part>, Closed> {
    let (binding, cut) = challenge(
        &capture.request,
        capture.cut.map(|(txid, seq)| Position { txid, seq }),
    )?;
    if capture.production.is_empty()
        || (capture.cut.is_none() && !capture.rows.is_empty())
        || capture.digest
            != restore_capture::digest(
                &capture.request,
                capture.cut,
                &capture.rows,
                &capture.production,
            )
    {
        return Err(Closed::Provenance);
    }
    let header = Part::Cp {
        binding,
        cut,
        snapshot: capture.digest,
    };
    let ids = capture
        .production
        .into_iter()
        .map(|id| Part::Production { id });
    let rows = capture.rows.into_iter().map(|(key, n)| Part::Actual {
        key: HourKey {
            organization: key.organization,
            project: key.project,
            environment: key.environment,
            source: key.source,
            hour: key.hour,
        },
        open: n.open,
        sealed: n.sealed,
        late: n.late,
        correction: n.correction,
    });
    Ok(std::iter::once(header).chain(ids).chain(rows))
}

mod journal;
mod live;
mod retained;
pub use journal::{journal_parts, send_journal};
use journal::{route, validate_chain};
pub use live::{read_current_hours, read_live_hours};
pub use retained::RetainedHours;

/// Worker service only. The launcher supplies an already connected, trusted
/// actor endpoint. A later CP cut cannot replace the requested snapshot.
pub async fn send_worker(
    socket: tokio::net::UnixStream,
    pool: &sqlx::PgPool,
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
) -> Result<(), Closed> {
    challenge(request, through)?;
    let snapshot = restore_capture::capture(pool, request)
        .await
        .map_err(|_| Closed::CpUnavailable)?;
    if snapshot.cut != through.map(|p| (p.txid, p.seq)) {
        return Err(Closed::SourceChanged);
    }
    seed::sink_actor::verification::send_section(socket, worker_parts(snapshot)?).await
}

#[derive(Default)]
struct Sections {
    snapshot: Option<[u8; 32]>,
    production: BTreeSet<Uuid>,
    counts: restore_capture::ActualHours,
    journal: bool,
    transition: Option<(Origin, Option<Position>)>,
    segments: Vec<SourceSegment>,
}

impl Sections {
    fn push(&mut self, part: Part, b: &Binding, c: Cursor) -> Result<(), Closed> {
        match part {
            Part::Cp {
                binding,
                cut,
                snapshot,
            } if binding == *b && cut == c && self.snapshot.is_none() => {
                self.snapshot = Some(snapshot);
            }
            Part::Production { id }
                if self.snapshot.is_some() && !self.journal && self.counts.is_empty() =>
            {
                if !self.production.insert(id) {
                    return Err(Closed::Envelope);
                }
            }
            Part::Actual {
                key,
                open,
                sealed,
                late,
                correction,
            } if !self.journal && !self.production.is_empty() => {
                let key = restore_capture::HourKey {
                    organization: key.organization,
                    project: key.project,
                    environment: key.environment,
                    source: key.source,
                    hour: key.hour,
                };
                if self
                    .counts
                    .insert(
                        key,
                        Totals {
                            open,
                            sealed,
                            late,
                            correction,
                        },
                    )
                    .is_some()
                {
                    return Err(Closed::Envelope);
                }
            }
            Part::Journal {
                binding,
                cut,
                seed_generations: 0,
            } if binding == *b && cut == c && !self.journal && !self.production.is_empty() => {
                self.journal = true
            }
            Part::PromotedJournal {
                binding,
                cut,
                parent,
                boundary,
            } if binding == *b && cut == c && !self.journal && !self.production.is_empty() => {
                self.journal = true;
                self.transition = Some((parent, boundary.map(position)));
            }
            Part::Segment {
                origin: o,
                from_hour,
                to_hour,
                from_cut,
                to_cut,
                sha256,
            } if self.journal => {
                self.segments.push(SourceSegment {
                    kind: SegmentKind::TrueHourly,
                    origin: origin(o),
                    from_cut: from_cut.map(position),
                    to_cut: to_cut.map(position),
                    from_hour,
                    to_hour,
                    sha256,
                    rows: Vec::new(),
                });
            }
            Part::Hourly {
                key,
                billable,
                diagnostic,
            } => {
                self.segments
                    .last_mut()
                    .ok_or(Closed::Envelope)?
                    .rows
                    .push(HourlyRow {
                        organization_id: key.organization,
                        project_id: key.project,
                        env_kind: key.environment,
                        source_class: key.source,
                        hour_utc: key.hour,
                        billable,
                        diagnostic,
                    });
            }
            _ => return Err(Closed::Envelope),
        }
        Ok(())
    }

    fn finish(
        self,
        inventory: Inventory,
        through: Option<Position>,
    ) -> Result<LedgerSnapshot, Closed> {
        let Inventory {
            request,
            required_cut,
            scope_pin,
            window,
            archive_from,
            archive_through,
            archive_digests,
            sealed_usage,
            organizations,
            exclusions,
        } = inventory;
        let route = route(&request, &window, through)?;
        if self.transition != route.transition
            || self.transition.is_some_and(|(_, cut)| cut != required_cut)
        {
            return Err(Closed::Provenance);
        }
        let active = origin(challenge(&route.active, through)?.0.target);
        let worker = WorkerSection::from_capture(Capture {
            request: route.active.clone(),
            cut: through.map(|p| (p.txid, p.seq)),
            rows: self.counts,
            production: self.production,
            digest: self.snapshot.ok_or(Closed::Partial)?,
        })
        .ok_or(Closed::Provenance)?;
        let receipts: Vec<_> = self.segments.iter().flat_map(|s| s.sha256).collect();
        let mut segments = self.segments.into_iter();
        let first = segments.next().ok_or(Closed::Partial)?;
        let source = HeldSource {
            body: Some(first),
            increments: segments.collect(),
            seed_generations: u32::from(route.transition.is_some()),
        };
        validate_chain(&request, through, &source, &route)?;
        let source_receipt = Receipt {
            request: request.clone(),
            cut: through,
            digest: sha256(&receipts),
        };
        let snapshot = LedgerSnapshot {
            scope_pin,
            request,
            required_cut,
            source,
            source_receipt,
            cp: worker.actuals,
            cp_receipt: worker.receipt,
            active,
            window,
            archive_from,
            archive_through,
            archive_digests,
            sealed_usage,
            organizations,
            production_environments: worker.production,
            exclusions,
        };
        // Check provenance before handing the result to the financial
        // comparison. A covered count mismatch stays a mismatch.
        if !hourly::bound(&snapshot) || !hourly::valid_segments(&snapshot) {
            return Err(Closed::Provenance);
        }
        Ok(snapshot)
    }
}

impl Inventory {
    /// Resolve the producer identity from independent operation status.
    /// On promotion the CP reader must already see the active generation.
    pub fn challenge(&self, through: Option<Position>) -> Result<(Binding, Cursor), Closed> {
        let path = route(&self.request, &self.window, through)?;
        if through < self.required_cut
            || !hourly::valid_cut(self.required_cut, self.request.epoch)
            || path
                .transition
                .is_some_and(|(_, cut)| cut != self.required_cut)
        {
            return Err(Closed::Provenance);
        }
        challenge(&path.active, through)
    }
}

mod actor;
mod checkpoint;
mod relay;
pub use actor::{LiveReplay, capture_pair, read_pinned};
pub use checkpoint::LiveCheckpoint;

#[cfg(test)]
mod tests;
