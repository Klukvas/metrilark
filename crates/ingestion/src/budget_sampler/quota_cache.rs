//! When to re-read organization windows from the CP, and what stays usable.
//! A minute is the normal period; an expired window or an organization the
//! cache does not know (counted by a cycle, or refused by admission for lack
//! of quota rows) asks earlier, but each question is answered once.
use super::quota_windows::QuotaWindow;
use crate::http::control::STALE_IF_ERROR_TTL;
use chrono::{DateTime, Utc};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(crate) const REFRESH: Duration = Duration::from_secs(60);
/// Earliest refresh after an expired window or an unknown organization: a
/// new trial or month shows up within seconds, not a minute.
pub(crate) const EARLY_REFRESH: Duration = Duration::from_secs(5);
/// Longest wait of an early refresh after failed reads (5, 10, then 15 s).
/// Well below [`REFRESH`]: once the CP answers again, an ingest without
/// windows (503 to everyone) gets them within seconds, not up to a minute
/// later. Only the sampler leader reads, and unknown organizations get at
/// most [`EARLY_UNKNOWN_LIMIT`] early reads between normal ones, so a failing
/// CP sees at most four timed-out reads a minute from the whole deployment.
pub(crate) const EARLY_BACKOFF_CAP: Duration = Duration::from_secs(15);
/// Cached windows serve a failing CP this long after the send of the last
/// successful read, then none (no quota rows: admission answers 503).
/// A public record read just before the outage is served stale for
/// [`STALE_IF_ERROR_TTL`] from its send (ADR-0001 §13), and the windows may
/// have been read up to one [`REFRESH`] before that record; quota rows must
/// not end its promised lifetime first (addendum 2026-12-21 to ADR-0004).
const MAX_AGE: Duration = STALE_IF_ERROR_TTL.saturating_add(REFRESH);
/// A failing CP is reported at most once per normal period.
const REPORT_EVERY: Duration = REFRESH;

