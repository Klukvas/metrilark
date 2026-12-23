//! Key accounting (D3) and the hourly size audit (D5) on the leader session.
use super::audit::{AuditKind, AuditThresholds, JournalAudit, JournalLeaf, mismatch};
use super::error::SamplerError;
use super::events::SamplerEvent;
use super::keys::{KeyPlanner, KeyTask, hour_of, organization_key_bytes, total_key_bytes};
use super::sql::upkeep;
use super::transaction::{abort, begin_guarded, commit};
use chrono::{DateTime, Duration as Span, Utc};
use sqlx::PgConnection;
use std::time::Duration;
use tokio::time::Instant;

/// How long a failing key count may lag before the snapshot is refused.
/// Well above the 90 s key refresh, so one `statement_timeout` (10 s) does
/// not close admission. Chosen and recorded in ADR-0001 «Решения 2-01 S6».
pub(crate) const COUNT_STALE: Duration = Duration::from_secs(10 * 60);

/// Key sizes of the last leaf refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeySizes {
    pub key_bytes: i64,
    pub leaf_hours: Vec<DateTime<Utc>>,
    pub refreshed_at: Instant,
    /// Last successful `count_keys`. `None` until the first one.
    pub counted_at: Option<Instant>,
    /// Start of the current run of count failures. `None` after a success.
    pub count_failed_since: Option<Instant>,
}

impl KeySizes {
    /// `key_bytes` while at most `2 × refresh` old; afterwards unknown.
    pub(crate) fn fresh(&self, now: Instant, refresh: Duration) -> Option<i64> {
        (now.saturating_duration_since(self.refreshed_at) <= refresh.saturating_mul(2))
            .then_some(self.key_bytes)
    }

    /// Leaf sizes for the snapshot. A count that has been failing for longer
    /// than [`COUNT_STALE`] closes admission; a recent failure does not.
    pub(crate) fn publishable(&self, now: Instant, refresh: Duration) -> Option<i64> {
        let bytes = self.fresh(now, refresh)?;
        let count_stale = self
            .count_failed_since
            .is_some_and(|since| now.saturating_duration_since(since) > COUNT_STALE);
        if count_stale { None } else { Some(bytes) }
    }

    fn note_count(&mut self, now: Instant, failed: bool) {
        if failed {
            if self.count_failed_since.is_none() {
                self.count_failed_since = Some(now);
            }
        } else {
            self.counted_at = Some(now);
            self.count_failed_since = None;
        }
    }
}

/// What a key pass changed. Sizes are published even when the count failed.
pub(crate) struct KeyOutcome {
    pub sizes: Option<KeySizes>,
    pub count_error: Option<SamplerError>,
}

/// Runs the due key tasks. A leaf refresh publishes sizes even when the
/// count fails; the count error is returned beside them.
pub(crate) async fn keys(
    connection: &mut PgConnection,
    planner: &mut KeyPlanner,
    sizes: Option<&KeySizes>,
    observed_at: DateTime<Utc>,
    now: Instant,
) -> Result<KeyOutcome, SamplerError> {
    let leaf_hours = sizes
        .map(|sizes| sizes.leaf_hours.as_slice())
        .unwrap_or_default();
    let mut stored = sizes.cloned();
    let mut replaced = false;
    let mut count_error = None;
    for task in planner.due(now, hour_of(observed_at), leaf_hours) {
        match task {
            KeyTask::Recent { from, to } => {
                let leaves = upkeep::key_leaves(connection)
                    .await
                    .map_err(|error| SamplerError::database("key_leaves", &error))?;
                let sizes: Vec<i64> = leaves.iter().map(|(_, _, size)| *size).collect();
                let key_bytes = total_key_bytes(&sizes).ok_or(SamplerError::InvalidRow {
                    step: "key_leaves",
                    reason: "size_out_of_range",
                })?;
                let mut next = stored.clone().unwrap_or(KeySizes {
                    key_bytes,
                    leaf_hours: Vec::new(),
                    refreshed_at: now,
                    counted_at: None,
                    count_failed_since: None,
                });
                next.key_bytes = key_bytes;
                next.leaf_hours = leaves.iter().filter_map(|(_, hour, _)| *hour).collect();
                next.refreshed_at = now;
                match count(connection, from, to, true).await {
                    Ok(()) => next.note_count(now, false),
                    Err(error) if error.discards_connection() => return Err(error),
                    Err(error) => {
                        next.note_count(now, true);
                        count_error = Some(error);
                    }
                }
                stored = Some(next);
                replaced = true;
            }
            KeyTask::Closed { hour } => {
                match count(connection, hour, hour + Span::hours(1), false).await {
                    Ok(()) => {
                        if let Some(sizes) = stored.as_mut() {
                            sizes.note_count(now, false);
                            replaced = true;
                        }
                    }
                    Err(error) if error.discards_connection() => return Err(error),
                    Err(error) => {
                        if let Some(sizes) = stored.as_mut() {
                            sizes.note_count(now, true);
                            replaced = true;
                        }
                        count_error = Some(error);
                    }
                }
            }
        }
        planner.completed(task, now);
    }
    Ok(KeyOutcome {
        sizes: replaced.then_some(stored).flatten(),
        count_error,
    })
}

