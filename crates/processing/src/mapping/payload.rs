//! Decode journal `payload_format` 1 (and f−1 while equal to f).

use super::{DeviceType, MappingError};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub(super) struct PayloadBody {
    pub name: String,
    pub occurred_at: i64,
    #[serde(default)]
    pub url: Option<CleanUrl>,
    #[serde(default)]
    pub referrer_host: Option<String>,
    #[serde(default)]
    pub referrer_source: Option<String>,
    #[serde(default)]
    pub properties: Map<String, Value>,
    #[serde(default)]
    pub visitor_id: Option<u64>,
    #[serde(default)]
    pub browser_family: Option<String>,
    #[serde(default)]
    pub browser_major: Option<String>,
    #[serde(default)]
    pub os_family: Option<String>,
    #[serde(default)]
    pub os_major: Option<String>,
    #[serde(default)]
    device_type: PayloadDeviceType,
    pub project_tz: String,
    pub day_start: DateTime<Utc>,
    pub config_version: i64,
    #[serde(default)]
    pub redacted_rules: BTreeMap<String, u32>,
    #[serde(default)]
    pub redacted_keys: BTreeMap<String, u32>,
    #[serde(default)]
    pub removed_keys: Vec<String>,
    /// The engagement pair, absent on every ordinary event (ADR-0011).
    #[serde(default)]
    pub pageview_id: Option<String>,
    #[serde(default)]
    pub engaged_ms: Option<u32>,
}

impl PayloadBody {
    pub(super) fn device_type(&self) -> DeviceType {
        self.device_type.into()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CleanUrl {
    #[serde(default)]
    pub host: Option<String>,
    pub path: String,
    #[serde(default)]
    pub utm_source: Option<String>,
    #[serde(default)]
    pub utm_medium: Option<String>,
    #[serde(default)]
    pub utm_campaign: Option<String>,
    #[serde(default)]
    pub utm_term: Option<String>,
    #[serde(default)]
    pub utm_content: Option<String>,
    #[serde(default, rename = "ref")]
    pub r#ref: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PayloadDeviceType {
    #[default]
    Unknown,
    Desktop,
    Mobile,
    Tablet,
    Bot,
}

impl From<PayloadDeviceType> for DeviceType {
    fn from(value: PayloadDeviceType) -> Self {
        match value {
            PayloadDeviceType::Unknown => Self::Unknown,
            PayloadDeviceType::Desktop => Self::Desktop,
            PayloadDeviceType::Mobile => Self::Mobile,
            PayloadDeviceType::Tablet => Self::Tablet,
            PayloadDeviceType::Bot => Self::Bot,
        }
    }
}

pub(super) fn decode_payload(format: u16, bytes: &[u8]) -> Result<PayloadBody, MappingError> {
    // f and f−1 are both 1 until format 2 lands (operations matrix).
    if format != 1 {
        return Err(MappingError::UnsupportedPayloadFormat(format));
    }
    serde_json::from_slice(bytes).map_err(|error| MappingError::Payload(error.to_string()))
}
