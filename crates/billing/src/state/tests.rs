use super::*;
use crate::webhook::{CheckoutError, EventId};

fn t(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_796_000_000 + seconds, 0).expect("test timestamp")
}

fn reference(value: &str) -> ProviderRef {
    ProviderRef::try_from(value.to_owned()).expect("test ref")
}

fn event(created: i64, kind: EventKind) -> WebhookEvent {
    WebhookEvent {
        id: EventId::try_from(format!("evt_{created}")).expect("test id"),
        created: t(created),
        kind,
    }
}

fn row(state: StoredState) -> SubscriptionRow {
    SubscriptionRow {
        plan_id: "paid_1m".to_owned(),
        state,
        provider_ref: Some(reference("sub_1")),
        past_due_since: (state == StoredState::PastDue).then(|| t(-500)),
        current_period_end: Some(t(30 * 86_400)),
        canceled_at: (state == StoredState::Canceled).then(|| t(-400)),
        cancel_at_period_end: false,
        scheduled_plan_id: None,
    }
}

fn stored(row: SubscriptionRow) -> StoredSubscription {
    StoredSubscription {
        row,
        updated_at: t(0),
    }
}

fn updated(state: ProviderState, plan_id: &str) -> EventKind {
    EventKind::SubscriptionUpdated {
        subscription_ref: reference("sub_1"),
        state,
        plan_id: plan_id.to_owned(),
        current_period_end: t(60 * 86_400),
        cancel_at_period_end: false,
    }
}

fn written(applied: Applied) -> SubscriptionRow {
    match applied {
        Applied::Write(row) => row,
        other => panic!("expected a write, got {other:?}"),
    }
}

/// The CHECK constraints of `subscription` (2-03).
fn meets_schema_checks(row: &SubscriptionRow) -> bool {
    (row.state != StoredState::PastDue || row.past_due_since.is_some())
        && (matches!(row.state, StoredState::PastDue | StoredState::Canceled)
            || row.past_due_since.is_none())
        && (row.state != StoredState::Canceled || row.canceled_at.is_some())
        && (!row.cancel_at_period_end || row.current_period_end.is_some())
}

#[test]
fn active_clears_past_due_since() {
    let past_due = stored(row(StoredState::PastDue));
    let next = written(apply(
        Some(&past_due),
        &event(10, updated(ProviderState::Active, "paid_1m")),
    ));
    assert_eq!(next.state, StoredState::Active);
    assert_eq!(next.past_due_since, None);
}

#[test]
fn past_due_keeps_the_first_moment_of_the_episode() {
    let active = stored(row(StoredState::Active));
    let first = written(apply(
        Some(&active),
        &event(10, updated(ProviderState::PastDue, "paid_1m")),
    ));
    assert_eq!(first.past_due_since, Some(t(10)));
    let again = stored(first);
    let second = written(apply(
        Some(&again),
        &event(20, updated(ProviderState::PastDue, "paid_1m")),
    ));
    assert_eq!(second.past_due_since, Some(t(10)));
}

#[test]
fn checkout_completed_starts_an_active_row_over_anything() {
    let completed = EventKind::CheckoutCompleted {
        checkout_ref: reference("cs_1"),
        subscription_ref: reference("sub_2"),
        plan_id: "paid_5m".to_owned(),
        current_period_end: t(86_400),
    };
    for previous in [None, Some(stored(row(StoredState::Canceled)))] {
        let next = written(apply(previous.as_ref(), &event(10, completed.clone())));
        assert_eq!(next.state, StoredState::Active);
        assert_eq!(next.provider_ref, Some(reference("sub_2")));
        assert_eq!(next.plan_id, "paid_5m");
        assert_eq!(next.canceled_at, None);
    }
}

#[test]
fn an_event_older_than_the_row_asks_the_provider() {
    let active = stored(row(StoredState::Active));
    let late = event(-1, updated(ProviderState::PastDue, "paid_1m"));
    assert_eq!(apply(Some(&active), &late), Applied::Stale);
}

/// Event `created` has whole seconds, the row's `updated_at` does not: a
/// completion sent in the second of a later cancel is older than the row and
/// asks the provider; one from the next second binds over the canceled row.
#[test]
fn a_completion_in_the_second_of_a_later_cancel_asks_the_provider() {
    let canceled = StoredSubscription {
        row: row(StoredState::Canceled),
        updated_at: t(0) + chrono::Duration::milliseconds(500),
    };
    let completed = EventKind::CheckoutCompleted {
        checkout_ref: reference("cs_2"),
        subscription_ref: reference("sub_2"),
        plan_id: "paid_1m".to_owned(),
        current_period_end: t(86_400),
    };
    assert_eq!(
        apply(Some(&canceled), &event(0, completed.clone())),
        Applied::Stale
    );
    let next = written(apply(Some(&canceled), &event(1, completed)));
    assert_eq!(next.provider_ref, Some(reference("sub_2")));
    assert_eq!(next.state, StoredState::Active);
}

