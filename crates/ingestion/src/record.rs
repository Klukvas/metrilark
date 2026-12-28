//! Durable payload v1. No dedup tag, IP, raw UA or business key can be serialized.
use crate::{
    journal::EnvKind,
    privacy::{CleanUrl, StageOne},
    ua::ParsedUa,
    validation::Event,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillClass {
    Billable,
    Bot,
    Diagnostic,
}
/// seq/txid are deliberately absent: the storage adapter must use SQL defaults.
#[derive(Clone)]
pub struct JournalRecord {
    pub accepted_at: DateTime<Utc>,
    pub environment_id: Uuid,
    pub source_class: crate::SourceClass,
    pub event_id: String,
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub env_kind: EnvKind,
    pub record_bytes: i32,
    pub batch_index: u16,
    pub generation: i64,
    pub analytic_date: NaiveDate,
    pub tariff_rules_version: i64,
    pub bill_class: BillClass,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub payload_format: u16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    pub payload: Vec<u8>,
}
impl std::fmt::Debug for JournalRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JournalRecord([redacted])")
    }
}
#[derive(Clone, Serialize)]
pub struct PayloadV1 {
    pub name: String,
    pub occurred_at: i64,
    pub url: Option<CleanUrl>,
    pub referrer_host: Option<String>,
    pub referrer_source: Option<String>,
    pub properties: Map<String, Value>,
    pub visitor_id: Option<u64>,
    #[serde(flatten)]
    pub ua: ParsedUa,
    pub project_tz: String,
    pub day_start: DateTime<Utc>,
    pub config_version: i64,
    #[serde(flatten)]
    pub redactions: Redactions,
    /// Written only for a signal, so the bytes of every event payload stay
    /// the ones of format 1.
    #[serde(flatten)]
    pub engagement: Option<Engagement>,
}
/// Visible time of one pageview as its browser reported it (ADR-0011).
#[derive(Clone, Serialize)]
pub struct Engagement {
    pub pageview_id: String,
    pub engaged_ms: u32,
}
impl std::fmt::Debug for Engagement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Engagement([redacted])")
    }
}
impl std::fmt::Debug for PayloadV1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PayloadV1([redacted])")
    }
}
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redactions {
    pub redacted_rules: BTreeMap<String, u32>,
    pub redacted_keys: BTreeMap<String, u32>,
    pub removed_keys: Vec<String>,
}
impl std::fmt::Debug for Redactions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Redactions([redacted])")
    }
}
impl Redactions {
    pub(crate) fn from_cleaning(event: &Event, stage1: &StageOne, stage2: &StageOne) -> Self {
        let properties = event
            .properties
            .iter()
            .filter_map(|(key, value)| {
                stage1.properties.get(key)?;
                crate::pii::redaction_rule(value.as_str()?).map(|rule| (key.clone(), rule))
            })
            .collect::<Vec<_>>();
        let removed_rules = event
            .properties
            .keys()
            .filter(|key| crate::pii::forbidden_key(key))
            .map(|_| "pii_key");
        let rules = properties
            .iter()
            .map(|(_, rule)| *rule)
            .chain(url_rules(event.url.as_deref()))
            .chain(removed_rules)
            .fold(BTreeMap::new(), |mut counts, rule| {
                *counts.entry(rule.to_owned()).or_insert(0) += 1;
                counts
            });
        Self {
            redacted_rules: rules,
            redacted_keys: properties.into_iter().map(|(key, _)| (key, 1)).collect(),
            removed_keys: event
                .properties
                .keys()
                .filter(|key| !stage2.properties.contains_key(*key))
                .take(30)
                .cloned()
                .collect(),
        }
    }
}
fn url_rules(raw: Option<&str>) -> Vec<&'static str> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let raw = raw.trim_matches(|c: char| c <= ' ');
    let input = if raw.starts_with('/') {
        format!("https://base.invalid{raw}")
    } else {
        raw.into()
    };
    let Ok(url) = url::Url::parse(&input) else {
        return Vec::new();
    };
    let path_rules = url
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .filter_map(crate::privacy::segment_rule);
    let query_rules = crate::privacy::PARAMS.into_iter().filter_map(|key| {
        let (_, value) = url.query_pairs().find(|(name, _)| name == key)?;
        (value.len() <= 128)
            .then(|| crate::pii::redaction_rule(&value))
            .flatten()
    });
    path_rules.chain(query_rules).collect()
}
