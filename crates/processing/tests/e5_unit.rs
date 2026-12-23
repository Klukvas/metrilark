#![allow(clippy::unwrap_used, clippy::expect_used)]
//! E5 unit coverage for 3-02 S5 (no live services).

use chrono::Utc;
use metrilark_processing::errors::{WriteClass, classify_clickhouse_error};
use metrilark_processing::registry::{
    ORPHAN_AFTER, OrphanNote, OrphanTracker, RegistrySnapshot, SNAPSHOT_MAX_AGE,
};
use metrilark_processing::registry::{RegistryError, sqlx_error_class};
use metrilark_processing::resilience::ResilienceError;
use metrilark_processing::resilience::{
    SAFEGUARD_HOUR_MAX, SAFEGUARD_PACKET_MIN, SafeguardState, safeguard_should_stop,
};
use metrilark_processing::startup::StartupError;
use metrilark_processing::write::AnalyticsWriteError;
use metrilark_processing::{CURRENT_MAPPING_V, QuarantineRow};
use uuid::Uuid;

#[test]
fn e5_unknown_clickhouse_code_is_temporary() {
    let err = clickhouse::error::Error::BadResponse("Code: 999. SOME_UNKNOWN_CODE".into());
    assert_eq!(
        classify_clickhouse_error(&err),
        WriteClass::Temporary,
        "Q1: unknown → temporary"
    );
    let classified = AnalyticsWriteError::classify(err);
    assert!(classified.is_temporary());
}

#[test]
fn e5_interim_non_retryable_codes() {
    for code in [
        "TYPE_MISMATCH",
        "TOO_LARGE_STRING_SIZE",
        "CANNOT_PARSE_DATETIME",
    ] {
        let err = clickhouse::error::Error::BadResponse(format!("DB::Exception: {code}"));
        match classify_clickhouse_error(&err) {
            WriteClass::Deterministic { code: got } => {
                assert!(got.starts_with("CANNOT_PARSE_") || got == code)
            }
            other => panic!("{code} => {other:?}"),
        }
    }
}

#[test]
fn e5_safeguard_stops_without_cursor_semantics() {
    let rows: Vec<_> = (0..SAFEGUARD_PACKET_MIN + 1)
        .map(|i| quarantine_row(Uuid::from_u128(1 + (i % 4) as u128)))
        .collect();
    assert!(safeguard_should_stop(10_000, &rows, 0));
    let mut state = SafeguardState::default();
    state.record(Utc::now(), SAFEGUARD_HOUR_MAX + 1);
    assert!(state.hour_total() > SAFEGUARD_HOUR_MAX);
}

#[test]
fn e5_registry_regress_and_generation_fence() {
    let mut snap = RegistrySnapshot {
        registry_seq: 5,
        ..RegistrySnapshot::default()
    };
    assert!(snap.check_regress(5).is_ok());
    assert!(snap.check_regress(6).is_err());
    let project = Uuid::from_u128(3);
    snap.projects.insert(project, 2);
    assert!(snap.drops_event(Uuid::nil(), project, 2));
    assert!(!snap.drops_event(Uuid::nil(), project, 3));
}

#[test]
fn e5_orphan_tracker_seven_days() {
    let mut tracker = OrphanTracker::default();
    let project = Uuid::from_u128(11);
    let t0 = Utc::now();
    assert!(matches!(
        tracker.note_unknown(project, t0),
        OrphanNote::Alerted { .. }
    ));
    assert!(matches!(
        tracker.note_unknown(project, t0 + ORPHAN_AFTER),
        OrphanNote::ReadyForRegistry { .. }
    ));
}

#[test]
fn e5_mapping_v_refuse_message() {
    let err = StartupError::MappingTooNew {
        data: CURRENT_MAPPING_V + 1,
        worker: CURRENT_MAPPING_V,
    };
    assert!(err.to_string().contains("refusing start"));
}

#[test]
fn e5_snapshot_max_age_is_five_seconds() {
    assert_eq!(SNAPSHOT_MAX_AGE.as_secs(), 5);
}

#[test]
fn e5_bisect_unlocalized_is_stop_alert() {
    let err = ResilienceError::BisectUnlocalized;
    assert_eq!(err.to_string(), "clickhouse bisect could not localize row");
}

#[test]
fn e5_registry_error_keeps_closed_sqlx_class() {
    let err = RegistryError::from(sqlx::Error::PoolTimedOut);
    // Non-database sqlx failures collapse to the closed `db_error` token
    // (no `sqlx::Error::Variant` match under the processing source boundary).
    assert_eq!(err, RegistryError::Db("db_error"));
    assert_eq!(sqlx_error_class(&sqlx::Error::PoolTimedOut), "db_error");
    assert_eq!(err.to_string(), "deletion registry sql: db_error");
}

fn quarantine_row(project_id: Uuid) -> QuarantineRow {
    QuarantineRow {
        organization_id: Uuid::from_u128(1),
        project_id,
        environment_id: Uuid::from_u128(3),
        generation: 1,
        source_class: metrilark_processing::mapping::SourceClass::PublicBrowser,
        event_id: "e".into(),
        accepted_at: Utc::now(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 1)
            .unwrap_or_else(|| unreachable!()),
        journal_epoch: 1,
        journal_txid: 1,
        journal_seq: 1,
        ver: 1,
        mapping_v: 1,
        error_code: "payload_decode".into(),
        bill_class: metrilark_processing::mapping::BillClass::Billable,
        field_path: "payload".into(),
        payload: "{}".into(),
        batch_index: 0,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: metrilark_processing::mapping::EnvKind::Production,
    }
}
