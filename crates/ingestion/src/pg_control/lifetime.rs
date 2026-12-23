//! Age of a cached record (pure: the caller passes both clocks).
//!
//! Fresh for [`CACHE_TTL`] from the send, kept for stale-if-error up to
//! [`STALE_IF_ERROR_TTL`], never past its hard deadline: the record's own
//! `not_after` and the earliest `salts[].usage.until` (salt bytes must not
//! outlive their window).
use crate::http::{CACHE_TTL, KeyChannel, Resolved, STALE_IF_ERROR_TTL};
use crate::journal::{Coverage, IngestContext};
use chrono::{DateTime, Duration as Signed, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Age {
    Fresh(Duration),
    /// Past the TTL, still inside the stale-if-error window.
    Stale,
    /// The UTC clock is behind the send (stepped back): not servable now,
    /// but kept for when the clock catches up.
    Behind,
    Expired,
}

pub(super) fn classify(record: &Resolved, now: Instant, now_utc: DateTime<Utc>) -> Age {
    // A UTC clock behind the send (stepped back) makes the HTTP layer refuse
    // the record, so the adapter must not serve it as fresh: it is read again.
    if now_utc < record.fetched_at_utc {
        return Age::Behind;
    }
    if hard_deadline(record).is_some_and(|deadline| now_utc >= deadline) {
        return Age::Expired;
    }
    let age = now.saturating_duration_since(record.fetched_at);
    let utc_age = now_utc.signed_duration_since(record.fetched_at_utc);
    if age < CACHE_TTL && utc_age < signed(CACHE_TTL) {
        Age::Fresh(age)
    } else if age < STALE_IF_ERROR_TTL && utc_age < signed(STALE_IF_ERROR_TTL) {
        Age::Stale
    } else {
        Age::Expired
    }
}

/// The earlier of `not_after` and the earliest salt usage end.
pub(super) fn hard_deadline(record: &Resolved) -> Option<DateTime<Utc>> {
    let salts = record.context.salts.iter().map(|salt| salt.usage.until);
    record.not_after.into_iter().chain(salts).min()
}

/// Only a public record is ever served after a failed read; a backend key
/// never is (ADR-0001 §13).
fn stale_channel(record: &Resolved) -> bool {
    record.key_channel == KeyChannel::Public
}

/// Whether a record just loaded can back a stale answer later: its channel
/// may be served stale ([`as_stale`]) and it is servable now by both clocks
/// ([`classify`]: not past its hard deadline, the UTC clock not behind).
/// What ingest's readiness counts as a load ([`super::last_load`]).
pub(super) fn may_serve_stale(record: &Resolved, now: Instant, now_utc: DateTime<Utc>) -> bool {
    stale_channel(record) && matches!(classify(record, now, now_utc), Age::Fresh(_))
}

/// The record as served after a failed read: `stale_until` 360 s from the
/// send, cut at the hard deadline, and the project coverage stretched to it so
/// the writer accepts what the HTTP layer accepts. `None` for a backend key.
pub(super) fn as_stale(record: Resolved) -> Option<Resolved> {
    if !stale_channel(&record) {
        return None;
    }
    let window = record.fetched_at_utc + signed(STALE_IF_ERROR_TTL);
    let until = hard_deadline(&record).map_or(window, |deadline| window.min(deadline));
    let context = IngestContext {
        coverage: Coverage {
            from: record.context.coverage.from,
            until,
        },
        ..record.context.as_ref().clone()
    };
    Some(Resolved {
        stale_until: Some(until),
        context: Arc::new(context),
        ..record
    })
}

/// Coverage of a freshly loaded record: the TTL from the send, cut at `not_after`.
pub(super) fn fresh_coverage(
    sent_utc: DateTime<Utc>,
    not_after: Option<DateTime<Utc>>,
) -> Coverage {
    let until = sent_utc + signed(CACHE_TTL);
    Coverage {
        from: sent_utc,
        until: not_after.map_or(until, |bound| until.min(bound)),
    }
}

fn signed(duration: Duration) -> Signed {
    Signed::from_std(duration).unwrap_or(Signed::MAX)
}
