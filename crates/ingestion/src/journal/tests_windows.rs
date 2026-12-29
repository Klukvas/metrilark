use super::test_support::*;
use super::*;
use crate::{SourceClass, decision::resolve_batch};
use chrono::Duration;

#[tokio::test]
async fn event_and_business_windows_are_inclusive_below_strict_above() {
    for business in [false, true] {
        let hours = if business { 168 } else { 96 };
        for (offset, expected_duplicate) in [
            (-Duration::hours(hours) - Duration::microseconds(1), false),
            (-Duration::hours(hours), true),
            (Duration::hours(1) - Duration::microseconds(1), true),
            (Duration::hours(1), false),
        ] {
            let writer = journal();
            let submitted = event("window", instant(), business.then_some("order-window"));
            writer
                .write(request(std::slice::from_ref(&submitted), &writer))
                .await
                .expect("initial");
            let keys = writer.snapshot().keys;
            let seeded = if business {
                KeyMatches {
                    events: vec![],
                    businesses: vec![BusinessKey {
                        accepted_at: instant() + offset,
                        ..keys.businesses[0].clone()
                    }],
                }
            } else {
                KeyMatches {
                    events: vec![EventKey {
                        accepted_at: instant() + offset,
                        ..keys.events[0].clone()
                    }],
                    businesses: vec![],
                }
            };
            writer.seed_keys(seeded);
            let result = outcome(
                writer
                    .write(request(&[submitted], &writer))
                    .await
                    .expect("lookup"),
            );
            assert_eq!(duplicate(&result), expected_duplicate);
        }
    }
}
#[tokio::test]
async fn historical_same_id_rows_survive_utc_regression() {
    let writer = journal();
    let first = event("history", instant(), None);
    writer
        .write(request(std::slice::from_ref(&first), &writer))
        .await
        .expect("first");
    let later = instant() + Duration::hours(97);
    writer.clocks.set_utc(later);
    let second = event("history", later, None);
    assert!(accepted(&outcome(
        writer
            .write(request(&[second], &writer))
            .await
            .expect("new")
    )));
    writer.clocks.set_utc(instant() + Duration::minutes(30));
    let result = outcome(
        writer
            .write(request(&[first], &writer))
            .await
            .expect("old history"),
    );
    assert!(matches!(result,EventOutcome::Duplicate{accepted_at,..} if accepted_at==instant()));
    assert_eq!(writer.snapshot().keys.events.len(), 2);
}
#[tokio::test]
async fn version_mismatch_is_duplicate_observation_without_comparing_tags() {
    let writer = journal();
    let input = request(&[event("version", instant(), None)], &writer);
    writer.write(input.clone()).await.expect("initial");
    let key = writer.snapshot().keys.events[0].clone();
    let current = crate::pii::CLEANER_VERSION;
    for (fp_v, cleaner_version) in [(2, current), (1, current - 1)] {
        let fingerprint = VersionedTag {
            fp_v,
            cleaner_version,
            tag: [0; 16],
            ..key.fingerprint.clone()
        };
        let matches = KeyMatches {
            events: vec![EventKey {
                fingerprint,
                ..key.clone()
            }],
            businesses: vec![],
        };
        let plan = resolve_batch(&input, instant(), &matches).expect("mismatch");
        assert_eq!(plan.cleaner_mismatches, 1);
        assert!(duplicate(&plan.output.events[0].outcome));
        assert!(plan.records.is_empty());
    }
}
#[tokio::test]
async fn whole_request_budget_failure_leaves_no_staged_keys() {
    let writer = journal();
    let ctx = context();
    let context = IngestContext {
        budgets: BudgetSnapshot {
            available_record_bytes: 1,
            ..ctx.budgets
        },
        ..ctx
    };
    let input = input(
        &[
            event("first", instant(), None),
            event("second", instant(), None),
        ],
        SourceClass::TrustedServer,
        context,
        writer.clocks.monotonic(),
    );
    assert!(matches!(
        writer.write(input).await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::JournalFull,
            ..
        })
    ));
    assert!(writer.snapshot().records.is_empty());
    assert!(writer.snapshot().keys.events.is_empty());
}

#[tokio::test]
async fn missing_tariff_version_and_exhausted_key_budget_have_their_own_reasons() {
    let base = context();
    for (changed, reason) in [
        (
            IngestContext {
                tariff_versions: vec![],
                ..base.clone()
            },
            UnavailableReason::PlanVersionMissing,
        ),
        (
            IngestContext {
                budgets: BudgetSnapshot {
                    available_event_keys: 0,
                    ..base.budgets.clone()
                },
                ..base.clone()
            },
            UnavailableReason::KeyBudget,
        ),
    ] {
        let writer = journal();
        let input = input(
            &[event("reason", instant(), None)],
            SourceClass::TrustedServer,
            changed,
            writer.clocks.monotonic(),
        );
        let expected = WriteError::unavailable(reason, Persistence::NotWritten);
        assert_eq!(writer.write(input).await.unwrap_err(), expected);
        assert_eq!(reason.class(), crate::retry::RetryClass::Capacity);
        assert!(writer.snapshot().records.is_empty());
    }
}

#[tokio::test]
async fn contradictory_timezone_snapshot_is_a_consistency_error_not_a_coverage_race() {
    let base = context();
    let floor = "2026-11-10".parse().expect("date");
    for (timezone, reason) in [
        (
            TimezoneState {
                floor_date: Some(floor),
                floor_day_start: None,
                ..base.timezone.clone()
            },
            UnavailableReason::CpSnapshotInconsistent,
        ),
        (
            TimezoneState {
                floor_date: None,
                floor_day_start: Some(instant() - Duration::days(1)),
                ..base.timezone.clone()
            },
            UnavailableReason::CpSnapshotInconsistent,
        ),
        (
            TimezoneState {
                effective_at: Some(instant() + Duration::seconds(1)),
                ..base.timezone.clone()
            },
            UnavailableReason::ProjectSnapshot,
        ),
    ] {
        let writer = journal();
        let input = input(
            &[event("timezone", instant(), None)],
            SourceClass::TrustedServer,
            IngestContext {
                timezone,
                ..base.clone()
            },
            writer.clocks.monotonic(),
        );
        let expected = WriteError::unavailable(reason, Persistence::NotWritten);
        assert_eq!(writer.write(input).await.unwrap_err(), expected);
        assert!(writer.snapshot().records.is_empty());
    }
}
