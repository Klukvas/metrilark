//! Restore step 9, R6 (metering.md «Ordinary lower-hour certificate / R6»):
//! the lowest hour a restore may correct is the ordinary bound of a
//! certificate the normal producer minted before the first restore, under
//! C=J. An archive `sealed_until`, a bootstrap or an unknown lower hour
//! never mints one, and a late row the CP accepted below the bound
//! invalidates it — all three are CLOSED, never a guessed hour.
//!
//! `seed_gap_actuals` is the CP side of the gap: the readonly worker-host
//! consumer's open, sealed, late and correction counts without window credits, per
//! key and hour, with tombstoned projects mapped. It is its own kind, never
//! the verify-15 read, and binds the operation and the organization scope
//! exactly: an empty `One` is never taken for `All`.

use super::adjudication::Position;
use crate::restore::cp_restore::ledger::gap::{ControlPlaneActuals, GapKey, ordinary_until};
use chrono::{DateTime, Utc};
use metrilark_metering::{OrganizationScope, OriginIdentity};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Who minted the certificate the restored CP holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificateSource {
    /// `ledger_record_ordinary_seal` in a normal C=J accounting cycle.
    NormalProducer,
    /// Derived from an archive's `sealed_until`.
    ArchiveSealed,
    Bootstrap,
}

/// `ledger_ordinary_seal` and the pointer to it, as the restored CP has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdinaryCertificate {
    pub certificate_id: Uuid,
    pub source: CertificateSource,
    /// Minted before the first restore of this operation.
    pub acquired_before_restore: bool,
    pub origin: OriginIdentity,
    pub cursor: Position,
    pub processed_until: DateTime<Utc>,
    /// The legacy inclusive last sealed hour key at mint time.
    pub sealed_until: Option<DateTime<Utc>>,
    pub ordinary_until: DateTime<Utc>,
    pub floor_p: DateTime<Utc>,
    pub continuity_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrdinaryBound {
    pub certificate_id: Uuid,
    pub ordinary_until: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundRefused {
    /// No certificate: the lower hour is unknown.
    NoCertificate,
    ArchiveOnly,
    Bootstrap,
    AcquiredAfterRestore,
    /// The stored bound is not the one its own processed position gives.
    UnsupportedBound,
    /// The CP accepted a late row below the bound after the mint.
    LateBelowBound,
}

/// The ordinary bound B, or why there is none. `late_hours` are the hours of
/// late accounting the restored CP recorded after the certificate.
pub fn ordinary_lower_bound(
    certificate: Option<&OrdinaryCertificate>,
    late_hours: &[DateTime<Utc>],
) -> Result<OrdinaryBound, BoundRefused> {
    let certificate = certificate.ok_or(BoundRefused::NoCertificate)?;
    match certificate.source {
        CertificateSource::NormalProducer => {}
        CertificateSource::ArchiveSealed => return Err(BoundRefused::ArchiveOnly),
        CertificateSource::Bootstrap => return Err(BoundRefused::Bootstrap),
    }
    if !certificate.acquired_before_restore {
        return Err(BoundRefused::AcquiredAfterRestore);
    }
    let origin = &certificate.origin;
    if certificate.certificate_id.is_nil()
        || certificate.continuity_id.is_nil()
        || origin.dataset_id.is_nil()
        || origin.activation_id.is_nil()
        || !super::valid_position(certificate.cursor, origin.epoch)
        || certificate
            .sealed_until
            .is_some_and(|hour| !super::aligned_hour(hour))
    {
        return Err(BoundRefused::UnsupportedBound);
    }
    let derived = ordinary_until(certificate.processed_until, certificate.sealed_until)
        .map_err(|_| BoundRefused::UnsupportedBound)?;
    if derived != certificate.ordinary_until || derived > certificate.floor_p {
        return Err(BoundRefused::UnsupportedBound);
    }
    if late_hours.iter().any(|hour| *hour < derived) {
        return Err(BoundRefused::LateBelowBound);
    }
    Ok(OrdinaryBound {
        certificate_id: certificate.certificate_id,
        ordinary_until: derived,
    })
}

/// Which consumer read produced a set of actuals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActualsKind {
    SeedGapActuals,
    SeedVerification,
}

/// One key and hour of the CP ledger, as the consumer read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActualRow {
    pub key: GapKey,
    pub open: i64,
    pub sealed: i64,
    pub late: i64,
    pub correction: i64,
    pub credits: i64,
}

/// The consumer's typed result, header and rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerActuals {
    pub kind: ActualsKind,
    pub operation_id: Uuid,
    pub scope: OrganizationScope,
    pub rows: Vec<ActualRow>,
    /// A deleted project's CP tombstone → the journal's project id.
    pub tombstones: BTreeMap<Uuid, Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActualsRefused {
    WrongKind,
    OtherOperation,
    /// The header's scope is not the requested one (an empty `One` is not `All`).
    WrongScope,
    /// A row of another organization under a `One` scope.
    RowOutsideScope,
    InvalidCounts,
    Overflow,
}

/// The CP net per key and hour for the gap of `operation_id` and `scope`,
/// plus the h0 retained overlap the caller measured on the journal.
pub fn seed_gap_actuals(
    actuals: &ConsumerActuals,
    operation_id: Uuid,
    scope: &OrganizationScope,
    overlap: BTreeMap<GapKey, i64>,
) -> Result<ControlPlaneActuals, ActualsRefused> {
    if actuals.kind != ActualsKind::SeedGapActuals {
        return Err(ActualsRefused::WrongKind);
    }
    if operation_id.is_nil() || actuals.operation_id != operation_id {
        return Err(ActualsRefused::OtherOperation);
    }
    if actuals.scope != *scope || matches!(scope,OrganizationScope::One(id) if id.is_nil()) {
        return Err(ActualsRefused::WrongScope);
    }
    for (key, units) in &overlap {
        if matches!(scope,OrganizationScope::One(org) if key.organization_id!=*org) {
            return Err(ActualsRefused::RowOutsideScope);
        }
        if *units < 0 {
            return Err(ActualsRefused::InvalidCounts);
        }
    }
    let mut wide: BTreeMap<GapKey, i128> = BTreeMap::new();
    for row in &actuals.rows {
        if let OrganizationScope::One(organization) = scope
            && row.key.organization_id != *organization
        {
            return Err(ActualsRefused::RowOutsideScope);
        }
        // A credit adjusts the admission threshold of a whole window.
        // A credit in an hourly consumer stream is a malformed projection.
        if row.credits != 0 || row.open < 0 || row.sealed < 0 || row.late < 0 {
            return Err(ActualsRefused::InvalidCounts);
        }
        let key = mapped_key(&row.key, &actuals.tombstones);
        *wide.entry(key).or_default() += row_net(row);
    }
    let net = wide
        .into_iter()
        .map(|(key, units)| i64::try_from(units).map(|units| (key, units)))
        .collect::<Result<_, _>>()
        .map_err(|_| ActualsRefused::Overflow)?;
    Ok(ControlPlaneActuals { net, overlap })
}

/// Signed, wide: a manual negative correction stays negative.
fn row_net(row: &ActualRow) -> i128 {
    i128::from(row.open)
        + i128::from(row.sealed)
        + i128::from(row.late)
        + i128::from(row.correction)
}

fn mapped_key(key: &GapKey, tombstones: &BTreeMap<Uuid, Uuid>) -> GapKey {
    match tombstones.get(&key.project_id) {
        Some(project_id) => GapKey {
            project_id: *project_id,
            ..key.clone()
        },
        None => key.clone(),
    }
}

#[cfg(test)]
#[path = "ordinary_tests.rs"]
mod tests;
