//! Day-builder output tables (pure values; CH Row wrappers stay in processing).

use crate::types::{DeviceType, SourceClass};
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub struct VisitRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub visitor_id: u64,
    pub visit_no: u16,
    pub t_first: DateTime<Utc>,
    pub t_last: DateTime<Utc>,
    pub events: u32,
    pub pageviews: u32,
    pub is_bounce: bool,
    pub duration_us: u64,
    pub entry_path: String,
    pub exit_path: String,
    pub referrer_host: String,
    pub referrer_source: String,
    pub utm_source: String,
    pub utm_medium: String,
    pub utm_campaign: String,
    pub utm_term: String,
    pub utm_content: String,
    pub r#ref: String,
    pub browser: String,
    pub os: String,
    pub device_type: DeviceType,
    pub paths: Vec<String>,
    pub event_names: Vec<String>,
}

impl VisitRow {
    /// The visit's value of a visit dimension, as F ranked it.
    pub fn dim_value(&self, dim: &str) -> String {
        match dim {
            "entry_path" => self.entry_path.clone(),
            "exit_path" => self.exit_path.clone(),
            "referrer_host" => self.referrer_host.clone(),
            "referrer_source" => self.referrer_source.clone(),
            "utm_source" => self.utm_source.clone(),
            "utm_medium" => self.utm_medium.clone(),
            "utm_campaign" => self.utm_campaign.clone(),
            "utm_term" => self.utm_term.clone(),
            "utm_content" => self.utm_content.clone(),
            "browser" => self.browser.clone(),
            "os" => self.os.clone(),
            "device_type" => crate::compute::device_label(self.device_type).to_string(),
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Agg15mRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub bucket_utc: DateTime<Utc>,
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AggDimRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub dimension: String,
    pub source_class: SourceClass,
    pub value: String,
    pub events: u64,
    pub pageviews: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitor_days: u64,
    /// Visitor-days with a pageview in the cell (for a visit dimension: in a
    /// visit of the value) — the conversion of a pageview goal.
    pub pageview_visitor_days: u64,
    /// `time_on_page`: engaged time of the cell's pageviews in ms, the
    /// longest report of each (ADR-0011).
    pub engaged_ms: u64,
    /// The cell's pageviews that have a report.
    pub engaged_pageviews: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagDailyRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub kind: String,
    pub key: String,
    pub value: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AggDayRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub source_epoch: u32,
    pub source_txid: u64,
    pub source_seq: i64,
    pub built_at: DateTime<Utc>,
    pub visitors: u64,
    pub visits: u64,
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
}

/// Additive overview counters for one analytic day (from `agg_day` or F).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayTotals {
    pub visitors: u64,
    pub visits: u64,
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
}

impl DayTotals {
    pub fn from_agg_day(row: &AggDayRow) -> Self {
        Self {
            visitors: row.visitors,
            visits: row.visits,
            pageviews: row.pageviews,
            events: row.events,
            server_events: row.server_events,
            visit_pageviews: row.visit_pageviews,
            bounces: row.bounces,
            duration_us: row.duration_us,
        }
    }

    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            visitors: self.visitors.saturating_add(other.visitors),
            visits: self.visits.saturating_add(other.visits),
            pageviews: self.pageviews.saturating_add(other.pageviews),
            events: self.events.saturating_add(other.events),
            server_events: self.server_events.saturating_add(other.server_events),
            visit_pageviews: self.visit_pageviews.saturating_add(other.visit_pageviews),
            bounces: self.bounces.saturating_add(other.bounces),
            duration_us: self.duration_us.saturating_add(other.duration_us),
        }
    }
}
