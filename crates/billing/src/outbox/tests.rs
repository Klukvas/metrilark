use super::*;
use chrono::{TimeZone, Utc};

fn at(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0)
        .single()
        .expect("time")
}

fn row(id: u128, organization: u128, state: QueueState, due: i64) -> QueuedRow {
    QueuedRow {
        id: Uuid::from_u128(id),
        organization: Uuid::from_u128(organization),
        state,
        next_attempt_at: at(due),
    }
}

#[test]
fn kinds_are_the_check_values() {
    for (text, kind) in [
        ("cancel_now", OutboxKind::CancelNow),
        ("cancel_at_period_end", OutboxKind::CancelAtPeriodEnd),
        ("resume", OutboxKind::Resume),
    ] {
        assert_eq!(OutboxKind::parse(text), Some(kind));
        assert_eq!(kind.as_str(), text);
    }
    assert_eq!(OutboxKind::parse("cancel"), None);
}

#[test]
fn retry_delay_doubles_from_30_seconds_to_one_hour() {
    let seconds: Vec<i64> = (1..=10)
        .map(|attempts| retry_delay(attempts).num_seconds())
        .collect();
    assert_eq!(
        seconds,
        [30, 60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]
    );
    // A stored counter past any sane value still waits the cap.
    assert_eq!(retry_delay(i32::MAX).num_seconds(), 3600);
    assert_eq!(retry_delay(0).num_seconds(), 30);
}

#[test]
fn a_refusal_is_final_and_everything_else_is_retried() {
    assert_eq!(outcome(Ok(())), Outcome::Done);
    assert_eq!(
        outcome(Err(CallFailure::Adapter(AdapterError::Refused))),
        Outcome::Failed { code: "refused" }
    );
    for (failure, code) in [
        (
            CallFailure::Adapter(AdapterError::Unavailable),
            "unavailable",
        ),
        (
            CallFailure::Adapter(AdapterError::InvalidResponse),
            "invalid_response",
        ),
        (CallFailure::Timeout, "timeout"),
        (CallFailure::NotConfigured, "not_configured"),
        (CallFailure::BadReference, "bad_reference"),
    ] {
        assert_eq!(outcome(Err(failure)), Outcome::Retry { code }, "{code}");
    }
}

#[test]
fn rows_go_in_order_per_organization() {
    let now = at(0);
    let rows = [
        // Organization 1: due, then a later row also due.
        row(1, 1, QueueState::Pending, -10),
        row(2, 1, QueueState::Pending, -5),
        // Organization 2: a row waiting for its retry holds the next one.
        row(3, 2, QueueState::Pending, 60),
        row(4, 2, QueueState::Pending, -5),
        // Organization 3: quarantined until reconciliation, and so is what follows.
        row(5, 3, QueueState::Held, -10),
        row(6, 3, QueueState::Pending, -10),
        // Organization 4: exactly due.
        row(7, 4, QueueState::Pending, 0),
    ];
    let ids: Vec<u128> = sendable(&rows, now)
        .into_iter()
        .map(|row| row.id.as_u128())
        .collect();
    assert_eq!(ids, [1, 2, 7]);
}
