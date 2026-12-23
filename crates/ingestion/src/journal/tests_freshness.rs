use super::{test_support::*, *};
use crate::{SourceClass, decision::resolve_batch};
use chrono::Duration;
use std::sync::Arc;

#[tokio::test]
async fn primary_received_at_on_or_after_cp_deadline_has_no_write_plan_or_keys() {
    // Same 5 s class; the cause follows the key channel (backend TTL / public stale window).
    for (source, reason) in [
        (
            SourceClass::TrustedServer,
            UnavailableReason::BackendKeyTtlExpired,
        ),
        (
            SourceClass::PublicBrowser,
            UnavailableReason::StaleIfErrorPublicId,
        ),
    ] {
        for offset in [0, 1] {
            let writer = journal();
            let deadline = instant() + Duration::seconds(60);
            let received = deadline + Duration::microseconds(offset);
            writer.clocks.set_utc(received);
            let input = input(
                &[event("expired", received, Some("order"))],
                source,
                IngestContext {
                    cp_valid_until: deadline,
                    ..context()
                },
                writer.clocks.monotonic(),
            );
            let expected = WriteError::unavailable(reason, Persistence::NotWritten);
            assert_eq!(
                resolve_batch(&input, received, &KeyMatches::default()).unwrap_err(),
                expected
            );
            assert_eq!(writer.write(input).await.unwrap_err(), expected);
            assert_empty(&writer);
        }
    }
}
#[tokio::test]
async fn stale_or_missing_budget_snapshot_is_capacity_class_not_cp_evidence() {
    let base = context();
    for (coverage, reason) in [
        // Window ended (snapshot older than its 30 s validity) at or before now.
        (
            Coverage {
                from: instant() - Duration::seconds(60),
                until: instant(),
            },
            UnavailableReason::BudgetSnapshotStale,
        ),
        // No snapshot has been published for this instant yet.
        (
            Coverage {
                from: instant() + Duration::seconds(1),
                until: instant() + Duration::seconds(31),
            },
            UnavailableReason::BudgetSnapshotMissing,
        ),
    ] {
        let writer = journal();
        let input = input(
            &[event("budget-snapshot", instant(), Some("order"))],
            SourceClass::TrustedServer,
            IngestContext {
                budgets: BudgetSnapshot {
                    coverage,
                    ..base.budgets.clone()
                },
                ..base.clone()
            },
            writer.clocks.monotonic(),
        );
        let expected = WriteError::unavailable(reason, Persistence::NotWritten);
        assert_eq!(
            resolve_batch(&input, instant(), &KeyMatches::default()).unwrap_err(),
            expected
        );
        assert_eq!(writer.write(input).await.unwrap_err(), expected);
        assert_eq!(reason.class(), crate::retry::RetryClass::Capacity);
        assert_empty(&writer);
    }
}
#[tokio::test]
async fn budget_snapshot_failure_wins_over_simultaneous_cp_evidence_failure() {
    let base = context();
    let writer = journal();
    let input = input(
        &[event("both", instant(), None)],
        SourceClass::TrustedServer,
        IngestContext {
            cp_valid_until: instant(), // evidence ends exactly at primary now
            coverage: Coverage {
                from: instant() - Duration::days(2),
                until: instant(),
            },
            budgets: BudgetSnapshot {
                coverage: Coverage {
                    from: instant() - Duration::seconds(60),
                    until: instant(),
                },
                ..base.budgets.clone()
            },
            ..base
        },
        writer.clocks.monotonic(),
    );
    let expected = WriteError::unavailable(
        UnavailableReason::BudgetSnapshotStale,
        Persistence::NotWritten,
    );
    assert_eq!(
        resolve_batch(&input, instant(), &KeyMatches::default()).unwrap_err(),
        expected
    );
    assert_eq!(writer.write(input).await.unwrap_err(), expected);
    assert_empty(&writer);
}
fn assert_empty(writer: &fake::FakeJournal) {
    let snapshot = writer.snapshot();
    assert!(snapshot.records.is_empty());
    assert!(snapshot.keys.events.is_empty());
    assert!(snapshot.keys.businesses.is_empty());
}

#[tokio::test]
async fn primary_pause_before_or_at_received_at_refuses_entire_plan() {
    for offset in [-1, 0] {
        let writer = journal();
        let input = input(
            &[event("paused", instant(), Some("order"))],
            SourceClass::TrustedServer,
            IngestContext {
                cp_valid_until: instant() + Duration::seconds(60),
                ingest_paused_at: Some(instant() + Duration::microseconds(offset)),
                ..context()
            },
            writer.clocks.monotonic(),
        );
        let expected = WriteError::Refused {
            code: RefusalCode::QuotaExceeded,
            retry_after: 300,
        };
        assert_eq!(
            resolve_batch(&input, instant(), &KeyMatches::default()).unwrap_err(),
            expected
        );
        assert_eq!(writer.write(input).await.unwrap_err(), expected);
        assert_empty(&writer);
    }
}

#[tokio::test]
async fn primary_before_cp_deadline_and_future_pause_still_accepts() {
    let writer = journal();
    let input = input(
        &[event("valid", instant(), None)],
        SourceClass::TrustedServer,
        IngestContext {
            cp_valid_until: instant() + Duration::microseconds(1),
            ingest_paused_at: Some(instant() + Duration::microseconds(1)),
            ..context()
        },
        writer.clocks.monotonic(),
    );
    assert!(accepted(&outcome(
        writer.write(input).await.expect("fresh snapshot")
    )));
}

#[test]
fn prepared_binding_cannot_swap_cp_deadline_or_pause_without_preparing_again() {
    let writer = journal();
    let input = request(&[event("bound", instant(), None)], &writer);
    for context in [
        IngestContext {
            cp_valid_until: context().cp_valid_until + Duration::seconds(1),
            ..context()
        },
        IngestContext {
            ingest_paused_at: Some(instant() + Duration::seconds(1)),
            ..context()
        },
    ] {
        let swapped = WriteInput {
            context: Arc::new(context),
            ..input.clone()
        };
        assert!(matches!(
            resolve_batch(&swapped, instant(), &KeyMatches::default()),
            Err(WriteError::Unavailable {
                reason: UnavailableReason::InvalidWriteInput,
                ..
            })
        ));
    }
}
