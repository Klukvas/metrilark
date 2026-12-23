#![allow(clippy::unwrap_used, clippy::expect_used)]
//! E6 unit coverage for 3-02 S6 (no live services).

use chrono::{Duration, TimeZone, Utc};
use metrilark_processing::batch::WATERMARK_LAG;
use metrilark_processing::journal::WatermarkRing;
use metrilark_processing::mapping::{CURRENT_MAPPING_V, map_journal_event, quarantine_row};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::{
    EVENT_NAMES_DAILY_LIMIT, ExistingPropertyKey, HoldSet, LIVE_KEY_LIMIT, ObservedEventName,
    ObservedPropertyKey, admit_new_key, is_id_like_name, plan_event_names, plan_property_keys,
    worker_clock_override_or,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[cfg(feature = "test-hooks")]
use metrilark_processing::set_worker_clock;

fn day() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn obs_key(project: u128, key: &str) -> ObservedPropertyKey {
    ObservedPropertyKey {
        project_id: Uuid::from_u128(project),
        key: key.into(),
        events_7d: 1,
        max_daily_cardinality: 1,
        first_seen_on: day(),
        last_seen_on: day(),
        redacted_values_7d: 0,
    }
}

#[test]
fn e6_101st_live_with_deleted_is_auto_denied() {
    assert_eq!(LIVE_KEY_LIMIT, 100);
    let project = Uuid::from_u128(7);
    let mut existing = Vec::new();
    for i in 0..100 {
        existing.push(ExistingPropertyKey {
            project_id: project,
            key: format!("live{i}"),
            status: "allowed".into(),
            probable_identifier: false,
        });
    }
    for i in 0..5 {
        existing.push(ExistingPropertyKey {
            project_id: project,
            key: format!("deleted{i}"),
            status: "deleted".into(),
            probable_identifier: false,
        });
    }
    let planned = plan_property_keys(&existing, &[obs_key(7, "overflow")], &HoldSet::default());
    assert_eq!(planned[0].status, "auto_denied");
    assert!(planned[0].newly_auto_denied);
    assert!(matches!(
        admit_new_key(100),
        metrilark_processing::KeyAdmission::AutoDenied
    ));
}

#[test]
fn e6_100_live_plus_deleted_accepts_new() {
    let project = Uuid::from_u128(7);
    let mut existing = Vec::new();
    for i in 0..99 {
        existing.push(ExistingPropertyKey {
            project_id: project,
            key: format!("live{i}"),
            status: "allowed".into(),
            probable_identifier: false,
        });
    }
    for i in 0..12 {
        existing.push(ExistingPropertyKey {
            project_id: project,
            key: format!("deleted{i}"),
            status: "deleted".into(),
            probable_identifier: false,
        });
    }
    let planned = plan_property_keys(&existing, &[obs_key(7, "ok")], &HoldSet::default());
    assert_eq!(planned[0].status, "allowed");
}

#[test]
fn e6_upsert_does_not_rewrite_deleted() {
    let existing = vec![ExistingPropertyKey {
        project_id: Uuid::from_u128(1),
        key: "email".into(),
        status: "deleted".into(),
        probable_identifier: false,
    }];
    assert!(plan_property_keys(&existing, &[obs_key(1, "email")], &HoldSet::default()).is_empty());
}

#[test]
fn e6_second_pass_id_like_property_key_no_hook() {
    let id_like = "user-123456";
    let project = Uuid::from_u128(3);
    let first = plan_property_keys(&[], &[obs_key(3, id_like)], &HoldSet::default());
    assert!(first[0].newly_probable_identifier);
    let second = plan_property_keys(
        &[ExistingPropertyKey {
            project_id: project,
            key: id_like.into(),
            status: "allowed".into(),
            probable_identifier: true,
        }],
        &[obs_key(3, id_like)],
        &HoldSet::default(),
    );
    assert!(second[0].probable_identifier);
    assert!(!second[0].newly_probable_identifier);
}

#[test]
fn e6_deleted_key_absent_from_quarantine_payload() {
    use metrilark_processing::mapping::{BillClass, EnvKind, JournalEvent, SourceClass};
    let occurred = Utc
        .with_ymd_and_hms(2026, 11, 11, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let payload = format!(
        r#"{{"name":"pageview","occurred_at":{occurred},"project_tz":"UTC","day_start":"2026-11-11T00:00:00Z","config_version":1,"device_type":"desktop","properties":{{"secret":"x","ok":"y"}},"redacted_rules":{{}},"redacted_keys":{{"secret":1}},"removed_keys":["secret"]}}"#
    );
    let payload = Box::leak(payload.into_bytes().into_boxed_slice());
    let event = JournalEvent {
        organization_id: Uuid::nil(),
        project_id: Uuid::from_u128(1),
        environment_id: Uuid::from_u128(2),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: "evt-e6-q",
        accepted_at: Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: 1,
        journal_seq: 1,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: EnvKind::Production,
        bill_class: BillClass::Billable,
        payload,
    };
    let deleted = BTreeSet::from(["secret"]);
    let row = quarantine_row(
        &event,
        CURRENT_MAPPING_V,
        "TYPE_MISMATCH",
        "/properties/ok",
        &deleted,
    )
    .unwrap();
    assert!(!row.payload.contains("secret"));
    assert!(row.payload.contains("ok"));
}

#[test]
fn e6_deleted_key_absent_from_mapped_raw() {
    use metrilark_processing::mapping::{BillClass, EnvKind, JournalEvent, SourceClass};
    let occurred = Utc
        .with_ymd_and_hms(2026, 11, 11, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let payload = format!(
        r#"{{"name":"pageview","occurred_at":{occurred},"project_tz":"UTC","day_start":"2026-11-11T00:00:00Z","config_version":1,"device_type":"desktop","properties":{{"secret":"x","ok":"y"}},"redacted_rules":{{}},"redacted_keys":{{"secret":1}},"removed_keys":["secret"]}}"#
    );
    let payload = Box::leak(payload.into_bytes().into_boxed_slice());
    let event = JournalEvent {
        organization_id: Uuid::nil(),
        project_id: Uuid::from_u128(1),
        environment_id: Uuid::from_u128(2),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: "evt-e6",
        accepted_at: Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: 1,
        journal_seq: 1,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: EnvKind::Production,
        bill_class: BillClass::Billable,
        payload,
    };
    let deleted = BTreeSet::from(["secret"]);
    let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &deleted).unwrap();
    let blob = format!(
        "{:?}{:?}{:?}",
        mapped.row.properties, mapped.row.redacted_keys, mapped.row.removed_keys
    );
    assert!(!blob.contains("secret"));
}

#[test]
fn e6_held_key_is_not_filtered_by_deletion_snapshot() {
    // Hold lives in registry_hold; RegistrySnapshot only loads deletion_registry.
    let snap = RegistrySnapshot::default();
    assert!(snap.keys_for(Uuid::from_u128(9)).is_empty());
    let mut holds = HoldSet::default();
    holds
        .property_keys
        .insert((Uuid::from_u128(9), "held".into()));
    let planned = plan_property_keys(&[], &[obs_key(9, "held")], &holds);
    assert_eq!(planned.len(), 1);
    assert_eq!(planned[0].status, "allowed");
}

#[test]
fn e6_event_name_flags() {
    assert_eq!(EVENT_NAMES_DAILY_LIMIT, 500);
    assert!(is_id_like_name("550e8400-e29b-41d4-a716-446655440000"));
    let planned = plan_event_names(
        &BTreeMap::new(),
        &[ObservedEventName {
            project_id: Uuid::from_u128(1),
            name: "pageview".into(),
            events_7d: 1,
            source_class: "public_browser".into(),
            first_seen_on: day(),
            last_seen_on: day(),
            names_on_last_day: 501,
        }],
    );
    assert!(planned[0].over_daily_limit);
    assert!(planned[0].newly_over_daily_limit);
}

#[test]
fn e6_watermark_from_tk_minus_lag() {
    let mut ring = WatermarkRing::new();
    let t_k = Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 31).unwrap();
    let processed = ring.observe(t_k, 10, 10, None);
    assert_eq!(processed, t_k - Duration::from_std(WATERMARK_LAG).unwrap());
}

#[cfg(feature = "test-hooks")]
#[test]
fn e6_test_hooks_clock_determinizes_watermark_inputs() {
    use metrilark_processing::worker_now;
    let fixed = Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 31).unwrap();
    set_worker_clock(Some(fixed));
    assert_eq!(worker_now(), fixed);
    assert_eq!(worker_clock_override_or(Utc::now()), fixed);
    let mut ring = WatermarkRing::new();
    let processed = ring.observe(worker_now(), 1, 1, None);
    assert_eq!(processed, fixed - Duration::seconds(31));
    set_worker_clock(None);
}

#[cfg(not(feature = "test-hooks"))]
#[test]
fn e6_without_feature_clock_hook_absent() {
    // `set_worker_clock` is not compiled; override_or is identity.
    let pg = Utc::now();
    assert_eq!(worker_clock_override_or(pg), pg);
}