#[test]
fn subscription_events_need_a_row_with_their_reference() {
    let early = event(10, updated(ProviderState::Active, "paid_1m"));
    assert_eq!(apply(None, &early), Applied::Unmatched);
    let mut other = row(StoredState::Active);
    other.provider_ref = Some(reference("sub_other"));
    assert_eq!(apply(Some(&stored(other)), &early), Applied::Unmatched);
}

#[test]
fn checkout_outcomes_and_unknown_types_leave_the_row() {
    let active = stored(row(StoredState::Active));
    for kind in [
        EventKind::CheckoutFailed {
            checkout_ref: reference("cs_1"),
            error_code: CheckoutError::PaymentFailed,
        },
        EventKind::CheckoutExpired {
            checkout_ref: reference("cs_1"),
        },
        EventKind::Unknown,
    ] {
        assert_eq!(apply(Some(&active), &event(-10, kind)), Applied::Unchanged);
    }
}

#[test]
fn cancel_scheduled_and_resumed_toggle_the_flag() {
    let active = stored(row(StoredState::Active));
    let scheduled = written(apply(
        Some(&active),
        &event(
            10,
            EventKind::SubscriptionCancelScheduled {
                subscription_ref: reference("sub_1"),
                current_period_end: t(86_400),
            },
        ),
    ));
    assert!(scheduled.cancel_at_period_end);
    assert_eq!(scheduled.state, StoredState::Active);
    let resumed = written(apply(
        Some(&stored(scheduled)),
        &event(
            20,
            EventKind::SubscriptionResumed {
                subscription_ref: reference("sub_1"),
                current_period_end: t(86_400),
            },
        ),
    ));
    assert!(!resumed.cancel_at_period_end);
}

#[test]
fn canceled_keeps_past_due_since_for_unpaid_since() {
    let past_due = stored(row(StoredState::PastDue));
    let canceled = written(apply(
        Some(&past_due),
        &event(
            10,
            EventKind::SubscriptionCanceled {
                subscription_ref: reference("sub_1"),
                canceled_at: t(5),
            },
        ),
    ));
    assert_eq!(canceled.state, StoredState::Canceled);
    assert_eq!(canceled.canceled_at, Some(t(5)));
    assert_eq!(canceled.past_due_since, Some(t(-500)));
}

#[test]
fn a_scheduled_downgrade_that_took_effect_is_cleared() {
    let mut scheduled = row(StoredState::Active);
    scheduled.plan_id = "paid_5m".to_owned();
    scheduled.scheduled_plan_id = Some("paid_1m".to_owned());
    let next = written(apply(
        Some(&stored(scheduled)),
        &event(10, updated(ProviderState::Active, "paid_1m")),
    ));
    assert_eq!(next.plan_id, "paid_1m");
    assert_eq!(next.scheduled_plan_id, None);
}

/// An immediate change at the provider replaces its schedule (S9: an upgrade
/// over a scheduled downgrade); the echo of a scheduled change, which still
/// names the current plan, keeps it.
#[test]
fn an_immediate_plan_change_drops_the_schedule() {
    let mut scheduled = row(StoredState::Active);
    scheduled.scheduled_plan_id = Some("paid_100k".to_owned());
    let upgraded = written(apply(
        Some(&stored(scheduled.clone())),
        &event(10, updated(ProviderState::Active, "paid_5m")),
    ));
    assert_eq!(upgraded.plan_id, "paid_5m");
    assert_eq!(upgraded.scheduled_plan_id, None);
    let echo = written(apply(
        Some(&stored(scheduled)),
        &event(10, updated(ProviderState::Active, "paid_1m")),
    ));
    assert_eq!(echo.scheduled_plan_id.as_deref(), Some("paid_100k"));
}

