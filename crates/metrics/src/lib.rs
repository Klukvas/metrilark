//! Shared day aggregate function F (metrics.md / ADR-0006).
//!
//! Builder (3-02) and Query API (3-04) must call the same implementation — a
//! second F is forbidden (ticket 3-04 / coordinator Q1).

pub mod compute;
pub mod cursor;
pub mod rows;
pub mod types;

pub use compute::{
    DayBuild, DayEvent, DayPopulation, Engagement, GoalMatch, MAX_ENGAGED_MS, PopulationCell,
    PopulationFilter, PopulationGoal, PopulationRows, PopulationWindow, RowRule, Unfiltered,
    build_day, build_day_with_dim_kept, device_label, dim_cap, dim_has_other, event_dim_value,
    is_engagement, is_metric_event, is_pageview_event, named_dim_values, own_visit_dim_value,
    strip_deleted_keys,
};
pub use cursor::{CURRENT_METRICS_V, SourceCursor};
pub use rows::{Agg15mRow, AggDayRow, AggDimRow, DayTotals, DiagDailyRow, VisitRow};
pub use types::{BillClass, DeviceType, FunnelEvent, RawEvent, SourceClass};
