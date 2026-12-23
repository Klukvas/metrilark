//! R5 hourly verification vectors (stage-4 «Векторы R2–R7», row R5), with
//! the CP40h/journal30h restore taken from the bound to step 16.

use super::{
    HeldSource, Incomplete, SegmentKind, SourceSegment, Verify15, hourly_evidence, replay_evidence,
    verify15,
};
use crate::restore::core::adjudication::{
    ExposureState, ParentHighwater, Position, RecoverySuffix, adjudicate,
};
use crate::restore::core::ordinary::{
    CertificateSource, OrdinaryCertificate, ordinary_lower_bound,
};
use crate::restore::cp_restore::ledger::gap::{
    ControlPlaneActuals, GapProof, HeldCursor, Receipt, plan_corrections,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use metrilark_metering::{
    HourCount, HourlyEvidence, HourlyEvidenceRequest, HourlyRow, NotApplicable, OrganizationScope,
    OriginIdentity, UnavailableReason, VerifiedSeed, WindowConsistency, WindowConsistencyError,
};
use uuid::Uuid;

const ORG: Uuid = Uuid::from_u128(0xa);
const PROJECT: Uuid = Uuid::from_u128(0x10);
const OPERATION: Uuid = Uuid::from_u128(0x77);

/// The moment of the restore; the CP came back 40 h older, the journal kept 30 h.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, 3, 12, 0, 0).unwrap()
}

fn bound_hour() -> DateTime<Utc> {
    now() - Duration::hours(40)
}

fn retained_from() -> DateTime<Utc> {
    now() - Duration::hours(30)
}

fn origin() -> OriginIdentity {
    OriginIdentity {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        epoch: 1,
    }
}

fn request(from: DateTime<Utc>, to: DateTime<Utc>) -> HourlyEvidenceRequest {
    HourlyEvidenceRequest {
        operation_id: OPERATION,
        dataset_id: origin().dataset_id,
        activation_id: origin().activation_id,
        epoch: origin().epoch,
        from_hour: from,
        to_hour: to,
        organization_scope: OrganizationScope::All,
    }
}

fn hour_row(hour: DateTime<Utc>, billable: i64) -> HourlyRow {
    HourlyRow {
        organization_id: ORG,
        project_id: PROJECT,
        env_kind: "production".into(),
        source_class: "trusted_server".into(),
        hour_utc: hour,
        billable,
        diagnostic: 0,
    }
}

fn hours(from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    let count = (to - from).num_hours();
    (0..count)
        .map(|index| from + Duration::hours(index))
        .collect()
}

