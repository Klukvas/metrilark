//! ClickHouse row types for raw, staging and quarantine (data-model.md).

use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i8)]
pub enum EnvKind {
    Production = 1,
    Staging = 2,
}

impl EnvKind {
    pub fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::Production),
            2 => Some(Self::Staging),
            _ => None,
        }
    }
}

impl From<EnvKind> for i8 {
    fn from(value: EnvKind) -> Self {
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

/// Typed columns of `journal.event` plus the opaque payload bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct JournalEvent<'a> {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub source_class: SourceClass,
    pub event_id: &'a str,
    pub accepted_at: DateTime<Utc>,
    pub analytic_date: NaiveDate,
    pub batch_index: u16,
    pub journal_epoch: u32,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub payload_format: u16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    pub env_kind: EnvKind,
    pub bill_class: BillClass,
    pub payload: &'a [u8],
}

impl std::fmt::Debug for JournalEvent<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalEvent")
            .field("event_id", &self.event_id)
            .field("journal_seq", &self.journal_seq)
            .field("payload_format", &self.payload_format)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawTarget {
    Production,
    Staging,
}

impl RawTarget {
    /// Diagnostic-token events stay out of `events_raw`; an engagement signal
    /// carries the same class only to be free of charge and belongs next to
    /// the pageview it reports on (ADR-0011). Ingestion never takes the
    /// signal's fields from a diagnostic token, so the two cannot be mixed.
    pub fn from_journal(env_kind: EnvKind, bill_class: BillClass, is_engagement: bool) -> Self {
        let diagnostic = bill_class == BillClass::Diagnostic && !is_engagement;
        if env_kind == EnvKind::Staging || diagnostic {
            Self::Staging
        } else {
            Self::Production
        }
    }

    pub const fn table(self) -> &'static str {
        match self {
            Self::Production => "events_raw",
            Self::Staging => "events_raw_staging",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MappedRow {
    pub target: RawTarget,
    pub row: RawEvent,
}

/// RowBinary-compatible `events_raw` / `events_raw_staging` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct RawEvent {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_source_class")]
    pub source_class: SourceClass,
    pub event_id: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub accepted_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::date")]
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
    #[serde(with = "clickhouse::serde::chrono::datetime64::millis")]
    pub occurred_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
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
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_device_type")]
    pub device_type: DeviceType,
    /// Key order is byte-sorted (`BTreeMap`) so RowBinary bytes are deterministic.
    pub properties: BTreeMap<String, String>,
    pub redacted_rules: BTreeMap<String, u16>,
    pub redacted_keys: BTreeMap<String, u16>,
    pub removed_keys: Vec<String>,
    pub has_business_key: bool,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_bill_class")]
    pub bill_class: BillClass,
    /// Set only on an engagement signal: the `event_id` of its pageview.
    pub pageview_id: String,
    pub engaged_ms: u32,
}

impl RawEvent {
    pub fn is_engagement(&self) -> bool {
        !self.pageview_id.is_empty()
    }
}

/// RowBinary-compatible `quarantine` row. No exception text field exists.
///
/// Includes journal fields needed by g(j) on reprocess (3-13 / ADR-0006 §1, §9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct QuarantineRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub generation: u64,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_source_class")]
    pub source_class: SourceClass,
    pub event_id: String,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub accepted_at: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub journal_epoch: u32,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub ver: u64,
    pub mapping_v: u16,
    pub error_code: String,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_bill_class")]
    pub bill_class: BillClass,
    pub field_path: String,
    pub payload: String,
    pub batch_index: u16,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub payload_format: u16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    #[serde(serialize_with = "ser_i8_enum", deserialize_with = "de_env_kind")]
    pub env_kind: EnvKind,
}

fn ser_i8_enum<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Copy + Into<i8>,
    S: serde::Serializer,
{
    let code: i8 = (*value).into();
    serializer.serialize_i8(code)
}

impl From<SourceClass> for i8 {
    fn from(value: SourceClass) -> Self {
        value as i8
    }
}
impl From<BillClass> for i8 {
    fn from(value: BillClass) -> Self {
        value as i8
    }
}
impl From<DeviceType> for i8 {
    fn from(value: DeviceType) -> Self {
        value as i8
    }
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

fn de_bill_class<'de, D>(deserializer: D) -> Result<BillClass, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match i8::deserialize(deserializer)? {
        1 => Ok(BillClass::Billable),
        2 => Ok(BillClass::Bot),
        3 => Ok(BillClass::Diagnostic),
        other => Err(serde::de::Error::custom(format!(
            "unknown bill_class {other}"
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

fn de_env_kind<'de, D>(deserializer: D) -> Result<EnvKind, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match i8::deserialize(deserializer)? {
        1 => Ok(EnvKind::Production),
        2 => Ok(EnvKind::Staging),
        other => Err(serde::de::Error::custom(format!(
            "unknown env_kind {other}"
        ))),
    }
}
