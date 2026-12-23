use super::test_support::*;
use super::*;
use crate::{SourceClass, validation::Event};
use chrono::Duration;
#[tokio::test]
async fn ordered_batch_duplicate_conflict_and_business_first_wins() {
    let writer = journal();
    let first = event("first", instant(), Some("order-1"));
    let changed = Event {
        properties: serde_json::from_value(serde_json::json!({"plan":"pro"})).expect("properties"),
        ..first.clone()
    };
    let other = event("second", instant() - Duration::days(10), Some("order-1"));
    let output = writer
        .write(request(&[first.clone(), first, changed, other], &writer))
        .await
        .expect("batch");
    assert_eq!(
        output
            .events
            .iter()
            .map(|result| result.index)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert!(accepted(&output.events[0].outcome));
    assert!(duplicate(&output.events[1].outcome));
    assert_eq!(output.events[2].outcome, EventOutcome::Conflict);
    assert_eq!(
        output.events[3].outcome,
        EventOutcome::Duplicate {
            accepted_at: instant(),
            original_event_id: Some("first".into()),
            business_key_duplicate: true
        }
    );
    let snapshot = writer.snapshot();
    assert_eq!(
        (
            snapshot.records.len(),
            snapshot.keys.events.len(),
            snapshot.keys.businesses.len()
        ),
        (1, 1, 1)
    );
    assert_eq!(snapshot.records[0].accepted_at, instant());
}
fn windows() -> [(SourceClass, Duration, Duration); 2] {
    [
        (
            SourceClass::PublicBrowser,
            Duration::hours(24),
            Duration::hours(24),
        ),
        (
            SourceClass::TrustedServer,
            Duration::minutes(15),
            Duration::hours(72),
        ),
    ]
}
#[tokio::test]
async fn first_delivery_time_boundaries() {
    for (source, future, late) in windows() {
        for (offset, expected) in [
            (future, "accepted"),
            (future + Duration::milliseconds(1), "invalid_occurred_at"),
            (-late, "accepted"),
            (-late - Duration::milliseconds(1), "event_too_old"),
        ] {
            let writer = journal();
            let submitted = event("boundary", instant() + offset, None);
            let result = outcome(write_with(&writer, &[submitted], source, context()).await);
            assert!(if expected == "accepted" {
                accepted(&result)
            } else {
                rejection(&result, expected)
            });
            if offset == -late {
                assert!(matches!(result, EventOutcome::Accepted { late: true, .. }));
            }
        }
    }
}
#[tokio::test]
async fn dedup_precedes_time_at_future_plus_late_and_window_expiry() {
    for (source, future, late) in windows() {
        let writer = journal();
        let submitted = event("invariant", instant() + future, None);
        write_with(&writer, std::slice::from_ref(&submitted), source, context()).await;
        for delta in [-1, 1] {
            writer
                .clocks
                .set_utc(instant() + future + late + Duration::milliseconds(delta));
            assert!(duplicate(&outcome(
                write_with(&writer, std::slice::from_ref(&submitted), source, context()).await
            )));
        }
        writer
            .clocks
            .set_utc(instant() + Duration::hours(96) + Duration::milliseconds(1));
        assert!(rejection(
            &outcome(write_with(&writer, &[submitted], source, context()).await),
            "event_too_old"
        ));
    }
}
#[tokio::test]
async fn seventy_three_hour_retry_and_rotation_preserve_event_and_business_keys() {
    let writer = journal();
    let original = event("rotated", instant(), Some("order-rotate"));
    writer
        .write(request(std::slice::from_ref(&original), &writer))
        .await
        .expect("initial");
    writer.clocks.set_utc(instant() + Duration::hours(73));
    let rotated = IngestContext {
        current_kid: 2,
        ..context()
    };
    let source = SourceClass::TrustedServer;
    assert!(duplicate(&outcome(
        write_with(
            &writer,
            std::slice::from_ref(&original),
            source,
            rotated.clone()
        )
        .await
    )));
    let other = Event {
        event_id: "new-id".into(),
        ..original
    };
    let result = outcome(write_with(&writer, &[other], source, rotated).await);
    assert!(matches!(
        result,
        EventOutcome::Duplicate {
            business_key_duplicate: true,
            ..
        }
    ));
    assert_eq!(writer.snapshot().records.len(), 1);
}
#[tokio::test]
async fn business_key_self_reference_survives_expired_event_key() {
    let writer = journal();
    let original = event("self", instant(), Some("order-self"));
    writer
        .write(request(std::slice::from_ref(&original), &writer))
        .await
        .expect("initial");
    writer
        .clocks
        .set_utc(instant() + Duration::hours(96) + Duration::milliseconds(1));
    let result = outcome(
        writer
            .write(request(&[original], &writer))
            .await
            .expect("self business retry"),
    );
    assert!(
        matches!(result,EventOutcome::Duplicate{original_event_id:Some(id),business_key_duplicate:true,..} if id=="self")
    );
    assert_eq!(writer.snapshot().records.len(), 1);
}
#[tokio::test]
async fn absent_step6_fails_before_missing_visitor_salt() {
    let writer = journal();
    let context = IngestContext {
        step6: None,
        ..context()
    };
    let mut blocked = input(
        &[event("blocked", instant(), None)],
        SourceClass::PublicBrowser,
        context,
        writer.clocks.monotonic(),
    );
    blocked.visitor_input =
        VisitorInput::new(Some("192.0.2.10".parse().expect("IP")), Some("UA"), ua());
    assert!(matches!(
        writer.write(blocked).await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::AdmissionGrantMissing,
            ..
        })
    ));
    assert!(writer.snapshot().records.is_empty());
}
#[tokio::test]
async fn step6_refusal_is_atomic_but_duplicates_bypass_quota() {
    let writer = journal();
    let submitted = event("blocked", instant(), None);
    let denied = IngestContext {
        step6: Some(Step6Witness::Refused {
            code: RefusalCode::QuotaExceeded,
            retry_after: 300,
        }),
        ..context()
    };
    let source = SourceClass::TrustedServer;
    let request = input(
        &[submitted.clone(), event("other", instant(), None)],
        source,
        denied.clone(),
        writer.clocks.monotonic(),
    );
    assert_eq!(
        writer.write(request).await.expect_err("quota"),
        WriteError::Refused {
            code: RefusalCode::QuotaExceeded,
            retry_after: 300
        }
    );
    assert!(writer.snapshot().keys.events.is_empty());
    write_with(&writer, std::slice::from_ref(&submitted), source, context()).await;
    assert!(duplicate(&outcome(
        write_with(&writer, &[submitted], source, denied).await
    )));
}
