//! `time_on_page` (metrics.md «Метрики», ADR-0011): the engaged time a browser
//! reported for a pageview, joined to that pageview inside one analytic day.
//!
//! A signal carries the *cumulative* visible time of its pageview, so the
//! largest report wins and duplicates, reordering and lost intermediate
//! reports change nothing. The value belongs to the pageview: its path, its
//! filter verdict and its dimension values, never the signal's own.

use crate::types::RawEvent;
use std::collections::HashMap;

/// Upper bound of one pageview's engaged time. Ingestion refuses more; the
/// clamp keeps the metric bounded for a row that got past it.
pub const MAX_ENGAGED_MS: u64 = 3_600_000;

/// Whether the row is an engagement signal and not an event. The pair of
/// fields decides, never the name: a customer's own `engagement` event has no
/// `pageview_id`.
pub fn is_engagement(e: &RawEvent) -> bool {
    !e.pageview_id.is_empty()
}

/// The reports of one day by pageview. Keyed by the visitor as well: a report
/// from another visitor-day is not this pageview's.
#[derive(Debug, Default)]
pub(super) struct EngagementIndex<'a> {
    longest_ms: HashMap<(Option<u64>, &'a str), u64>,
}

impl<'a> EngagementIndex<'a> {
    pub(super) fn new(events: impl IntoIterator<Item = &'a RawEvent>) -> Self {
        let mut longest_ms: HashMap<(Option<u64>, &'a str), u64> = HashMap::new();
        for e in events {
            if is_engagement(e) {
                let reported = u64::from(e.engaged_ms).min(MAX_ENGAGED_MS);
                let longest = longest_ms
                    .entry((e.visitor_id, e.pageview_id.as_str()))
                    .or_default();
                *longest = (*longest).max(reported);
            }
        }
        Self { longest_ms }
    }

    /// The engaged time of a pageview, `None` without a single report.
    /// `pageview` must be a metric pageview: a signal that names another
    /// kind of event matches nothing.
    pub(super) fn of(&self, pageview: &RawEvent) -> Option<u64> {
        self.longest_ms
            .get(&(pageview.visitor_id, pageview.event_id.as_str()))
            .copied()
    }
}

/// `time_on_page` of a cell: total engaged time and the pageviews that have a
/// report. The mean is `ms / pageviews`; a cell without reports has none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Engagement {
    pub ms: u64,
    pub pageviews: u64,
}

impl Engagement {
    pub(super) fn count(&mut self, reported: Option<u64>) {
        if let Some(ms) = reported {
            self.ms += ms;
            self.pageviews += 1;
        }
    }

    /// Mean engaged seconds per reported pageview; `None` is
    /// `no_denominator`.
    pub fn mean_seconds(self) -> Option<f64> {
        (self.pageviews > 0).then(|| self.ms as f64 / 1_000.0 / self.pageviews as f64)
    }
}
