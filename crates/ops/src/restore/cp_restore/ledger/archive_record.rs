//! One v1 completion record parser for planning, loading and verification.
use super::parse_sha256;
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use metrilark_metering::archive::{ARCHIVE_FORMAT, object_key};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    format: String,
    day: String,
    object: String,
    #[serde(deserialize_with = "digest")]
    pub(crate) sha256: [u8; 32],
    pub(crate) bytes: usize,
    pub(crate) usage_rows: usize,
    pub(crate) adjustment_rows: usize,
    pub(crate) done_at: DateTime<Utc>,
}

fn digest<'de, D: serde::Deserializer<'de>>(de: D) -> Result<[u8; 32], D::Error> {
    let text = String::deserialize(de)?;
    parse_sha256(&text).ok_or_else(|| serde::de::Error::custom("invalid sha256"))
}

impl Manifest {
    pub(crate) fn decode(day: NaiveDate, bytes: &[u8]) -> Option<Self> {
        // Serde also accepts positional arrays for structs. The archive
        // format is a JSON object with named fields only.
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        let record: Self = serde_json::from_slice(bytes).ok()?;
        if record.format != ARCHIVE_FORMAT
            || record.day != day.format("%Y-%m-%d").to_string()
            || record.object != object_key(day)
            || record.usage_rows.saturating_add(record.adjustment_rows) >= record.bytes
        {
            return None;
        }
        Some(record)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Usage {
    organization_id: Uuid,
    environment_id: Uuid,
    env_kind: String,
    source_class: String,
    bill_class: String,
    tariff_rules_version: i32,
    pub(crate) hour_utc: DateTime<Utc>,
}

impl Usage {
    pub(crate) fn parse(record: &Value) -> Option<(Self, i64)> {
        let row: Self = Self::deserialize(record).ok()?;
        let units = record.get("units")?.as_i64()?;
        let hour = row.hour_utc;
        (units >= 0
            && hour.minute() == 0
            && hour.second() == 0
            && hour.nanosecond() == 0
            && !row.organization_id.is_nil()
            && !row.environment_id.is_nil()
            && matches!(row.env_kind.as_str(), "production" | "staging")
            && matches!(
                row.source_class.as_str(),
                "public_browser" | "trusted_server"
            )
            && matches!(row.bill_class.as_str(), "billable" | "bot" | "diagnostic"))
        .then_some((row, units))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DayObject {
    format: String,
    day: String,
    usage: Vec<Row>,
    adjustments: Vec<serde::de::IgnoredAny>,
}

// Keep the original eight scalar values for the SQL projection. A Value
// alone would silently retain only the last copy of a duplicated column.
struct Row(Value);

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Columns;
        impl<'de> serde::de::Visitor<'de> for Columns {
            type Value = Row;
            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("a v1 archive usage object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Row, A::Error> {
                let mut row = serde_json::Map::new();
                while let Some((name, value)) = map.next_entry::<String, Value>()? {
                    if row.len() >= 8 || row.insert(name, value).is_some() {
                        return Err(serde::de::Error::custom("unexpected archive column"));
                    }
                }
                Ok(Row(Value::Object(row)))
            }
        }
        deserializer.deserialize_map(Columns)
    }
}

impl Manifest {
    pub(crate) fn usage(&self, day: NaiveDate, bytes: &[u8]) -> Option<Value> {
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        let body: DayObject = serde_json::from_slice(bytes).ok()?;
        if body.format != ARCHIVE_FORMAT
            || body.day != self.day
            || body.usage.len() != self.usage_rows
            || body.adjustments.len() != self.adjustment_rows
        {
            return None;
        }
        let mut keys = std::collections::BTreeSet::new();
        for Row(value) in &body.usage {
            let (key, _) = Usage::parse(value)?;
            if key.hour_utc.date_naive() != day || !keys.insert(key) {
                return None;
            }
        }
        Some(Value::Array(
            body.usage.into_iter().map(|row| row.0).collect(),
        ))
    }
}
