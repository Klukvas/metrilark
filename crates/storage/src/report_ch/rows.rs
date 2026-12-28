//! ClickHouse rows of the report reads and the cells and events they
//! become.

use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use metrilark_metrics::{BillClass, DayTotals, DeviceType, FunnelEvent, RawEvent, SourceClass};
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

/// One `agg_15m` bucket for foreign-TZ / until cuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agg15mBucket {
    /// Analytic (project-TZ) date the bucket belongs to — not `bucket_utc`'s UTC date.
    pub analytic_date: NaiveDate,
    pub bucket_utc: DateTime<Utc>,
    pub totals: DayTotals,
}

/// One `agg_dim_daily` row (pre source_class collapse by callers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggDimCell {
    pub analytic_date: NaiveDate,
    /// `trusted_server` cells carry server events of an event dimension.
    pub source_class: SourceClass,
    pub value: String,
    pub events: u64,
    pub pageviews: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitor_days: u64,
    /// Engaged time of the cell's pageviews, ms (`time_on_page`, ADR-0011).
    pub engaged_ms: u64,
    /// The cell's pageviews with a report.
    pub engaged_pageviews: u64,
}

/// Goal-oriented dim cell with `source_class` (ADR-0006 §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalAggCell {
    pub analytic_date: NaiveDate,
    pub source_class: SourceClass,
    pub value: String,
    pub events: u64,
    pub pageviews: u64,
    pub visitor_days: u64,
    /// Visitor-days with a pageview in the cell: a pageview goal's numerator.
    pub pageview_visitor_days: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
pub(crate) struct RawChRow {
    #[serde(with = "clickhouse::serde::uuid")]
    organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    generation: u64,
    #[serde(deserialize_with = "de_source_class")]
    source_class: SourceClass,
    event_id: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    accepted_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    project_tz: String,
    batch_index: u16,
    journal_txid: u64,
    journal_seq: i64,
    ver: u64,
    mapping_v: u16,
    schema_version: u8,
    cleaner_version: u16,
    config_version: u32,
    visitor_id: Option<u64>,
    name: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::millis")]
    occurred_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    t_raw: DateTime<Utc>,
    late: bool,
    clock_skew: bool,
    host: String,
    path: String,
    referrer_host: String,
    referrer_source: String,
    utm_source: String,
    utm_medium: String,
    utm_campaign: String,
    utm_term: String,
    utm_content: String,
    r#ref: String,
    browser: String,
    os: String,
    browser_major: u16,
    os_major: u16,
    #[serde(deserialize_with = "de_device_type")]
    device_type: DeviceType,
    properties: BTreeMap<String, String>,
    redacted_rules: BTreeMap<String, u16>,
    redacted_keys: BTreeMap<String, u16>,
    removed_keys: Vec<String>,
    has_business_key: bool,
    #[serde(deserialize_with = "de_bill_class")]
    bill_class: BillClass,
    pageview_id: String,
    engaged_ms: u32,
}

pub(crate) fn de_source_class<'de, D>(deserializer: D) -> Result<SourceClass, D::Error>
where
    D: serde::Deserializer<'de>,
{
    SourceClass::from_code(i8::deserialize(deserializer)? as i16)
        .ok_or_else(|| serde::de::Error::custom("unknown source_class"))
}

pub(super) fn de_device_type<'de, D>(deserializer: D) -> Result<DeviceType, D::Error>
where
    D: serde::Deserializer<'de>,
{
    DeviceType::from_code(i8::deserialize(deserializer)? as i16)
        .ok_or_else(|| serde::de::Error::custom("unknown device_type"))
}

pub(super) fn de_bill_class<'de, D>(deserializer: D) -> Result<BillClass, D::Error>
where
    D: serde::Deserializer<'de>,
{
    BillClass::from_code(i8::deserialize(deserializer)? as i16)
        .ok_or_else(|| serde::de::Error::custom("unknown bill_class"))
}

impl From<RawChRow> for RawEvent {
    fn from(r: RawChRow) -> Self {
        Self {
            organization_id: r.organization_id,
            project_id: r.project_id,
            environment_id: r.environment_id,
            generation: r.generation,
            source_class: r.source_class,
            event_id: r.event_id,
            accepted_at: r.accepted_at,
            analytic_date: r.analytic_date,
            project_tz: r.project_tz,
            batch_index: r.batch_index,
            journal_txid: r.journal_txid,
            journal_seq: r.journal_seq,
            ver: r.ver,
            mapping_v: r.mapping_v,
            schema_version: r.schema_version,
            cleaner_version: r.cleaner_version,
            config_version: r.config_version,
            visitor_id: r.visitor_id,
            name: r.name,
            occurred_at: r.occurred_at,
            t_raw: r.t_raw,
            late: r.late,
            clock_skew: r.clock_skew,
            host: r.host,
            path: r.path,
            referrer_host: r.referrer_host,
            referrer_source: r.referrer_source,
            utm_source: r.utm_source,
            utm_medium: r.utm_medium,
            utm_campaign: r.utm_campaign,
            utm_term: r.utm_term,
            utm_content: r.utm_content,
            r#ref: r.r#ref,
            browser: r.browser,
            os: r.os,
            browser_major: r.browser_major,
            os_major: r.os_major,
            device_type: r.device_type,
            properties: r.properties,
            redacted_rules: r.redacted_rules,
            redacted_keys: r.redacted_keys,
            removed_keys: r.removed_keys,
            has_business_key: r.has_business_key,
            bill_class: r.bill_class,
            pageview_id: r.pageview_id,
            engaged_ms: r.engaged_ms,
        }
    }
}

/// `funnel_day.ch.sql` row: only the columns the funnel engine reads.
#[derive(Debug, Clone, Deserialize, Row)]
pub(super) struct FunnelChRow {
    #[serde(deserialize_with = "de_source_class")]
    source_class: SourceClass,
    event_id: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    accepted_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    batch_index: u16,
    visitor_id: Option<u64>,
    name: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    t_raw: DateTime<Utc>,
    path: String,
    #[serde(deserialize_with = "de_device_type")]
    device_type: DeviceType,
    #[serde(deserialize_with = "de_bill_class")]
    bill_class: BillClass,
}

impl From<FunnelChRow> for FunnelEvent {
    fn from(r: FunnelChRow) -> Self {
        Self {
            source_class: r.source_class,
            event_id: r.event_id,
            accepted_at: r.accepted_at,
            analytic_date: r.analytic_date,
            batch_index: r.batch_index,
            visitor_id: r.visitor_id,
            name: r.name,
            t_raw: r.t_raw,
            path: r.path,
            device_type: r.device_type,
            bill_class: r.bill_class,
        }
    }
}
