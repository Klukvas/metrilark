//! Enums and raw-event shape consumed by F (no ClickHouse Row wiring).

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i8)]
pub enum SourceClass {
    PublicBrowser = 1,
    TrustedServer = 2,
}

impl SourceClass {
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::PublicBrowser),
            2 => Some(Self::TrustedServer),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PublicBrowser => "public_browser",
            Self::TrustedServer => "trusted_server",
        }
    }
}

impl From<SourceClass> for i8 {
    fn from(value: SourceClass) -> Self {
        value as i8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i8)]
pub enum BillClass {
    Billable = 1,
    Bot = 2,
    Diagnostic = 3,
}

impl BillClass {
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::Billable),
            2 => Some(Self::Bot),
            3 => Some(Self::Diagnostic),
            _ => None,
        }
    }
}

impl From<BillClass> for i8 {
    fn from(value: BillClass) -> Self {
        value as i8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i8)]
pub enum DeviceType {
    Unknown = 0,
    Desktop = 1,
    Mobile = 2,
    Tablet = 3,
    Bot = 4,
}

impl DeviceType {
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(Self::Unknown),
            1 => Some(Self::Desktop),
            2 => Some(Self::Mobile),
            3 => Some(Self::Tablet),
            4 => Some(Self::Bot),
            _ => None,
        }
    }
}

impl From<DeviceType> for i8 {
    fn from(value: DeviceType) -> Self {
        value as i8
    }
}

/// Logical `events_raw` row fields required by F. ClickHouse serde lives in processing.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEvent {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub source_class: SourceClass,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub analytic_date: NaiveDate,
    pub project_tz: String,
    pub batch_index: u16,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub ver: u64,
    pub mapping_v: u16,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub config_version: u32,
    pub visitor_id: Option<u64>,
    pub name: String,
    pub occurred_at: DateTime<Utc>,
    pub t_raw: DateTime<Utc>,
    pub late: bool,
    pub clock_skew: bool,
    pub host: String,
    pub path: String,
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
    pub browser_major: u16,
    pub os_major: u16,
    pub device_type: DeviceType,
    pub properties: BTreeMap<String, String>,
    pub redacted_rules: BTreeMap<String, u16>,
    pub redacted_keys: BTreeMap<String, u16>,
    pub removed_keys: Vec<String>,
    pub has_business_key: bool,
    pub bill_class: BillClass,
    /// The `event_id` of the pageview an engagement signal reports on; empty
    /// for every ordinary event (ADR-0011).
    pub pageview_id: String,
    /// Cumulative visible time of that pageview in ms.
    pub engaged_ms: u32,
}

/// Narrow `events_raw` projection read by the funnel engine (3-05 S4).
///
/// Funnels never look at properties or attribution, so the query layer reads
/// only these columns instead of full-width [`RawEvent`] rows.
#[derive(Debug, Clone, PartialEq)]
pub struct FunnelEvent {
    pub source_class: SourceClass,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub analytic_date: NaiveDate,
    pub batch_index: u16,
    pub visitor_id: Option<u64>,
    pub name: String,
    pub t_raw: DateTime<Utc>,
    pub path: String,
    pub device_type: DeviceType,
    pub bill_class: BillClass,
}

impl From<&RawEvent> for FunnelEvent {
    fn from(raw: &RawEvent) -> Self {
        Self {
            source_class: raw.source_class,
            event_id: raw.event_id.clone(),
            accepted_at: raw.accepted_at,
            analytic_date: raw.analytic_date,
            batch_index: raw.batch_index,
            visitor_id: raw.visitor_id,
            name: raw.name.clone(),
            t_raw: raw.t_raw,
            path: raw.path.clone(),
            device_type: raw.device_type,
            bill_class: raw.bill_class,
        }
    }
}