fn segment(
    from_cut: Option<u64>,
    to_cut: u64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> SourceSegment {
    SourceSegment {
        kind: SegmentKind::TrueHourly,
        origin: origin(),
        from_cut: from_cut.map(|txid| Position { txid, seq: 1 }),
        to_cut: Some(Position {
            txid: to_cut,
            seq: 1,
        }),
        from_hour: from,
        to_hour: to,
        rows: hours(from, to)
            .into_iter()
            .map(|hour| hour_row(hour, 2))
            .collect(),
        sha256: [u8::try_from(to_cut % 251).unwrap(); 32],
    }
}

/// The held old hourly body for the 10 lost hours, then the retained 30 h.
fn held() -> HeldSource {
    HeldSource {
        body: Some(segment(Some(50), 100, bound_hour(), retained_from())),
        increments: vec![segment(Some(100), 200, retained_from(), now())],
        seed_generations: 1,
    }
}

fn cut() -> Position {
    Position { txid: 200, seq: 1 }
}

fn verified_seed() -> WindowConsistency {
    WindowConsistency::VerifiedSeed(VerifiedSeed {
        operation_id: OPERATION,
        target: origin(),
        seed_receipt_id: Uuid::from_u128(0x51),
        input_receipt_id: Uuid::from_u128(0x52),
        marker_receipt_id: Uuid::from_u128(0x53),
        cp_snapshot_hash: [4; 32],
        cut_txid: Some(cut().txid),
        cut_seq: Some(cut().seq),
        organization_scope: OrganizationScope::All,
        seed_image_window_units: 80,
        cp_seed_snapshot_plus_suffix: 80,
    })
}

fn not_applicable(current_identity_matches: bool) -> WindowConsistency {
    WindowConsistency::NotApplicable(NotApplicable {
        restore_operation_id: OPERATION,
        active: origin(),
        status_receipt_id: Uuid::from_u128(150),
        source_identity_matches: true,
        current_identity_matches,
        no_new_seed_operation: true,
        organization_scope: OrganizationScope::All,
    })
}

fn cp_hours(counts: &[(DateTime<Utc>, i64)]) -> Vec<HourCount> {
    counts
        .iter()
        .map(|(hour, units)| HourCount {
            hour_utc: *hour,
            organization_id: ORG,
            project_id: Some(PROJECT),
            units: *units,
        })
        .collect()
}

#[test]
fn restore_verify_hourly_evidence_vectors() {
    cp40h_journal30h_full_hourly_reaches_step_16();
    equal_window_totals_with_wrong_hours_mismatch();
    folded_seeds_missing_body_and_gaps_are_unavailable();
    another_cut_origin_or_range_is_unavailable();
    folded_evidence_never_passes();
    live_unchanged_journal_needs_no_seed_but_hours();
}

/// R6 bound → R7 adjudication → corrections from the held hours → verify 15
/// passes, so step 16 may run.
fn cp40h_journal30h_full_hourly_reaches_step_16() {
    let request = request(bound_hour(), now());
    let corrected = cp40h_corrections(&request);
    assert_eq!(corrected.len(), 40, "10 held hours and 30 retained");
    let evidence = hourly_evidence(&request, cut(), &held());
    let outcome = verify15(
        &request,
        &evidence,
        &verified_seed(),
        &cp_hours(&corrected),
        &hours(bound_hour(), now()),
    );
    assert_eq!(outcome, Verify15::Pass);
    assert!(outcome.allows_unpause());
}

/// Normal-producer certificate B = now − 40 h, clear H, nothing after its cut.
fn cp40h_certificate() -> OrdinaryCertificate {
    OrdinaryCertificate {
        certificate_id: Uuid::from_u128(7),
        source: CertificateSource::NormalProducer,
        acquired_before_restore: true,
        origin: origin(),
        cursor: Position { txid: 50, seq: 1 },
        processed_until: bound_hour() + Duration::minutes(10),
        sealed_until: Some(bound_hour() - Duration::hours(1)),
        ordinary_until: bound_hour(),
        floor_p: bound_hour(),
        continuity_id: Uuid::from_u128(9),
    }
}

/// The corrections (hour, units) the adjudicated bound lets step 9 apply.
fn cp40h_corrections(request: &HourlyEvidenceRequest) -> Vec<(DateTime<Utc>, i64)> {
    let certificate = cp40h_certificate();
    let bound = ordinary_lower_bound(Some(&certificate), &[]).expect("bound");
    let highwater = ParentHighwater {
        state: ExposureState::KnownClear,
        origin: origin(),
        covered_cut: Some(cut()),
        qualified_floor_p: Some(now() - Duration::hours(1)),
        continuity_id: Some(certificate.continuity_id),
    };
    let suffix = RecoverySuffix {
        origin: origin(),
        after: Some(cut()),
        cut: None,
        count: 0,
        min_accepted_at: None,
        all_hours: true,
    };
    let adjudicated = adjudicate(Some(&highwater), &certificate, bound, &suffix, &[]).unwrap();
    let evidence = hourly_evidence(request, cut(), &held());
    let corrections = plan_corrections(
        &gap_proof(request, adjudicated.sha256),
        &evidence,
        &ControlPlaneActuals::default(),
        adjudicated.bound.ordinary_until,
    )
    .unwrap();
    corrections
        .iter()
        .map(|correction| (correction.key.hour_utc, correction.units))
        .collect()
}

fn gap_proof(request: &HourlyEvidenceRequest, exposure: [u8; 32]) -> GapProof {
    let receipt = |sha256| Receipt {
        id: Uuid::from_u128(3),
        sha256,
    };
    GapProof {
        operation_id: OPERATION,
        ordinary_certificate_id: Uuid::from_u128(7),
        held: HeldCursor {
            dataset_id: request.dataset_id,
            activation_id: request.activation_id,
            epoch: request.epoch,
            txid: Some(50),
            seq: Some(1),
        },
        actuals: receipt([1; 32]),
        source: receipt([2; 32]),
        exposure: receipt(exposure),
        scope: request.organization_scope.clone(),
        from_hour: request.from_hour,
        to_hour: request.to_hour,
        h0_hour: None,
    }
}

/// 2k+2k in the source, 4k+0 in the CP: the window agrees, two hours do not.
fn equal_window_totals_with_wrong_hours_mismatch() {
    let first = retained_from();
    let second = first + Duration::hours(1);
    let mut source = segment(Some(100), 200, first, second + Duration::hours(1));
    source.rows = vec![hour_row(first, 2000), hour_row(second, 2000)];
    let held = HeldSource {
        body: Some(source),
        increments: vec![],
        seed_generations: 0,
    };
    let request = request(first, second + Duration::hours(1));
    let evidence = hourly_evidence(&request, cut(), &held);
    let outcome = verify15(
        &request,
        &evidence,
        &verified_seed(),
        &cp_hours(&[(first, 4000)]),
        &[first, second],
    );
    assert_eq!(
        outcome,
        Verify15::Mismatch {
            hours: vec![first, second]
        }
    );
    assert!(!outcome.allows_unpause());
}

fn unavailable(
    held: &HeldSource,
    cut: Position,
    request: &HourlyEvidenceRequest,
) -> UnavailableReason {
    match hourly_evidence(request, cut, held) {
        HourlyEvidence::Unavailable(unavailable) => unavailable.reason,
        HourlyEvidence::Covered(_) => panic!("covered"),
    }
}

fn folded_seeds_missing_body_and_gaps_are_unavailable() {
    let request = request(bound_hour(), now());
    let mut folded = held();
    folded.body.as_mut().unwrap().kind = SegmentKind::FoldedSeed;
    assert_eq!(
        unavailable(&folded, cut(), &request),
        UnavailableReason::FoldedOnly
    );
    let reseeded = HeldSource {
        seed_generations: 2,
        ..held()
    };
    assert_eq!(
        unavailable(&reseeded, cut(), &request),
        UnavailableReason::InsufficientEvidence
    );
    let bodiless = HeldSource {
        body: None,
        ..held()
    };
    assert_eq!(
        unavailable(&bodiless, cut(), &request),
        UnavailableReason::MissingBody
    );
    let mut cut_gap = held();
    cut_gap.increments[0].from_cut = Some(Position { txid: 101, seq: 1 });
    assert_eq!(
        unavailable(&cut_gap, cut(), &request),
        UnavailableReason::InsufficientEvidence
    );
    let mut hour_gap = held();
    hour_gap.increments[0].from_hour = retained_from() + Duration::hours(2);
    assert_eq!(
        unavailable(&hour_gap, cut(), &request),
        UnavailableReason::InsufficientEvidence
    );
}

fn another_cut_origin_or_range_is_unavailable() {
    let request = request(bound_hour(), now());
    let older_cut = Position { txid: 150, seq: 1 };
    assert_eq!(
        unavailable(&held(), older_cut, &request),
        UnavailableReason::CutMismatch
    );
    let mut foreign = held();
    foreign.increments[0].origin.epoch = 2;
    assert_eq!(
        unavailable(&foreign, cut(), &request),
        UnavailableReason::UnknownOrigin
    );
    let beyond = self::request(bound_hour(), now() + Duration::hours(1));
    assert_eq!(
        unavailable(&held(), cut(), &beyond),
        UnavailableReason::OutsideCoverage
    );
}

fn folded_evidence_never_passes() {
    let request = request(bound_hour(), now());
    let mut folded = held();
    folded.body.as_mut().unwrap().kind = SegmentKind::FoldedSeed;
    let evidence = hourly_evidence(&request, cut(), &folded);
    let outcome = verify15(&request, &evidence, &verified_seed(), &[], &[]);
    assert_eq!(
        outcome,
        Verify15::Incomplete(Incomplete::Evidence(UnavailableReason::FoldedOnly))
    );
    assert!(!outcome.allows_unpause());
}

/// A live e1 PITR with no seed passes on the hours alone; a changed epoch
/// without its marker cannot claim `NotApplicable`, and `NotApplicable`
/// never excuses missing hours.
fn live_unchanged_journal_needs_no_seed_but_hours() {
    let request = request(retained_from(), now());
    let live = HeldSource {
        body: Some(segment(Some(100), 200, retained_from(), now())),
        increments: vec![],
        seed_generations: 0,
    };
    let evidence = hourly_evidence(&request, cut(), &live);
    let all = hours(retained_from(), now());
    let cp: Vec<(DateTime<Utc>, i64)> = all.iter().map(|hour| (*hour, 2)).collect();
    let pass = verify15(
        &request,
        &evidence,
        &not_applicable(true),
        &cp_hours(&cp),
        &all,
    );
    assert!(pass.allows_unpause());
    assert_eq!(
        verify15(
            &request,
            &evidence,
            &not_applicable(false),
            &cp_hours(&cp),
            &all
        ),
        Verify15::Incomplete(Incomplete::Window(
            WindowConsistencyError::NotApplicablePreconditions
        ))
    );
    let bodiless = HeldSource { body: None, ..live };
    let missing = hourly_evidence(&request, cut(), &bodiless);
    assert_eq!(
        verify15(
            &request,
            &missing,
            &not_applicable(true),
            &cp_hours(&cp),
            &all
        ),
        Verify15::Incomplete(Incomplete::Evidence(UnavailableReason::MissingBody))
    );
}

fn empty_source() -> HeldSource {
    HeldSource {
        body: Some(SourceSegment {
            kind: SegmentKind::TrueHourly,
            origin: origin(),
            from_cut: None,
            to_cut: None,
            from_hour: bound_hour(),
            to_hour: now(),
            rows: vec![],
            sha256: [17; 32],
        }),
        increments: vec![],
        seed_generations: 0,
    }
}

fn promoted() -> OriginIdentity {
    OriginIdentity {
        activation_id: Uuid::from_u128(3),
        epoch: 2,
        ..origin()
    }
}

#[test]
fn an_explicit_empty_body_proves_bottom_and_still_compares_every_hour() {
    let request = request(bound_hour(), now());
    let mut source = empty_source();
    let evidence = replay_evidence(&request, None, &source, None);
    let HourlyEvidence::Covered(covered) = &evidence else {
        panic!("sealed empty body unavailable")
    };
    assert_eq!(
        (covered.source_cut.txid, covered.source_cut.seq),
        (None, None)
    );
    assert_eq!(covered.source_cut.activation_id, origin().activation_id);
    assert!(!covered.source_snapshot_id.is_empty() && covered.rows.is_empty());
    let requested = hours(bound_hour(), now());
    let status = not_applicable(true);
    assert_eq!(
        verify15(&request, &evidence, &status, &[], &requested),
        Verify15::Pass
    );
    assert_eq!(
        verify15(
            &request,
            &evidence,
            &status,
            &cp_hours(&[(bound_hour(), 1)]),
            &requested
        ),
        Verify15::Mismatch {
            hours: vec![bound_hour()]
        }
    );
    source
        .increments
        .push(segment(None, cut().txid, bound_hour(), now()));
    assert!(matches!(
        hourly_evidence(&request, cut(), &source),
        HourlyEvidence::Covered(_)
    ));
    assert!(matches!(
        replay_evidence(&request, None, &source, None),
        HourlyEvidence::Unavailable(_)
    ));
}

#[test]
fn missing_unsealed_or_out_of_scope_body_does_not_prove_bottom() {
    let request = request(bound_hour(), now());
    for case in 0..10 {
        let mut source = empty_source();
        let body = source.body.as_mut().unwrap();
        match case {
            0 => source.body = None,
            1 => body.sha256 = [0; 32],
            2 => body.from_cut = Some(cut()),
            3 => body.rows.push(hour_row(bound_hour(), 0)),
            4 => body.origin.activation_id = Uuid::nil(),
            5 => body.kind = SegmentKind::FoldedSeed,
            6 => body.from_hour += Duration::hours(1),
            7 => body.to_hour -= Duration::hours(1),
            8 => source.increments.push(body.clone()),
            _ => body.to_cut = Some(Position { txid: 0, seq: 0 }),
        }
        assert!(
            matches!(
                replay_evidence(&request, None, &source, None),
                HourlyEvidence::Unavailable(_)
            ),
            "case {case}"
        );
    }
}

#[test]
fn promotion_from_bottom_requires_the_parent_then_only_the_child() {
    let request = request(bound_hour(), now());
    let active = promoted();
    let transition = Some((&active, None));
    let mut source = HeldSource {
        seed_generations: 1,
        ..empty_source()
    };
    let HourlyEvidence::Covered(empty) = replay_evidence(&request, None, &source, transition)
    else {
        panic!("parent bottom is a real boundary")
    };
    assert_eq!(empty.source_cut.activation_id, active.activation_id);
    assert_eq!((empty.source_cut.txid, empty.source_cut.seq), (None, None));

    let mut first = segment(None, cut().txid, bound_hour(), now());
    first.origin = active.clone();
    let end = Position {
        txid: cut().txid,
        seq: (1_i64 << 40) + 1,
    };
    first.to_cut = Some(end);
    source.increments.push(first.clone());
    let HourlyEvidence::Covered(nonempty) =
        replay_evidence(&request, Some(end), &source, transition)
    else {
        panic!("valid first child increment")
    };
    assert_eq!(nonempty.rows.len(), 40);
    assert_eq!(nonempty.source_cut.epoch, active.epoch);
    assert_eq!(nonempty.source_cut.seq, Some(end.seq));
    for case in 0..8 {
        let mut bad = source.clone();
        match case {
            0 => bad.body = None,
            1 => bad.body = Some(first.clone()),
            2 => bad.body.as_mut().unwrap().origin = active.clone(),
            3 => bad.increments[0].origin = origin(),
            4 => bad.increments[0].from_cut = Some(cut()),
            5 => bad.increments[0].to_cut = None,
            6 => bad.seed_generations = 0,
            _ => bad.increments.insert(0, empty_source().body.unwrap()),
        }
        assert!(
            matches!(
                replay_evidence(&request, Some(end), &bad, transition),
                HourlyEvidence::Unavailable(_)
            ),
            "case {case}"
        );
    }
}

#[test]
fn nonempty_boundary_must_be_an_exact_parent_segment_end() {
    let request = request(bound_hour(), now());
    let active = promoted();
    let mut source = held();
    let boundary = source.body.as_ref().unwrap().to_cut;
    source.increments[0].origin = active.clone();
    let check = |source, boundary| {
        replay_evidence(&request, Some(cut()), source, Some((&active, boundary)))
    };
    assert!(matches!(
        check(&source, boundary),
        HourlyEvidence::Covered(_)
    ));
    for txid in [99, 101, 201] {
        assert!(matches!(
            check(&source, Some(Position { txid, seq: 1 })),
            HourlyEvidence::Unavailable(_)
        ));
    }
    let complete = held();
    // Even when every segment has a valid parent identity, an unreached
    // boundary cannot lend the source a new activation.
    assert!(matches!(
        check(&complete, Some(Position { txid: 201, seq: 1 })),
        HourlyEvidence::Unavailable(_)
    ));
    assert!(matches!(
        check(&complete, Some(cut())),
        HourlyEvidence::Covered(_)
    ));
}
