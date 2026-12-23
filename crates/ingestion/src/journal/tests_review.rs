//! Regressions from the independent preparation reviews.
use super::*;
use super::{fake::*, test_support::*};
use crate::{SourceClass, decision::resolve_batch};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

fn east_switch() -> DateTime<Utc> {
    "2026-11-12T11:00:00Z".parse().expect("switch")
}
fn east_state(materialized: bool) -> TimezoneState {
    let old = chrono_tz::Pacific::Pago_Pago;
    let new = chrono_tz::Pacific::Kiritimati;
    TimezoneState {
        timezone: if materialized { new } else { old },
        floor_date: materialized.then(|| "2026-11-12".parse().expect("date")),
        floor_day_start: materialized.then(east_switch),
        effective_at: materialized.then(east_switch),
        pending: (!materialized).then(|| TimezoneSwitch {
            timezone: new,
            effective_at: east_switch(),
        }),
    }
}
async fn east_record(materialized: bool, now: DateTime<Utc>) -> (chrono::NaiveDate, Value) {
    let writer = journal();
    writer.clocks.set_utc(now);
    let context = IngestContext {
        timezone: east_state(materialized),
        ..context()
    };
    write_with(
        &writer,
        &[event("east", now, None)],
        SourceClass::TrustedServer,
        context,
    )
    .await;
    let record = &writer.snapshot().records[0];
    (
        record.analytic_date,
        serde_json::from_slice(&record.payload).expect("payload"),
    )
}
#[tokio::test]
async fn east_pending_switch_does_not_backdate_new_day_before_activation() {
    let (date, payload) = east_record(false, east_switch() - Duration::milliseconds(1)).await;
    assert_eq!(date.to_string(), "2026-11-11");
    assert_eq!(payload["day_start"], "2026-11-11T11:00:00Z");
    assert_eq!(payload["project_tz"], "Pacific/Pago_Pago");
    for materialized in [false, true] {
        let (date, payload) = east_record(materialized, east_switch()).await;
        assert_eq!(date.to_string(), "2026-11-13");
        assert_eq!(payload["day_start"], "2026-11-12T11:00:00Z");
        assert_eq!(payload["project_tz"], "Pacific/Kiritimati");
    }
}
#[tokio::test]
async fn east_day_start_advances_at_next_new_zone_midnight() {
    let midnight = "2026-11-13T10:00:00Z".parse().expect("midnight");
    for materialized in [false, true] {
        let (date, payload) = east_record(materialized, midnight - Duration::milliseconds(1)).await;
        assert_eq!(date.to_string(), "2026-11-13");
        assert_eq!(payload["day_start"], "2026-11-12T11:00:00Z");
        let (date, payload) = east_record(materialized, midnight).await;
        assert_eq!(date.to_string(), "2026-11-14");
        assert_eq!(payload["day_start"], "2026-11-13T10:00:00Z");
    }
}
#[tokio::test]
async fn materialized_east_snapshot_refuses_earlier_primary_time() {
    let writer = journal();
    writer
        .clocks
        .set_utc(east_switch() - Duration::milliseconds(1));
    let context = IngestContext {
        timezone: east_state(true),
        ..context()
    };
    let input = input(
        &[event("old-primary", east_switch(), None)],
        SourceClass::TrustedServer,
        context,
        writer.clocks.monotonic(),
    );
    assert_cache_refusal(writer.write(input).await);
    assert!(writer.snapshot().records.is_empty());
    assert!(writer.snapshot().keys.events.is_empty());
}
fn business_input(writer: &FakeJournal, collision: bool) -> WriteInput {
    let input = request(
        &[event("new-business-id", instant(), Some("order"))],
        writer,
    );
    let mut prepared = input.candidates[0].prepared.clone().expect("prepared");
    // A candidate under kid B equals stored X/kid A; its other kid A tag is Y.
    prepared.business_tags = vec![
        VersionedTag {
            kid: 2,
            fp_v: 1,
            cleaner_version: 1,
            tag: if collision { [7; 16] } else { [9; 16] },
        },
        VersionedTag {
            kid: 1,
            fp_v: 1,
            cleaner_version: 1,
            tag: [8; 16],
        },
    ];
    WriteInput {
        candidates: vec![Candidate {
            prepared: Ok(prepared),
            ..input.candidates[0].clone()
        }],
        ..input
    }
}
fn stored_business() -> KeyMatches {
    KeyMatches {
        events: vec![],
        businesses: vec![BusinessKey {
            environment_id: tenant(SourceClass::TrustedServer).environment_id,
            name: "purchase".into(),
            accepted_at: instant(),
            original_event_id: "original-business-id".into(),
            fingerprint: VersionedTag {
                kid: 1,
                fp_v: 1,
                cleaner_version: 1,
                tag: [7; 16],
            },
        }],
    }
}
fn assert_original_business(outcome: &EventOutcome) {
    assert_eq!(
        *outcome,
        EventOutcome::Duplicate {
            accepted_at: instant(),
            original_event_id: Some("original-business-id".into()),
            business_key_duplicate: true
        }
    );
}
#[test]
fn business_identity_uses_equal_tag_even_with_different_kid() {
    let writer = journal();
    let matches = stored_business();
    let plan =
        resolve_batch(&business_input(&writer, true), instant(), &matches).expect("cross kid");
    assert_original_business(&plan.output.events[0].outcome);
    assert!(plan.records.is_empty());
    let plan =
        resolve_batch(&business_input(&writer, false), instant(), &matches).expect("different tag");
    assert!(accepted(&plan.output.events[0].outcome));
    assert_eq!(plan.records.len(), 1);
}
#[tokio::test]
async fn fake_business_lookup_uses_tag_without_kid_and_never_double_writes() {
    let writer = journal();
    let original = original_business_input(&writer);
    writer.write(original).await.expect("original commit");
    for _ in 0..2 {
        let output = writer
            .write(business_input(&writer, true))
            .await
            .expect("business duplicate");
        assert_original_business(&output.events[0].outcome);
    }
    assert_eq!(writer.snapshot().records.len(), 1);
    assert_eq!(writer.snapshot().keys.businesses.len(), 1);
    let output = writer
        .write(business_input(&writer, false))
        .await
        .expect("different tag");
    assert!(accepted(&output.events[0].outcome));
    assert_eq!(writer.snapshot().records.len(), 2);
}
fn original_business_input(writer: &FakeJournal) -> WriteInput {
    let input = request(
        &[event("original-business-id", instant(), Some("order"))],
        writer,
    );
    let mut prepared = input.candidates[0].prepared.clone().expect("prepared");
    prepared.business_tags = vec![stored_business().businesses[0].fingerprint.clone()];
    WriteInput {
        candidates: vec![Candidate {
            prepared: Ok(prepared),
            ..input.candidates[0].clone()
        }],
        ..input
    }
}
pub(super) fn assert_invalid_input(result: Result<WriteOutput, WriteError>) {
    assert!(matches!(
        result,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::InvalidWriteInput,
            persistence: Persistence::NotWritten,
        })
    ));
}
pub(super) fn assert_cache_refusal(result: Result<WriteOutput, WriteError>) {
    assert!(matches!(
        result,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::ProjectSnapshot,
            persistence: Persistence::NotWritten,
            ..
        })
    ));
}
