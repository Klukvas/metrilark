//! Pure parts of the row readers: zone names and the plan state.
use super::super::rows::{entitlement_state, parse_zone};
use super::super::source::LoadError;
use crate::http::{EntitlementState, PlanEntitlements};
use chrono::{DateTime, Utc};

#[test]
fn a_zone_alias_of_the_allow_file_becomes_its_canonical_zone() {
    assert_eq!(parse_zone("Europe/Kiev"), Ok(chrono_tz::Europe::Kyiv));
    assert_eq!(parse_zone("Asia/Calcutta"), Ok(chrono_tz::Asia::Kolkata));
    assert_eq!(parse_zone("Europe/Kyiv"), Ok(chrono_tz::Europe::Kyiv));
    // Out of the file (it fails the offset check) but known to tzdata: a
    // project that already has it keeps working.
    assert!(
        !include_str!("../../../../../config/timezones.allow")
            .lines()
            .any(|line| line.starts_with("CET "))
    );
    assert_eq!(parse_zone("CET"), Ok(chrono_tz::CET));
    for junk in ["", "Mars/Olympus", "europe/kyiv", "Europe/Kyiv "] {
        assert_eq!(parse_zone(junk), Err(LoadError::Unavailable), "{junk:?}");
    }
}

fn plan(state: EntitlementState, from: Option<DateTime<Utc>>) -> PlanEntitlements {
    PlanEntitlements {
        quota: None,
        state,
        ingest_allowed_from: from,
        ingest_stops_at: from.map(|from| from + chrono::Duration::days(30)),
    }
}

#[test]
fn a_started_trial_without_a_plan_version_is_inconsistent_only_while_open() {
    let now = Utc::now();
    let started = Some(now - chrono::Duration::hours(1));
    let missing = entitlement_state(None, true, false, started);
    assert!(matches!(missing, EntitlementState::VersionMissing));
    let open = plan(missing, started);
    assert!(!open.valid(now), "503 cp_snapshot_inconsistent");
    assert!(!open.allows(now));
    // The 30 days are over: the stop it always was (429), not an endless 503.
    let expired = plan(missing, Some(now - chrono::Duration::days(31)));
    assert!(expired.valid(now) && !expired.allows(now));
    let ends = expired.ingest_stops_at.expect("stop");
    assert!(expired.valid(ends) && !expired.valid(ends - chrono::Duration::microseconds(1)));
    // No trial and no plan: nothing allows ingestion, a plain 429.
    let none = plan(entitlement_state(None, true, false, None), None);
    assert!(matches!(none.state, EntitlementState::Inactive));
    assert!(none.valid(now) && !none.allows(now));
    // A hold wins over everything, a version decides the rest.
    assert!(matches!(
        entitlement_state(None, true, true, started),
        EntitlementState::Hold
    ));
    assert!(matches!(
        entitlement_state(Some("trial"), true, false, started),
        EntitlementState::Trial {
            trial_eligible: true
        }
    ));
    assert!(matches!(
        entitlement_state(Some("paid"), false, false, started),
        EntitlementState::Paid
    ));
    assert!(matches!(
        entitlement_state(Some("internal"), false, false, started),
        EntitlementState::Internal
    ));
}

#[test]
fn equal_effective_boundaries_choose_the_higher_version_in_either_row_order() {
    use super::super::rows::newer_effective_at;
    let now = Utc::now();
    for versions in [[1, 3, 2], [2, 3, 1]] {
        let mut current = None;
        for version in versions {
            let candidate = (now, version);
            if newer_effective_at(current, candidate, now) {
                current = Some(candidate);
            }
        }
        assert_eq!(current, Some((now, 3)));
        assert!(!newer_effective_at(
            current,
            (now + chrono::Duration::seconds(1), 4),
            now
        ));
        assert!(!newer_effective_at(
            current,
            (now - chrono::Duration::seconds(1), 4),
            now
        ));
    }
}
