//! ClickHouse row types for day-builder scratch inserts.

use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::mapping::{DeviceType, SourceClass};

fn ser_i8_enum<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Copy + Into<i8>,
    S: serde::Serializer,
{
    let code: i8 = (*value).into();
    serializer.serialize_i8(code)
}

fn de_source_class<'de, D>(deserializer: D) -> Result<SourceClass, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match i8::deserialize(deserializer)? {
        1 => Ok(SourceClass::PublicBrowser),
        2 => Ok(SourceClass::TrustedServer),
        other => Err(serde::de::Error::custom(format!(
            "unknown source_class {other}"
        ))),
    }
}

fn de_device_type<'de, D>(deserializer: D) -> Result<DeviceType, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match i8::deserialize(deserializer)? {
        0 => Ok(DeviceType::Unknown),
        1 => Ok(DeviceType::Desktop),
        2 => Ok(DeviceType::Mobile),
        3 => Ok(DeviceType::Tablet),
        4 => Ok(DeviceType::Bot),
        other => Err(serde::de::Error::custom(format!(
            "unknown device_type {other}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct VisitRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub visitor_id: u64,
    pub visit_no: u16,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub t_first: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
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
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_device_type")]
    pub device_type: DeviceType,
    pub paths: Vec<String>,
    pub event_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct Agg15mRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    #[serde(with = "clickhouse::serde::chrono::datetime")]
    pub bucket_utc: DateTime<Utc>,
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct AggDimRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub dimension: String,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_source_class")]
    pub source_class: SourceClass,
    pub value: String,
    pub events: u64,
    pub pageviews: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitor_days: u64,
    pub pageview_visitor_days: u64,
    pub engaged_ms: u64,
    pub engaged_pageviews: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct DiagDailyRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub kind: String,
    pub key: String,
    pub value: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct AggDayRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub source_epoch: u32,
    pub source_txid: u64,
    pub source_seq: i64,
    #[serde(with = "clickhouse::serde::chrono::datetime")]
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
