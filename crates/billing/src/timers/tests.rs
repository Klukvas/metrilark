use super::*;
use crate::dates::{AUTO_DELETION_AFTER, AUTO_DELETION_NOTICE, PAST_DUE_GRACE};

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("test timestamp")
        .with_timezone(&Utc)
}

fn now() -> DateTime<Utc> {
    at("2026-12-13T12:00:00Z")
}

fn days(count: i64) -> TimeDelta {
    TimeDelta::days(count)
}

fn facts(state: BillingLabel, stops_at: Option<DateTime<Utc>>) -> UnpaidFacts {
    UnpaidFacts {
        billing_state: state,
        ingest_stops_at: stops_at,
        created_at: now() - days(200),
        trial_eligible: true,
        trial_started_at: Some(now() - days(190)),
    }
}

#[test]
fn the_warning_is_the_notice_before_day_90() {
    assert_eq!(
        AUTO_DELETION_WARNING + AUTO_DELETION_NOTICE,
        AUTO_DELETION_AFTER
    );
}

#[test]
fn billing_labels_are_the_view_values() {
    for (text, label) in [
        ("none", BillingLabel::None),
        ("trialing", BillingLabel::Trialing),
        ("pending", BillingLabel::Pending),
        ("active", BillingLabel::Active),
        ("past_due", BillingLabel::PastDue),
        ("canceled", BillingLabel::Canceled),
        ("internal", BillingLabel::Internal),
    ] {
        assert_eq!(BillingLabel::parse(text), Some(label));
    }
    assert_eq!(BillingLabel::parse("trial"), None);
}

/// One row per rule of `unpaid_since` (ADR-0004 п. 2а); `stops_at` stands
/// for the end the view computed.
#[test]
fn unpaid_since_table() {
    let ended = now() - days(3);
    let later = now() + days(3);
    let past_due_since = now() - days(20);
    let rows: [(&str, UnpaidFacts, Option<DateTime<Utc>>); 14] = [
        (
            "trial in progress",
            facts(BillingLabel::Trialing, Some(later)),
            None,
        ),
        (
            "trial ended without payment",
            facts(BillingLabel::None, Some(ended)),
            Some(ended),
        ),
        (
            "pending checkout keeps the trial's end",
            facts(BillingLabel::Pending, Some(ended)),
            Some(ended),
        ),
        (
            "pending checkout during the trial",
            facts(BillingLabel::Pending, Some(later)),
            None,
        ),
        ("active renewing", facts(BillingLabel::Active, None), None),
        (
            "active cancelled at period end, before the end",
            facts(BillingLabel::Active, Some(later)),
            None,
        ),
        (
            "active cancelled at period end, after the end",
            facts(BillingLabel::Active, Some(ended)),
            Some(ended),
        ),
        (
            "past_due within 14 days",
            facts(BillingLabel::PastDue, Some(later)),
            None,
        ),
        (
            "past_due past 14 days",
            facts(BillingLabel::PastDue, Some(past_due_since + PAST_DUE_GRACE)),
            Some(past_due_since + PAST_DUE_GRACE),
        ),
        (
            "canceled: the earlier of canceled_at and the period end",
            facts(BillingLabel::Canceled, Some(ended)),
            Some(ended),
        ),
        (
            "internal never",
            UnpaidFacts {
                trial_eligible: false,
                trial_started_at: None,
                ..facts(BillingLabel::Internal, None)
            },
            None,
        ),
        (
            "no trial owed: since creation",
            UnpaidFacts {
                trial_eligible: false,
                trial_started_at: None,
                ..facts(BillingLabel::None, None)
            },
            Some(now() - days(200)),
        ),
        (
            "no project in 30 days: creation plus 30 days",
            UnpaidFacts {
                trial_started_at: None,
                ..facts(BillingLabel::None, None)
            },
            Some(now() - days(170)),
        ),
        (
            "young organization without a project yet",
            UnpaidFacts {
                created_at: now() - days(29),
                trial_started_at: None,
                ..facts(BillingLabel::None, None)
            },
            None,
        ),
    ];
    for (name, row, expected) in rows {
        assert_eq!(unpaid_since(&row, now()), expected, "{name}");
    }
}

/// The view's end of a `canceled` row after `past_due` is the earlier of
/// `past_due_since` + 14 days and `canceled_at`; the rule takes it as is.
#[test]
fn canceled_after_past_due_takes_the_views_earlier_end() {
    let past_due_since = now() - days(30);
    for (canceled_at, expected) in [
        (now() - days(25), now() - days(25)),
        (now() - days(5), past_due_since + PAST_DUE_GRACE),
    ] {
        let end = canceled_at.min(past_due_since + PAST_DUE_GRACE);
        let row = facts(BillingLabel::Canceled, Some(end));
        assert_eq!(unpaid_since(&row, now()), Some(expected));
    }
}

#[test]
fn unpaid_starts_exactly_at_the_end() {
    let row = facts(BillingLabel::PastDue, Some(now()));
    assert_eq!(unpaid_since(&row, now()), Some(now()));
    let row = facts(BillingLabel::PastDue, Some(now() + TimeDelta::seconds(1)));
    assert_eq!(unpaid_since(&row, now()), None);
}

#[test]
fn auto_deletion_step_table() {
    use AutoDeletionStep::{Nothing, Schedule, Warn};
    let base = now() - days(100);
    let day = |count: i64| Some(base + days(count));
    let rows = [
        // (name, unpaid_since, data_kept_at, warned, now offset, step)
        ("paying", None, None, None, 100, Nothing),
        ("day 59", day(0), None, None, 59, Nothing),
        ("day 60", day(0), None, None, 60, Warn),
        (
            "missed day 60: one letter later",
            day(0),
            None,
            None,
            80,
            Warn,
        ),
        (
            "warned on day 60, day 89",
            day(0),
            None,
            day(60),
            89,
            Nothing,
        ),
        (
            "warned on day 60, day 90",
            day(0),
            None,
            day(60),
            90,
            Schedule,
        ),
        (
            "late letter on day 85, day 114",
            day(0),
            None,
            day(85),
            114,
            Nothing,
        ),
        (
            "late letter on day 85, day 115",
            day(0),
            None,
            day(85),
            115,
            Schedule,
        ),
        (
            "letter of an earlier cycle",
            day(0),
            None,
            day(-5),
            60,
            Warn,
        ),
        (
            "keep data after the letter: new cycle",
            day(0),
            day(65),
            day(60),
            124,
            Nothing,
        ),
        ("keep data, new day 60", day(0), day(65), day(60), 125, Warn),
        (
            "keep data, new letter, day 154",
            day(0),
            day(65),
            day(125),
            154,
            Nothing,
        ),
        (
            "keep data, new letter, day 155",
            day(0),
            day(65),
            day(125),
            155,
            Schedule,
        ),
        (
            "keep data older than unpaid",
            day(0),
            day(-10),
            None,
            60,
            Warn,
        ),
        ("no letter never schedules", day(0), None, None, 200, Warn),
    ];
    for (name, unpaid, kept, warned, offset, expected) in rows {
        let step = auto_deletion_step(unpaid, kept, warned, base + days(offset));
        assert_eq!(step, expected, "{name}");
    }
}