#[test]
fn every_written_row_meets_the_schema_checks() {
    let states = [
        StoredState::Pending,
        StoredState::Active,
        StoredState::PastDue,
        StoredState::Canceled,
    ];
    let kinds = [
        updated(ProviderState::Active, "paid_1m"),
        updated(ProviderState::PastDue, "paid_1m"),
        updated(ProviderState::Canceled, "paid_1m"),
        EventKind::SubscriptionCanceled {
            subscription_ref: reference("sub_1"),
            canceled_at: t(1),
        },
        EventKind::SubscriptionCancelScheduled {
            subscription_ref: reference("sub_1"),
            current_period_end: t(86_400),
        },
    ];
    for state in states {
        for kind in &kinds {
            if let Applied::Write(next) = apply(Some(&stored(row(state))), &event(10, kind.clone()))
            {
                assert!(
                    meets_schema_checks(&next),
                    "{state:?} + {kind:?} → {next:?}"
                );
            }
        }
    }
}

#[test]
fn provider_snapshot_replaces_the_row() {
    let past_due = row(StoredState::PastDue);
    let snapshot = ProviderSubscription {
        subscription_ref: reference("sub_1"),
        state: ProviderState::Active,
        plan_id: "paid_10m".to_owned(),
        current_period_end: Some(t(86_400)),
        cancel_at_period_end: true,
        canceled_at: None,
        scheduled_plan_id: Some("paid_5m".to_owned()),
    };
    let next = from_provider(Some(&past_due), &snapshot, t(100));
    assert_eq!(next.state, StoredState::Active);
    assert_eq!(next.past_due_since, None);
    assert_eq!(next.plan_id, "paid_10m");
    assert!(next.cancel_at_period_end);
    assert_eq!(next.scheduled_plan_id.as_deref(), Some("paid_5m"));
    assert!(meets_schema_checks(&next));
    let fresh = from_provider(
        None,
        &ProviderSubscription {
            state: ProviderState::PastDue,
            ..snapshot
        },
        t(100),
    );
    assert_eq!(fresh.past_due_since, Some(t(100)));
}

#[test]
fn stored_states_round_trip() {
    for state in [
        StoredState::Pending,
        StoredState::Active,
        StoredState::PastDue,
        StoredState::Canceled,
    ] {
        assert_eq!(StoredState::parse(state.as_str()), Some(state));
    }
    assert_eq!(StoredState::parse("trialing"), None);
}

#[test]
fn plan_versions_follow_plan_changes_not_schedules() {
    let base = row(StoredState::Active);
    let with = |plan: &str, scheduled: Option<&str>, state| SubscriptionRow {
        plan_id: plan.to_owned(),
        scheduled_plan_id: scheduled.map(str::to_owned),
        ..row(state)
    };
    let none = VersionWrites {
        confirm_plan: false,
        override_schedule: false,
    };
    let confirm = VersionWrites {
        confirm_plan: true,
        ..none
    };
    let rows = [
        (
            "first paid row",
            None,
            with("paid_1m", None, StoredState::Active),
            confirm,
        ),
        ("same plan", Some(base.clone()), base.clone(), confirm),
        (
            "upgrade",
            Some(base.clone()),
            with("paid_5m", None, StoredState::Active),
            confirm,
        ),
        // changePlan mirrors a scheduled downgrade; its own version is written.
        (
            "downgrade scheduled",
            Some(base.clone()),
            with("paid_1m", Some("paid_100k"), StoredState::Active),
            none,
        ),
        // The provider's echo still names the current plan.
        (
            "echo of the schedule",
            Some(with("paid_1m", Some("paid_100k"), StoredState::Active)),
            with("paid_1m", Some("paid_100k"), StoredState::PastDue),
            none,
        ),
        // Dropping the schedule keeps the current plan past the next window.
        (
            "schedule dropped",
            Some(with("paid_1m", Some("paid_100k"), StoredState::Active)),
            with("paid_1m", None, StoredState::Active),
            VersionWrites {
                override_schedule: true,
                ..none
            },
        ),
        (
            "upgrade over the schedule",
            Some(with("paid_1m", Some("paid_100k"), StoredState::Active)),
            with("paid_5m", None, StoredState::Active),
            VersionWrites {
                confirm_plan: true,
                override_schedule: true,
            },
        ),
        // The scheduled plan took effect: its version already exists or is
        // started like any confirmed plan.
        (
            "schedule took effect",
            Some(with("paid_1m", Some("paid_100k"), StoredState::Active)),
            with("paid_100k", None, StoredState::Active),
            confirm,
        ),
        (
            "canceled",
            Some(with("paid_1m", Some("paid_100k"), StoredState::Active)),
            with("paid_1m", None, StoredState::Canceled),
            none,
        ),
    ];
    for (name, stored, next, expected) in rows {
        assert_eq!(version_writes(stored.as_ref(), &next), expected, "{name}");
    }
}
