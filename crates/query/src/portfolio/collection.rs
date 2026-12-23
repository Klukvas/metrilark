//! `PortfolioProject.collection.status` by the thresholds of OpenAPI
//! (the same as `Diagnostics`): the first matching rule wins.

use crate::diagnostics::{outcome_flush_stale, waits_processing};
use chrono::{DateTime, Duration, Utc};

/// No accepted event for longer than this → `no_recent_events`.
pub const NO_RECENT_LIMIT: Duration = Duration::hours(24);

/// 1. `check_unavailable` — no ingestion instance flushed its outcome for
///    180 s (`ingest_outcome_flush`, decision 0-28: the first rule);
/// 2. `never_received` — no accepted event (`ingest_last`);
/// 3. `processing_delayed` — an accepted event waits for the worker > 120 s;
/// 4. `no_recent_events` — the last one is older than 24 h;
/// 5. `receiving`.
pub fn collection_status(
    outcome_flushed_at: Option<DateTime<Utc>>,
    last_accepted_at: Option<DateTime<Utc>>,
    processed_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> &'static str {
    if outcome_flush_stale(outcome_flushed_at, now) {
        return "check_unavailable";
    }
    let Some(last) = last_accepted_at else {
        return "never_received";
    };
    if waits_processing(Some(last), processed_until, now) {
        return "processing_delayed";
    }
    if now - last > NO_RECENT_LIMIT {
        return "no_recent_events";
    }
    "receiving"
}
