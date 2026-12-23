//! Bind both normalized projections to the verified section receipts.
//! Transport authentication and pinned peer checks happen before decoding.
use super::{LedgerSnapshot, Position, Receipt};
use crate::restore::core::hourly_evidence::{SegmentKind, SourceSegment};
use crate::restore::core::ordinary::{ActualRow, ActualsKind, ConsumerActuals};
use crate::restore::cp_restore::ledger::gap::GapKey;
use metrilark_metering::{
    HourlyEvidenceRequest, OrganizationScope,
    restore_capture::{ActualHours, Capture, HourKey, Totals, digest},
};
use ring::digest::{Context, SHA256};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug)]
pub struct WorkerSection {
    pub receipt: Receipt,
    pub actuals: ConsumerActuals,
    pub production: Vec<Uuid>,
}

impl WorkerSection {
    /// Use the worker's snapshot, never a later list of environments.
    pub fn from_capture(snapshot: Capture) -> Option<Self> {
        if snapshot.request.organization_scope != OrganizationScope::All
            || (snapshot.cut.is_none() && !snapshot.rows.is_empty())
            || snapshot.digest
                != digest(
                    &snapshot.request,
                    snapshot.cut,
                    &snapshot.rows,
                    &snapshot.production,
                )
        {
            return None;
        }
        let rows = snapshot
            .rows
            .into_iter()
            .map(|(key, n)| ActualRow {
                key: GapKey {
                    organization_id: key.organization,
                    project_id: key.project,
                    env_kind: key.environment,
                    source_class: key.source,
                    hour_utc: key.hour,
                },
                open: n.open,
                sealed: n.sealed,
                late: n.late,
                correction: n.correction,
                credits: 0,
            })
            .collect();
        let actuals = ConsumerActuals {
            kind: ActualsKind::SeedVerification,
            operation_id: snapshot.request.operation_id,
            scope: OrganizationScope::All,
            rows,
            tombstones: BTreeMap::new(),
        };
        let receipt = Receipt {
            request: snapshot.request,
            cut: snapshot.cut.map(|(txid, seq)| Position { txid, seq }),
            digest: snapshot.digest,
        };
        Some(Self {
            actuals,
            receipt,
            production: snapshot.production.into_iter().collect(),
        })
    }
}

pub(super) fn cp_digest(s: &LedgerSnapshot) -> Option<[u8; 32]> {
    let mut rows = ActualHours::new();
    let production: BTreeSet<_> = s.production_environments.iter().copied().collect();
    if production.len() != s.production_environments.len() {
        return None;
    }
    for r in &s.cp.rows {
        let project = *s
            .cp
            .tombstones
            .get(&r.key.project_id)
            .unwrap_or(&r.key.project_id);
        let key = HourKey {
            organization: r.key.organization_id,
            project,
            environment: r.key.env_kind.clone(),
            source: r.key.source_class.clone(),
            hour: r.key.hour_utc,
        };
        let n = Totals {
            open: r.open,
            sealed: r.sealed,
            late: r.late,
            correction: r.correction,
        };
        if r.credits != 0 || rows.insert(key, n).is_some() {
            return None;
        }
    }
    let cut = s.cp_receipt.cut;
    Some(digest(
        &s.cp_receipt.request,
        cut.map(|p| (p.txid, p.seq)),
        &rows,
        &production,
    ))
}

/// Canonical ordered projection of a held source section. Self-delimiting
/// JSON arrays avoid ambiguous text concatenation and preserve row order.
pub fn segment_digest(request: &HourlyEvidenceRequest, part: &SourceSegment) -> [u8; 32] {
    let mut hash = Context::new(&SHA256);
    hash.update(b"ledger-journal-verification-v1\0");
    let position = |p: Position| (p.txid, p.seq);
    let scope = match request.organization_scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    let header = json!([
        request.operation_id,
        request.dataset_id,
        request.activation_id,
        request.epoch,
        scope,
        request.from_hour,
        request.to_hour,
        part.kind == SegmentKind::TrueHourly,
        part.origin.dataset_id,
        part.origin.activation_id,
        part.origin.epoch,
        part.from_cut.map(position),
        part.to_cut.map(position),
        part.from_hour,
        part.to_hour,
        part.rows.len()
    ]);
    hash.update(header.to_string().as_bytes());
    for r in &part.rows {
        hash.update(
            json!([
                r.organization_id,
                r.project_id,
                r.env_kind,
                r.source_class,
                r.hour_utc,
                r.billable,
                r.diagnostic
            ])
            .to_string()
            .as_bytes(),
        );
    }
    let mut digest = [0; 32];
    digest.copy_from_slice(hash.finish().as_ref());
    digest
}

