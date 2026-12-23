use super::*;
use chrono::{Duration, TimeZone};

const ORG: Uuid = Uuid::from_u128(1);
const OTHER: Uuid = Uuid::from_u128(2);

fn request() -> HourlyEvidenceRequest {
    let from_hour = Utc
        .with_ymd_and_hms(2026, 12, 1, 10, 0, 0)
        .single()
        .expect("hour");
    HourlyEvidenceRequest {
        operation_id: Uuid::from_u128(3),
        dataset_id: Uuid::from_u128(4),
        activation_id: Uuid::from_u128(5),
        epoch: 1,
        from_hour,
        to_hour: from_hour + Duration::hours(2),
        organization_scope: OrganizationScope::All,
    }
}

fn all(request: &HourlyEvidenceRequest) -> Scope<'static> {
    Scope {
        kind: "All",
        id: None,
        from: request.from_hour,
        to: request.to_hour,
    }
}

#[test]
fn empty_header_cannot_widen_a_single_organization_to_all() {
    let mut request = request();
    let mut scope = all(&request);
    assert!(scope.check(&request).is_ok());
    scope.kind = "One";
    scope.id = Some(ORG);
    assert!(scope.check(&request).is_err());
    request.organization_scope = OrganizationScope::One(ORG);
    assert!(scope.check(&request).is_ok());
    for (kind, id) in [
        ("All", None),
        ("All", Some(ORG)),
        ("One", None),
        ("One", Some(OTHER)),
        ("one", Some(ORG)),
    ] {
        scope.kind = kind;
        scope.id = id;
        assert!(scope.check(&request).is_err());
    }
}

#[test]
fn header_and_rows_require_the_exact_requested_interval() {
    let request = request();
    let mut scope = all(&request);
    scope.from += Duration::hours(1);
    assert!(scope.check(&request).is_err());
    scope.from = request.from_hour;
    scope.to += Duration::hours(1);
    assert!(scope.check(&request).is_err());
}

#[test]
fn data_stays_within_the_half_open_interval_and_organization() {
    let request = request();
    let mut scope = all(&request);
    assert!(scope.contains(OTHER, scope.from));
    scope.kind = "One";
    scope.id = Some(ORG);
    assert!(scope.contains(ORG, scope.from));
    assert!(scope.contains(ORG, scope.to - Duration::hours(1)));
    assert!(!scope.contains(OTHER, scope.from));
    assert!(!scope.contains(ORG, scope.from - Duration::hours(1)));
    assert!(!scope.contains(ORG, scope.from + Duration::minutes(1)));
    assert!(!scope.contains(ORG, scope.to));
}

#[test]
fn folded_only_is_a_single_unavailable_result() {
    assert!(matches!(
        header_reason("unavailable", Some("folded_only"), 1),
        Ok(Some(UnavailableReason::FoldedOnly))
    ));
    assert!(header_reason("unavailable", Some("folded_only"), 2).is_err());
    assert!(header_reason("header", Some("folded_only"), 1).is_err());
    assert!(matches!(header_reason("header", None, 1), Ok(None)));
}

#[test]
fn only_daily_discovery_can_omit_the_entire_origin() {
    let mut request = request();
    let cut = SourceCut {
        dataset_id: request.dataset_id,
        activation_id: request.activation_id,
        epoch: request.epoch,
        txid: None,
        seq: None,
    };
    assert!(same_origin(&request, &cut));
    request.activation_id = OTHER;
    assert!(!same_origin(&request, &cut));
    request.activation_id = Uuid::nil();
    request.dataset_id = Uuid::nil();
    assert!(!same_origin(&request, &cut));
    request.epoch = 0;
    assert!(!same_origin(&request, &cut));
    request.organization_scope = OrganizationScope::One(ORG);
    assert!(same_origin(&request, &cut));
}
