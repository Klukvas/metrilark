//! Preserve the original hourly segment seals through one exact transition.
use super::super::segment_digest;
use super::{
    Closed, HeldSource, HourKey, HourlyEvidenceRequest, OrganizationScope, Origin, Part, Position,
    SourceSegment, WindowConsistency, challenge, hourly, origin, seed, wire_position,
};
use crate::restore::core::hourly_evidence::SegmentKind;

fn segment_parts(segment: SourceSegment) -> impl Iterator<Item = Part> {
    let o = segment.origin;
    let header = Part::Segment {
        origin: Origin {
            dataset_id: o.dataset_id,
            activation_id: o.activation_id,
            epoch: o.epoch,
        },
        from_hour: segment.from_hour,
        to_hour: segment.to_hour,
        from_cut: segment.from_cut.map(wire_position),
        to_cut: segment.to_cut.map(wire_position),
        sha256: segment.sha256,
    };
    std::iter::once(header).chain(segment.rows.into_iter().map(|r| Part::Hourly {
        key: HourKey {
            organization: r.organization_id,
            project: r.project_id,
            environment: r.env_kind,
            source: r.source_class,
            hour: r.hour_utc,
        },
        billable: r.billable,
        diagnostic: r.diagnostic,
    }))
}

/// The active identity and parent boundary come from independent status,
/// never from a producer selecting its own predecessor.
pub(super) struct Route {
    pub(super) active: HourlyEvidenceRequest,
    pub(super) transition: Option<(Origin, Option<Position>)>,
}

pub(super) fn route(
    request: &HourlyEvidenceRequest,
    window: &WindowConsistency,
    through: Option<Position>,
) -> Result<Route, Closed> {
    let parent = Origin {
        dataset_id: request.dataset_id,
        activation_id: request.activation_id,
        epoch: request.epoch,
    };
    parent.validate()?;
    match window {
        WindowConsistency::NotApplicable(na) => {
            metrilark_metering::accept_not_applicable(na).map_err(|_| Closed::Provenance)?;
            if na.restore_operation_id != request.operation_id
                || na.organization_scope != OrganizationScope::All
                || na.active != origin(parent)
            {
                return Err(Closed::Provenance);
            }
            Ok(Route {
                active: request.clone(),
                transition: None,
            })
        }
        WindowConsistency::VerifiedSeed(seed) => {
            metrilark_metering::accept_verified_seed(seed).map_err(|_| Closed::Provenance)?;
            let boundary = match (seed.cut_txid, seed.cut_seq) {
                (Some(txid), Some(seq)) => Some(Position { txid, seq }),
                (None, None) => None,
                _ => return Err(Closed::Partial),
            };
            if seed.operation_id != request.operation_id
                || seed.organization_scope != OrganizationScope::All
                || seed.target.dataset_id != parent.dataset_id
                || seed.target.activation_id == parent.activation_id
                || parent.epoch.checked_add(1) != Some(seed.target.epoch)
                || seed.seed_receipt_id.is_nil()
                || seed.input_receipt_id.is_nil()
                || seed.marker_receipt_id.is_nil()
                || seed.cp_snapshot_hash == [0; 32]
                || boundary > through
                || !hourly::valid_cut(boundary, parent.epoch)
            {
                return Err(Closed::Provenance);
            }
            Ok(Route {
                active: HourlyEvidenceRequest {
                    activation_id: seed.target.activation_id,
                    epoch: seed.target.epoch,
                    ..request.clone()
                },
                transition: Some((parent, boundary)),
            })
        }
    }
}

/// Ingestion side. No folding, re-sorting, interpolation or recalculation
/// of the original segment seals on behalf of the producer.
pub fn journal_parts(
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    source: HeldSource,
    window: &WindowConsistency,
) -> Result<impl Iterator<Item = Part>, Closed> {
    let route = route(request, window, through)?;
    let (binding, cut) = challenge(&route.active, through)?;
    validate_chain(request, through, &source, &route)?;
    let header = match route.transition {
        None => Part::Journal {
            binding,
            cut,
            seed_generations: 0,
        },
        Some((parent, boundary)) => Part::PromotedJournal {
            binding,
            cut,
            parent,
            boundary: boundary.map(wire_position),
        },
    };
    Ok(std::iter::once(header).chain(
        source
            .body
            .into_iter()
            .chain(source.increments)
            .flat_map(segment_parts),
    ))
}

pub(super) fn validate_chain(
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    source: &HeldSource,
    route: &Route,
) -> Result<(), Closed> {
    let (binding, _) = challenge(&route.active, through)?;
    let mut previous = None;
    let mut covered_until = request.from_hour;
    if source.seed_generations != u32::from(route.transition.is_some()) || source.body.is_none() {
        return Err(Closed::Provenance);
    }
    for (index, s) in source.body.iter().chain(&source.increments).enumerate() {
        let expected = match route.transition {
            Some((parent, boundary)) if s.to_cut <= boundary => parent,
            Some((_, boundary)) if index == 0 || previous < boundary => {
                return Err(Closed::Provenance);
            }
            _ => binding.target,
        };
        if s.kind != SegmentKind::TrueHourly
            || s.origin != origin(expected)
            || s.from_hour > covered_until
            || s.to_hour <= s.from_hour
            || !hourly::aligned(s.from_hour)
            || !hourly::aligned(s.to_hour)
            || s.rows.iter().any(|r| {
                r.hour_utc < s.from_hour
                    || r.hour_utc >= s.to_hour
                    || r.hour_utc < request.from_hour
                    || r.hour_utc >= request.to_hour
            })
            || !hourly::valid_cut(s.to_cut, expected.epoch)
            || (index > 0 && s.from_cut != previous)
            || (s.to_cut.is_none() && (index > 0 || !s.rows.is_empty() || s.from_cut.is_some()))
            || s.from_cut
                .is_some_and(|p| !hourly::valid_cut(Some(p), expected.epoch) || Some(p) >= s.to_cut)
            || s.to_cut > through
            || segment_digest(request, s) != s.sha256
        {
            return Err(Closed::Provenance);
        }
        previous = s.to_cut;
        covered_until = covered_until.max(s.to_hour);
    }
    if previous != through || covered_until < request.to_hour {
        return Err(Closed::Partial);
    }
    Ok(())
}

/// Ingestion service only, under a UID distinct from the ledger reader.
pub async fn send_journal(
    socket: tokio::net::UnixStream,
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    source: HeldSource,
    window: &WindowConsistency,
) -> Result<(), Closed> {
    seed::sink_actor::verification::send_section(
        socket,
        journal_parts(request, through, source, window)?,
    )
    .await
}
