//! A filter `agg_dim_daily` answers exactly (ADR-0006 §7 «один фильтр»,
//! 3-10 S9-1): one group with one `is` / `is_not` value, and the day of
//! such a filter read from aggregates or sent to raw.

use crate::breakdown::OTHER_VALUE;
use metrilark_metrics::{DayTotals, SourceClass};

/// One `is` / `is_not` value of one dimension. Its value's cell holds the
/// events with the value and the visits and visitor-days with one such
/// event, so `is` is the cell and `is_not` the day minus the cell. An
/// OR-list or `contains` would count a visit with two matching values twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateFilter {
    pub dimension: String,
    pub value: String,
    pub negated: bool,
}

/// The counters of one `agg_dim_daily` cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DimCellCounters {
    pub events: u64,
    pub pageviews: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitor_days: u64,
}

impl DimCellCounters {
    /// The cell as KPI counters: a server cell's events are `server_events`.
    fn totals(self, source_class: SourceClass) -> DayTotals {
        match source_class {
            SourceClass::TrustedServer => DayTotals {
                server_events: self.events.saturating_add(self.pageviews),
                ..DayTotals::default()
            },
            SourceClass::PublicBrowser => DayTotals {
                visitors: self.visitor_days,
                visits: self.visits,
                pageviews: self.pageviews,
                events: self.events,
                server_events: 0,
                visit_pageviews: self.visit_pageviews,
                bounces: self.bounces,
                duration_us: self.duration_us,
            },
        }
    }
}

/// What one day's `agg_dim_daily` rows of the filter's dimension say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DimDay {
    /// The dimension has a row of any value that day.
    pub has_rows: bool,
    /// The daily tail was folded into `(other)`.
    pub folded: bool,
    /// The filter value's cells of both source classes.
    pub value: DayTotals,
}

impl AggregateFilter {
    /// The day's rows of the filter's dimension, folded into a [`DimDay`].
    pub fn dim_day<'a>(
        &self,
        rows: impl IntoIterator<Item = (&'a str, SourceClass, DimCellCounters)>,
    ) -> DimDay {
        rows.into_iter()
            .fold(DimDay::default(), |day, (value, class, counters)| DimDay {
                has_rows: true,
                folded: day.folded || value == OTHER_VALUE,
                value: if value == self.value {
                    day.value.saturating_add(counters.totals(class))
                } else {
                    day.value
                },
            })
    }

    /// A complete aggregate day under the filter, or `None` when it must
    /// read raw: its tail was folded into `(other)` (the value may hide
    /// there), or a property dimension has no row on a day with events. A
    /// key over the daily cardinality limit gets no `agg_dim_daily` row at
    /// all (ADR-0006 п. 8), and without a schema change that day cannot be
    /// told from a day the key was not sent, so both read raw (3-10 S9-10).
    pub fn aggregate_day(&self, day: DayTotals, dim: DimDay) -> Option<DayTotals> {
        let has_events = day
            .events
            .saturating_add(day.pageviews)
            .saturating_add(day.server_events)
            > 0;
        let unaggregated = self.dimension.starts_with("prop:") && has_events && !dim.has_rows;
        (!dim.folded && !unaggregated).then(|| self.day_totals(day, dim.value))
    }

    /// The day's totals under the filter: `day` from `agg_day`, `cell` the
    /// value's `agg_dim_daily` cells of both source classes.
    pub fn day_totals(&self, day: DayTotals, cell: DayTotals) -> DayTotals {
        if !self.negated {
            return cell;
        }
        DayTotals {
            visitors: day.visitors.saturating_sub(cell.visitors),
            visits: day.visits.saturating_sub(cell.visits),
            pageviews: day.pageviews.saturating_sub(cell.pageviews),
            events: day.events.saturating_sub(cell.events),
            server_events: day.server_events.saturating_sub(cell.server_events),
            visit_pageviews: day.visit_pageviews.saturating_sub(cell.visit_pageviews),
            bounces: day.bounces.saturating_sub(cell.bounces),
            duration_us: day.duration_us.saturating_sub(cell.duration_us),
        }
    }
}

#[cfg(test)]
#[path = "filter_aggregate_tests.rs"]
mod tests;