/// Independent manifest of the verified operation. It must come from
/// the authenticated actor, never be refreshed by a reader on mismatch.
pub fn scope_digest(s: &LedgerSnapshot) -> [u8; 32] {
    digest_scope(Scope {
        operation_id: s.request.operation_id,
        required_cut: s.required_cut,
        active: &s.active,
        generations: s.source.seed_generations,
        source: s.source_receipt.digest,
        worker: s.cp_receipt.digest,
        window: &s.window,
        archive_from: s.archive_from,
        archive_through: s.archive_through,
        organizations: &s.organizations,
        exclusions: &s.exclusions,
        archive_digests: &s.archive_digests,
        sealed_usage: &s.sealed_usage,
    })
}

struct Scope<'a> {
    operation_id: Uuid,
    required_cut: Option<Position>,
    active: &'a metrilark_metering::OriginIdentity,
    generations: u32,
    source: [u8; 32],
    worker: [u8; 32],
    window: &'a metrilark_metering::WindowConsistency,
    archive_from: chrono::NaiveDate,
    archive_through: chrono::NaiveDate,
    organizations: &'a BTreeSet<Uuid>,
    exclusions: &'a [metrilark_metering::ExclusionSpan],
    archive_digests: &'a BTreeMap<chrono::NaiveDate, [u8; 32]>,
    sealed_usage: &'a [serde_json::Value],
}

/// Bind the authenticated worker header and the independently held source
/// before consuming either stream. Replay recomputes both from actual rows.
impl super::transport::Inventory {
    pub(crate) fn bind_first(
        &mut self,
        segment: &SourceSegment,
        worker: [u8; 32],
    ) -> Result<(), metrilark_ingestion::budget_sampler::seed::Closed> {
        use metrilark_ingestion::budget_sampler::seed::Closed;
        let metrilark_metering::WindowConsistency::NotApplicable(status) = &self.window else {
            return Err(Closed::Scope);
        };
        if self.scope_pin != [0; 32]
            || self.request.epoch != 1
            || self.required_cut.is_none()
            || self.required_cut != segment.to_cut
            || segment.from_cut.is_some()
            || segment.sha256 == [0; 32]
            || worker == [0; 32]
        {
            return Err(Closed::Conflict);
        }
        self.scope_pin = digest_scope(Scope {
            operation_id: self.request.operation_id,
            required_cut: self.required_cut,
            active: &status.active,
            generations: 0,
            source: crate::restore::cp_restore::ledger::sha256(&segment.sha256),
            worker,
            window: &self.window,
            archive_from: self.archive_from,
            archive_through: self.archive_through,
            organizations: &self.organizations,
            exclusions: &self.exclusions,
            archive_digests: &self.archive_digests,
            sealed_usage: &self.sealed_usage,
        });
        Ok(())
    }
}

fn digest_scope(s: Scope<'_>) -> [u8; 32] {
    use metrilark_metering::{ReconcileExclusion, WindowConsistency};
    let mut hash = Context::new(&SHA256);
    hash.update(b"ledger-scope-v1\0");
    let status = match s.window {
        WindowConsistency::VerifiedSeed(seed) => json!([
            "seed",
            seed.operation_id,
            seed.seed_receipt_id,
            seed.input_receipt_id,
            seed.marker_receipt_id,
            seed.cp_snapshot_hash,
            seed.cut_txid,
            seed.cut_seq,
            seed.seed_image_window_units,
            seed.cp_seed_snapshot_plus_suffix
        ]),
        WindowConsistency::NotApplicable(na) => json!([
            "live",
            na.restore_operation_id,
            na.status_receipt_id,
            na.source_identity_matches,
            na.current_identity_matches,
            na.no_new_seed_operation
        ]),
    };
    hash.update(
        json!([
            s.operation_id,
            s.required_cut.map(|p| p.txid),
            s.required_cut.map(|p| p.seq),
            s.active.dataset_id,
            s.active.activation_id,
            s.active.epoch,
            s.generations,
            s.source,
            s.worker,
            status,
            s.archive_from,
            s.archive_through
        ])
        .to_string()
        .as_bytes(),
    );
    for id in s.organizations {
        hash.update(json!(["org", id]).to_string().as_bytes());
    }
    for span in s.exclusions {
        let reason = match span.reason {
            ReconcileExclusion::DeletionRegistry => "registry",
            ReconcileExclusion::DataGap => "data",
            ReconcileExclusion::LedgerGap => "ledger",
            ReconcileExclusion::RestoreGapVersusClickhouse => "restore",
        };
        hash.update(
            json!([
                reason,
                span.organization_id,
                span.project_id,
                span.from,
                span.to
            ])
            .to_string()
            .as_bytes(),
        );
    }
    for (day, pin) in s.archive_digests {
        hash.update(json!([day, pin]).to_string().as_bytes());
    }
    for usage in s.sealed_usage {
        hash.update(json!(["usage", usage]).to_string().as_bytes());
    }
    let mut digest = [0; 32];
    digest.copy_from_slice(hash.finish().as_ref());
    digest
}
