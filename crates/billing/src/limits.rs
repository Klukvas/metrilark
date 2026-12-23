//! Fixed bounds of billing operations (OpenAPI 4-04, ADR-0003 п. 8, D-13).

use chrono::{DateTime, TimeDelta, Utc};
use std::time::Duration;

/// Payment mutations (`createCheckout`, `changePlan`) per organization in a
/// sliding hour; every provider call counts, a failed one too.
pub const MUTATIONS_PER_HOUR: u32 = 10;
/// `previewPlanChange` calls per organization in a sliding hour.
pub const PREVIEWS_PER_HOUR: u32 = 30;
/// Width of the sliding window of both limits.
pub const RATE_WINDOW: TimeDelta = TimeDelta::hours(1);
/// A checkout lives at most this long, whatever the provider session says.
pub const CHECKOUT_TTL: TimeDelta = TimeDelta::hours(24);
/// Largest webhook body read; a longer one is 413 before it is read.
pub const WEBHOOK_BODY_MAX_BYTES: usize = 64 * 1024;
/// Allowed distance between a webhook signature time and the API clock.
pub const WEBHOOK_CLOCK_SKEW: TimeDelta = TimeDelta::minutes(5);
/// One provider call, then 503 `temporarily_unavailable` (D-13).
pub const PROVIDER_TIMEOUT: Duration = Duration::from_secs(10);
/// `Retry-After` of 503 `temporarily_unavailable` when the provider is down
/// or none is configured (S1 fixtures `*-provider-unavailable`).
pub const PROVIDER_RETRY_SECS: u64 = 30;
/// `Retry-After` of 503 `billing_restoring`: a restore lasts minutes, the
/// screen must not poll faster (S1 fixtures `*-billing-restoring`).
pub const BILLING_RESTORING_RETRY_SECS: u64 = 120;

/// `billing_rate.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateKind {
    Mutation,
    Preview,
}

impl RateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mutation => "mutation",
            Self::Preview => "preview",
        }
    }

    pub const fn per_hour(self) -> u32 {
        match self {
            Self::Mutation => MUTATIONS_PER_HOUR,
            Self::Preview => PREVIEWS_PER_HOUR,
        }
    }
}

/// `Retry-After` of a 429: until the oldest call of the window leaves it,
/// in whole seconds, never zero.
pub fn retry_after(oldest_in_window: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    let left = oldest_in_window + RATE_WINDOW - now;
    let whole_seconds = left.num_seconds() + i64::from(left.subsec_nanos() > 0);
    Duration::from_secs(u64::try_from(whole_seconds.max(1)).unwrap_or(1))
}

/// The 429 of a sliding-hour budget, if it is spent. `newest_first` holds
/// the organization's calls of `kind` inside the window, newest first; the
/// call that must leave the window to free a slot is the `per_hour`-th.
pub fn rate_exceeded(
    kind: RateKind,
    newest_first: &[DateTime<Utc>],
    now: DateTime<Utc>,
) -> Option<Duration> {
    let budget = usize::try_from(kind.per_hour()).unwrap_or(usize::MAX);
    let leaving = newest_first.get(budget.checked_sub(1)?)?;
    Some(retry_after(*leaving, now))
}

/// `checkout.expires_at` = min(provider session end, creation + 24 h).
pub fn checkout_expires_at(
    created_at: DateTime<Utc>,
    provider_session_ends_at: Option<DateTime<Utc>>,
) -> DateTime<Utc> {
    let cap = created_at + CHECKOUT_TTL;
    provider_session_ends_at.map_or(cap, |ends| ends.min(cap))
}

/// Whether a webhook signature time is within ±5 min of the API clock.
pub fn within_clock_skew(signed_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (signed_at - now).abs() <= WEBHOOK_CLOCK_SKEW
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_796_000_000 + seconds, 0).expect("test timestamp")
    }

    #[test]
    fn rate_kinds_match_the_table() {
        assert_eq!(RateKind::Mutation.per_hour(), 10);
        assert_eq!(RateKind::Preview.per_hour(), 30);
        assert_eq!(RateKind::Mutation.as_str(), "mutation");
        assert_eq!(RateKind::Preview.as_str(), "preview");
    }

    #[test]
    fn retry_after_waits_for_the_oldest_call() {
        assert_eq!(retry_after(at(0), at(0)), Duration::from_secs(3_600));
        assert_eq!(retry_after(at(0), at(3_599)), Duration::from_secs(1));
        assert_eq!(retry_after(at(0), at(3_600)), Duration::from_secs(1));
        let half = at(0) + TimeDelta::milliseconds(500);
        assert_eq!(retry_after(half, at(3_599)), Duration::from_secs(2));
    }

    #[test]
    fn rate_exceeded_counts_the_sliding_hour() {
        let calls = |count: i64| -> Vec<_> { (0..count).map(|i| at(1_000 - i * 60)).collect() };
        assert_eq!(
            rate_exceeded(RateKind::Mutation, &calls(9), at(1_000)),
            None
        );
        // Ten calls: the oldest of them, 9 min before the newest, frees the slot.
        let ten = calls(10);
        assert_eq!(
            rate_exceeded(RateKind::Mutation, &ten, at(1_000)),
            Some(retry_after(at(1_000 - 540), at(1_000)))
        );
        assert_eq!(
            rate_exceeded(RateKind::Mutation, &ten, at(1_000)),
            Some(Duration::from_secs(3_060))
        );
        // More rows than the budget: the 10th newest decides, not the oldest.
        assert_eq!(
            rate_exceeded(RateKind::Mutation, &calls(12), at(1_000)),
            Some(Duration::from_secs(3_060))
        );
        assert_eq!(rate_exceeded(RateKind::Preview, &ten, at(1_000)), None);
    }

    #[test]
    fn checkout_lives_at_most_24_hours() {
        assert_eq!(checkout_expires_at(at(0), None), at(86_400));
        assert_eq!(checkout_expires_at(at(0), Some(at(1_800))), at(1_800));
        assert_eq!(checkout_expires_at(at(0), Some(at(90_000))), at(86_400));
    }

    #[test]
    fn webhook_clock_skew_is_five_minutes_both_ways() {
        assert!(within_clock_skew(at(-300), at(0)));
        assert!(within_clock_skew(at(300), at(0)));
        assert!(!within_clock_skew(at(-301), at(0)));
        assert!(!within_clock_skew(at(301), at(0)));
        assert_eq!(WEBHOOK_BODY_MAX_BYTES, 65_536);
    }
}
