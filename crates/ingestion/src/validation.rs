//! Raw byte limits, duplicate detection, schema, then deny_unknown_fields.
use crate::{Rejection, SourceClass, fingerprint::canonical_jcs, record::Engagement};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use std::fmt;

pub const BODY_LIMIT: usize = 524_288;
pub const EVENT_LIMIT: usize = 16_384;
/// Schema batch ceiling (events in one body). The 2-02 admission witness
/// carries this number; a quota counter is 2-03.
pub const BATCH_LIMIT: usize = 100;
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    #[serde(deserialize_with = "schema_version")]
    pub schema_version: u8,
    pub event_id: String,
    pub name: String,
    pub occurred_at: String,
    pub url: Option<String>,
    pub referrer: Option<String>,
    #[serde(default)]
    pub properties: Map<String, Value>,
    pub business_key: Option<String>,
    pub pageview_id: Option<String>,
    #[serde(default, deserialize_with = "engaged_ms")]
    pub engaged_ms: Option<u32>,
}
impl Event {
    /// The engagement pair (ADR-0011). It makes the payload a signal about a
    /// pageview and not an event; the name alone never does.
    pub fn engagement(&self) -> Option<Engagement> {
        Some(Engagement {
            pageview_id: self.pageview_id.clone()?,
            engaged_ms: self.engaged_ms?,
        })
    }
}
impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Event([redacted])")
    }
}
#[derive(Debug)]
pub struct EventValidator {
    schema: jsonschema::Validator,
}
impl EventValidator {
    pub fn new() -> Result<Self, Rejection> {
        let schema =
            serde_json::from_str(include_str!("../../../docs/contracts/event.schema.json"))
                .map_err(|_| Rejection::invalid())?;
        Ok(Self {
            schema: jsonschema::validator_for(&schema).map_err(|_| Rejection::invalid())?,
        })
    }
    pub fn schema_valid(&self, event: &Value) -> bool {
        self.schema.is_valid(event)
    }
    pub fn validate(&self, raw: &str, source: SourceClass) -> Result<Event, Rejection> {
        if raw.len() > EVENT_LIMIT {
            return Err(Rejection::new(413, "payload_too_large"));
        }
        let value = unique_json(raw)?;
        check_bytes(&value)?;
        let codes = value
            .get("business_key")
            .and_then(Value::as_str)
            .map(|key| business_key_codes(key, source))
            .unwrap_or_default();
        // Collect all business-key violations before returning the schema refusal.
        let schema_valid = self.schema.is_valid(&value);
        if !codes.is_empty() {
            return Err(Rejection::fields("/business_key", codes));
        }
        if !schema_valid || !strict_identifiers(&value) {
            return Err(Rejection::invalid());
        }
        let event: Event = serde_json::from_value(value).map_err(|_| Rejection::invalid())?;
        // Visible time is what a browser saw; the schema cannot tell sources.
        if event.engagement().is_some() && source != SourceClass::PublicBrowser {
            return Err(Rejection::invalid());
        }
        crate::time::parse_occurred_at(&event.occurred_at)?;
        Ok(event)
    }
}
// JSON Schema's numeric const accepts 1, 1.0 and 1e0 equally.
fn schema_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = Value::deserialize(deserializer)?;
    if value.as_f64() == Some(1.0) {
        Ok(1)
    } else {
        Err(serde::de::Error::custom("invalid schema version"))
    }
}
// Likewise an integer may arrive as 1500.0 or 15e2; the bound is the schema's.
fn engaged_ms<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    value
        .as_f64()
        .filter(|ms| ms.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(ms))
        .map(|ms| Some(ms as u32))
        .ok_or_else(|| serde::de::Error::custom("invalid engaged_ms"))
}
fn check_bytes(value: &Value) -> Result<(), Rejection> {
    if ["url", "referrer"]
        .into_iter()
        .any(|field| value[field].as_str().is_some_and(|text| text.len() > 2048))
    {
        return Err(Rejection::invalid());
    }
    if let Some(properties) = value.get("properties")
        && (properties.as_object().is_some_and(|properties| {
            properties
                .values()
                .any(|value| value.as_str().is_some_and(|s| s.len() > 256))
        }) || canonical_jcs(properties)?.len() > 4096)
    {
        return Err(Rejection::invalid());
    }
    Ok(())
}
pub fn business_key_codes(value: &str, source: SourceClass) -> Vec<&'static str> {
    static E164: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\A\+[0-9]{8,15}\z"));
    let rules = [
        ("browser_source", source != SourceClass::TrustedServer),
        ("length", !(1..=128).contains(&value.len())),
        (
            "charset",
            value
                .bytes()
                .any(|byte| !(0x21..=0x7e).contains(&byte) || byte == b'@'),
        ),
        ("jwt", crate::pii::is_jwt(value)),
        (
            "e164",
            E164.as_ref().is_ok_and(|regex| regex.is_match(value)),
        ),
    ];
    rules
        .into_iter()
        .filter_map(|(code, violates)| violates.then_some(code))
        .collect()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch<'a> {
    batch_id: Option<String>,
    #[serde(borrow)]
    events: Vec<&'a RawValue>,
}
pub struct RawRequest<'a> {
    pub batch_id: Option<String>,
    pub is_batch: bool,
    pub events: Vec<&'a RawValue>,
}
impl fmt::Debug for RawRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RawRequest([redacted])")
    }
}
pub fn split_body(body: &[u8]) -> Result<RawRequest<'_>, Rejection> {
    if body.len() > BODY_LIMIT {
        return Err(Rejection::new(413, "payload_too_large"));
    }
    let raw: &RawValue = serde_json::from_slice(body).map_err(|_| Rejection::invalid())?;
    let envelope: std::collections::BTreeMap<String, &RawValue> =
        serde_json::from_str(raw.get()).map_err(|_| Rejection::invalid())?;
    if !envelope.contains_key("events") {
        return Ok(RawRequest {
            batch_id: None,
            is_batch: false,
            events: vec![raw],
        });
    }
    if envelope
        .get("batch_id")
        .is_some_and(|value| value.get() == "null")
    {
        return Err(Rejection::invalid());
    }
    // The shallow envelope check preserves each raw event for per-event refusals.
    check_envelope(raw.get())?;
    let batch: Batch<'_> = serde_json::from_str(raw.get()).map_err(|_| Rejection::invalid())?;
    if batch.events.len() > BATCH_LIMIT {
        return Err(Rejection::new(413, "payload_too_large"));
    }
    if batch.events.is_empty()
        || batch.batch_id.as_ref().is_some_and(|id| {
            id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
    {
        return Err(Rejection::invalid());
    }
    Ok(RawRequest {
        batch_id: batch.batch_id,
        is_batch: true,
        events: batch.events,
    })
}
fn check_envelope(raw: &str) -> Result<(), Rejection> {
    struct Envelope;
    impl<'de> Visitor<'de> for Envelope {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("batch envelope")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut keys = std::collections::BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key) {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
                map.next_value::<&RawValue>()?;
            }
            Ok(())
        }
    }
    let mut deserializer = serde_json::Deserializer::from_str(raw);
    deserializer
        .deserialize_map(Envelope)
        .map_err(|_| Rejection::invalid())
}
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}
struct UniqueVisitor;
impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON without duplicate keys")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Unique, M::Error> {
        let mut result = Map::new();
        while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
            if result.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate key"));
            }
        }
        Ok(Unique(Value::Object(result)))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Unique, S::Error> {
        let mut result = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            result.push(value);
        }
        Ok(Unique(Value::Array(result)))
    }
    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Unique, E> {
        serde_json::Number::from_f64(value)
            .map(|number| Unique(Value::Number(number)))
            .ok_or_else(|| E::custom("nonfinite number"))
    }
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
}
pub fn unique_json(raw: &str) -> Result<Value, Rejection> {
    serde_json::from_str::<Unique>(raw)
        .map(|Unique(value)| value)
        .map_err(|_| Rejection::invalid())
}
fn strict_identifiers(value: &Value) -> bool {
    let clean = |text: &str| !text.bytes().any(|byte| byte.is_ascii_control());
    ["name", "event_id", "pageview_id"]
        .into_iter()
        .all(|key| value[key].as_str().is_none_or(clean))
        && value["properties"]
            .as_object()
            .is_none_or(|properties| properties.keys().all(|key| clean(key)))
}