/// One short write transaction: counts of `[from, to)`, optionally pruning
/// vanished leaves and rows older than 7 days.
async fn count(
    connection: &mut PgConnection,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    prune: bool,
) -> Result<(), SamplerError> {
    begin_guarded(connection, None).await?;
    let counted = async {
        upkeep::count_keys(connection, from, to)
            .await
            .map_err(|error| SamplerError::database("key_count", &error))?;
        if prune {
            upkeep::prune_keys(connection)
                .await
                .map_err(|error| SamplerError::database("key_prune", &error))?;
        }
        Ok(())
    }
    .await;
    match counted {
        Ok(()) => commit(connection).await,
        Err(error) => Err(abort(connection, error).await),
    }
}

/// The hourly audit: one journal leaf summed per call, comparison once per
/// `every`, then a fresh round.
#[derive(Debug)]
pub(crate) struct Audit {
    every: Duration,
    thresholds: AuditThresholds,
    journal: JournalAudit,
    loaded: bool,
    compared_at: Instant,
}

impl Audit {
    pub(crate) fn new(every: Duration, thresholds: AuditThresholds, now: Instant) -> Self {
        Self {
            every,
            thresholds,
            journal: JournalAudit::default(),
            loaded: false,
            compared_at: now,
        }
    }

    pub(crate) async fn step(
        &mut self,
        connection: &mut PgConnection,
        observed_at: DateTime<Utc>,
        key_bytes: Option<i64>,
        now: Instant,
    ) -> Result<Vec<SamplerEvent>, SamplerError> {
        if !self.loaded {
            let leaves = upkeep::journal_leaves(connection)
                .await
                .map_err(|error| SamplerError::database("audit_leaves", &error))?;
            super::replay_depth::observe(&leaves);
            let closed = leaves
                .into_iter()
                .filter(|(_, upper, _)| *upper <= observed_at)
                .map(|(lower, upper, total_bytes)| JournalLeaf {
                    lower,
                    upper,
                    total_bytes,
                })
                .collect();
            self.journal.restart(closed);
            self.loaded = true;
        } else if let Some(leaf) = self.journal.next_leaf() {
            let present = upkeep::journal_leaf_present(connection, leaf.lower, leaf.upper)
                .await
                .map_err(|error| SamplerError::database("audit_leaf", &error))?;
            if present {
                let bytes = upkeep::journal_leaf_bytes(connection, leaf.lower, leaf.upper)
                    .await
                    .map_err(|error| SamplerError::database("audit_leaf", &error))?;
                self.journal.record(leaf, bytes);
            } else {
                self.journal.forget(leaf);
            }
        }
        if now.saturating_duration_since(self.compared_at) < self.every {
            return Ok(Vec::new());
        }
        let Some((logical, physical)) = self.journal.totals() else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();
        if let Some(permille) = mismatch(logical, physical, self.thresholds) {
            events.push(SamplerEvent::SizeMismatch {
                kind: AuditKind::Journal,
                permille,
            });
        }
        if let Some(physical) = key_bytes.and_then(|bytes| u64::try_from(bytes).ok()) {
            let keys = upkeep::total_keys(connection)
                .await
                .map_err(|error| SamplerError::database("audit_keys", &error))?;
            let logical = organization_key_bytes(keys)
                .and_then(|bytes| u64::try_from(bytes).ok())
                .ok_or(SamplerError::InvalidRow {
                    step: "audit_keys",
                    reason: "keys_out_of_range",
                })?;
            if let Some(permille) = mismatch(logical, physical, self.thresholds) {
                events.push(SamplerEvent::SizeMismatch {
                    kind: AuditKind::Keys,
                    permille,
                });
            }
        }
        self.loaded = false;
        self.compared_at = now;
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::{COUNT_STALE, KeySizes};
    use std::time::Duration;
    use tokio::time::Instant;

    fn sizes(now: Instant) -> KeySizes {
        KeySizes {
            key_bytes: 64,
            leaf_hours: Vec::new(),
            refreshed_at: now,
            counted_at: Some(now),
            count_failed_since: None,
        }
    }

    #[test]
    fn a_recent_count_failure_still_publishes_leaf_sizes() {
        let now = Instant::now();
        let refresh = Duration::from_secs(45);
        let mut sizes = sizes(now);
        sizes.note_count(now, true);
        assert_eq!(sizes.publishable(now, refresh), Some(64));
        // Leaf sizes stay fresh: the count bound is what closes admission.
        let at_bound = now + COUNT_STALE;
        sizes.refreshed_at = at_bound;
        assert_eq!(
            sizes.publishable(at_bound, refresh),
            Some(64),
            "exactly the bound is not yet longer"
        );
        let past = at_bound + Duration::from_millis(1);
        sizes.refreshed_at = past;
        assert_eq!(sizes.publishable(past, refresh), None);
    }

    #[test]
    fn a_successful_count_clears_the_failure_streak() {
        let now = Instant::now();
        let refresh = Duration::from_secs(45);
        let mut sizes = sizes(now);
        sizes.note_count(now, true);
        sizes.note_count(now + Duration::from_secs(30), false);
        let later = now + COUNT_STALE + Duration::from_secs(1);
        sizes.refreshed_at = later;
        assert_eq!(sizes.publishable(later, refresh), Some(64));
    }

    #[test]
    fn stale_leaf_sizes_are_withheld_even_when_the_count_is_fresh() {
        let now = Instant::now();
        let refresh = Duration::from_secs(45);
        let sizes = sizes(now);
        let later = now + refresh.saturating_mul(2) + Duration::from_millis(1);
        assert_eq!(sizes.publishable(later, refresh), None);
    }
}
