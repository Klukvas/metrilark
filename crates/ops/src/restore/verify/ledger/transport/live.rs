//! Actor-side recovery of a complete first-generation hourly body. No
//! inferred tail: a later cut requires independent retained increments.
use super::{
    ArtifactKind, Closed, HeldSource, HourlyEvidenceRequest, Position, SeedStore, SegmentKind,
    SourceSegment, WindowConsistency, challenge, origin, route, seed, validate_chain,
};
use crate::restore::cp_restore::ledger::held::{original_hours, project_hours};
use crate::restore::verify::ledger::segment_digest;
use seed::sink_actor::gap::ReceiptRef;
use uuid::Uuid;

/// Caller supplies the original exposure and status pins from the restore
/// operation and a fresh confirmation of the original sampler baseline.
/// This only supplies the journal section, never the independent CP proof.
pub fn read_live_hours(
    store: &SeedStore,
    operation: &seed::Operation,
    exposure: ReceiptRef,
    status_pin: Uuid,
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    window: &WindowConsistency,
) -> Result<HeldSource, Closed> {
    operation.validate()?;
    let WindowConsistency::NotApplicable(live) = window else {
        return Err(Closed::Provenance);
    };
    let (binding, cursor) = challenge(request, through)?;
    let route = route(request, window, through)?;
    if binding != operation.binding(ArtifactKind::SeedVerification)
        || binding.target.epoch != 1
        || cursor != operation.source.frozen_cut
        || cursor.position.is_none()
        || live.status_receipt_id != status_pin
    {
        return Err(Closed::Conflict);
    }
    let check = || {
        let baseline = store.read_live(binding.operation_id, binding.target, status_pin)?;
        if !baseline.first_generation_at(cursor) {
            return Err(Closed::Coverage);
        }
        Ok(())
    };
    check()?;
    let source = seal(
        request,
        through,
        &route,
        original_hours(store, operation, exposure)?,
    )?;
    check()?;
    Ok(source)
}

/// Independent journal producer for the first capture only. The actor
/// supplies a digest from the original held files, never any hourly rows.
/// A mismatch cannot trigger a new baseline or a replacement body.
pub async fn read_current_hours(
    sampler: &sqlx::PgPool,
    baseline: &seed::LiveBaseline,
    status_pin: Uuid,
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    expected: [u8; 32],
) -> Result<(HeldSource, WindowConsistency), Closed> {
    let (binding, cut) = challenge(request, through)?;
    if expected == [0; 32] {
        return Err(Closed::Provenance);
    }
    let (counts, status) = baseline
        .read_exact_hours(&sampler.connect_options(), &binding, cut, status_pin)
        .await?;
    let route = route(request, &status, through)?;
    let source = seal(request, through, &route, project_hours(counts)?)?;
    if source.body.as_ref().map(|body| body.sha256) != Some(expected) {
        return Err(Closed::Conflict);
    }
    Ok((source, status))
}

pub(super) fn seal(
    request: &HourlyEvidenceRequest,
    through: Option<Position>,
    route: &super::journal::Route,
    rows: Vec<metrilark_metering::HourlyRow>,
) -> Result<HeldSource, Closed> {
    let (binding, _) = challenge(request, through)?;
    let mut body = SourceSegment {
        kind: SegmentKind::TrueHourly,
        origin: origin(binding.target),
        from_cut: None,
        to_cut: through,
        from_hour: binding.scope.from_hour,
        to_hour: binding.scope.to_hour,
        rows,
        sha256: [0; 32],
    };
    body.sha256 = segment_digest(request, &body);
    let source = HeldSource {
        body: Some(body),
        increments: Vec::new(),
        seed_generations: 0,
    };
    validate_chain(request, through, &source, route)?;
    Ok(source)
}