/// Organizations remembered as having no window; beyond this, unknown
/// organizations ask nothing early until the next normal read.
pub(crate) const ABSENT_LIMIT: usize = 10_000;
/// Early refreshes for unknown organizations between two normal reads. A
/// cycle reports at most 64 of them; many windowless organizations must not
/// turn the five-second early refresh into the normal rhythm.
pub(crate) const EARLY_UNKNOWN_LIMIT: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowEvidence {
    pub windows: Vec<QuotaWindow>,
    pub skipped: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WindowCache {
    pub windows: Vec<QuotaWindow>,
    pub loaded: Option<Instant>,
    pub attempted: Option<Instant>,
    /// Last normal (minute) read, successful or not.
    pub regular: Option<Instant>,
    /// Counted by a cycle, not in the cache: asks for an early refresh.
    pub pending: BTreeSet<Uuid>,
    /// Asked for and still missing; accumulates until the next normal read.
    pub absent: BTreeSet<Uuid>,
    /// `absent` reached its limit: no early refresh for unknown organizations.
    pub saturated: bool,
    /// At least one discovery could not fit the bounded pending set. Successful
    /// full CP reads resolve it; failed reads cannot prove an empty image.
    pub unresolved: bool,
    /// Early refreshes asked by unknown organizations since the normal read.
    pub early_unknown: u32,
    /// Consecutive failed reads; early refreshes back off up to
    /// [`EARLY_BACKOFF_CAP`].
    pub failures: u32,
    pub reported: Option<Instant>,
}

impl WindowCache {
    pub fn due(&self, now: Instant, wall: DateTime<Utc>) -> bool {
        let Some(at) = self.attempted else {
            return true;
        };
        let since = now.saturating_duration_since(at);
        let stale = self
            .windows
            .iter()
            .any(|window| window.end.is_some_and(|end| end <= wall));
        let unknown = !self.pending.is_empty() && self.early_unknown < EARLY_UNKNOWN_LIMIT;
        self.regular_due(now) || ((stale || unknown) && since >= self.early())
    }

    fn regular_due(&self, now: Instant) -> bool {
        self.regular
            .is_none_or(|at| now.saturating_duration_since(at) >= REFRESH)
    }

    fn early(&self) -> Duration {
        let factor = 1_u32 << self.failures.min(4);
        EARLY_REFRESH.saturating_mul(factor).min(EARLY_BACKOFF_CAP)
    }

    /// Organizations a cycle need not report: cached or known to be absent.
    pub fn known(&self) -> Vec<Uuid> {
        self.windows
            .iter()
            .map(|window| window.organization_id)
            .chain(self.absent.iter().copied())
            .collect()
    }

    pub fn note_unknown(&mut self, organizations: impl IntoIterator<Item = Uuid>) {
        for organization in organizations {
            if self.pending.contains(&organization) {
                continue;
            }
            if self.saturated || self.pending.len() >= ABSENT_LIMIT {
                self.unresolved = true;
            } else {
                self.pending.insert(organization);
            }
        }
    }

    /// Organizations admission refused for lack of quota rows. An unknown one
    /// asks for the same bounded early read as a counted discovery; one the
    /// cache holds or knows to be absent asks nothing until the minute read.
    pub fn note_refused(&mut self, organizations: impl IntoIterator<Item = Uuid>) {
        let known: BTreeSet<Uuid> = self.known().into_iter().collect();
        self.note_unknown(
            organizations
                .into_iter()
                .filter(|organization| !known.contains(organization)),
        );
    }

    /// The current cycle's discoveries are part of its completeness decision.
    pub fn counted_evidence(
        &mut self,
        now: Instant,
        wall: DateTime<Utc>,
        unknown: impl IntoIterator<Item = Uuid>,
    ) -> Option<WindowEvidence> {
        self.note_unknown(unknown);
        self.evidence(now, wall)
    }

    pub fn after_attempt(&self, now: Instant, windows: Option<Vec<QuotaWindow>>) -> Self {
        let regular = self.regular_due(now);
        let early_unknown = if regular {
            0
        } else if self.pending.is_empty() {
            self.early_unknown
        } else {
            self.early_unknown.saturating_add(1)
        };
        let attempt = Self {
            attempted: Some(now),
            regular: if regular { Some(now) } else { self.regular },
            early_unknown,
            ..self.clone()
        };
        match windows {
            Some(windows) => attempt.answered(now, windows, regular),
            None => Self {
                failures: self.failures.saturating_add(1),
                ..attempt
            },
        }
    }

    /// A normal read forgets earlier absences; an early one only adds to them.
    fn answered(self, now: Instant, windows: Vec<QuotaWindow>, regular: bool) -> Self {
        let returned: BTreeSet<Uuid> = windows
            .iter()
            .map(|window| window.organization_id)
            .collect();
        let mut absent = if regular {
            BTreeSet::new()
        } else {
            self.absent
        };
        let mut saturated = !regular && self.saturated;
        for organization in self.pending.difference(&returned) {
            if absent.len() >= ABSENT_LIMIT {
                saturated = true;
                break;
            }
            absent.insert(*organization);
        }
        Self {
            windows,
            loaded: Some(now),
            pending: BTreeSet::new(),
            unresolved: false,
            absent,
            saturated,
            failures: 0,
            ..self
        }
    }

    /// Whether a failed read is reported now; at most once per minute.
    pub fn report(&mut self, now: Instant) -> bool {
        let due = self
            .reported
            .is_none_or(|at| now.saturating_duration_since(at) >= REPORT_EVERY);
        if due {
            self.reported = Some(now);
        }
        due
    }

    fn available(&self, now: Instant) -> bool {
        self.loaded
            .is_some_and(|at| now.saturating_duration_since(at) <= MAX_AGE)
    }

    /// Completeness belongs to this publication, after its unknown discoveries.
    /// One unavailable organization must not suppress healthy neighbors. The
    /// overflow marker is a lower bound when discovery IDs exceed the cache cap.
    pub fn evidence(&self, now: Instant, wall: DateTime<Utc>) -> Option<WindowEvidence> {
        if !self.available(now) {
            return None;
        }
        // The same windows the cycle publishes, bridge included (2-38): the
        // mirror must label its grid with the window that grid was counted over.
        let windows: Vec<_> = self
            .windows
            .iter()
            .filter(|window| window.published(wall).is_some())
            .cloned()
            .collect();
        let skipped = (self.windows.len() - windows.len() + self.pending.len()) as u64
            + u64::from(self.unresolved);
        Some(WindowEvidence { windows, skipped })
    }

    /// Every organization the last usable CP read returned, with or without
    /// an active window; None without such a read. The rest have no window.
    pub fn listed(&self, now: Instant) -> Option<Vec<Uuid>> {
        self.available(now).then(|| {
            self.windows
                .iter()
                .map(|window| window.organization_id)
                .collect()
        })
    }

    pub fn usable(&self, now: Instant) -> &[QuotaWindow] {
        if self.available(now) {
            &self.windows
        } else {
            &[]
        }
    }
}

#[cfg(test)]
mod tests;
