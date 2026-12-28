//! Pure journal → raw/staging/quarantine projection (ADR-0006 §2, g(j)).
//!
//! `mapping_v` is the only version axis for this function. Payload decode accepts
//! the current `payload_format` and the previous one (operations «сначала читатель»).

mod payload;
mod types;

pub use types::{
    BillClass, DeviceType, EnvKind, JournalEvent, MappedRow, QuarantineRow, RawEvent, RawTarget,
    SourceClass,
};

use chrono::{DateTime, Duration, Utc};
use payload::{PayloadBody, decode_payload};
use thiserror::Error;

/// Current worker mapping version written into every raw/quarantine row.
pub const CURRENT_MAPPING_V: u16 = 1;

/// Current payload format written by ingestion (`payload_format = 1`).
pub const PAYLOAD_FORMAT_CURRENT: u16 = 1;

/// Previous payload format still readable while records remain in the journal.
/// Equal to current until format 2 is introduced (operations matrix: f and f−1).
pub const PAYLOAD_FORMAT_PREVIOUS: u16 = 1;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MappingError {
    #[error("unsupported payload_format {0}")]
    UnsupportedPayloadFormat(u16),
    #[error("payload decode failed: {0}")]
    Payload(String),
    #[error("config_version out of UInt32 range")]
    ConfigVersionRange,
    #[error("mapping_v mismatch: row {row}, worker {worker}")]
    MappingVersion { row: u16, worker: u16 },
}

/// `ver = INT64_MAX − journal_seq` (ADR-0006 §2): smaller journal offset wins.
pub fn ver(journal_seq: i64) -> u64 {
    (i64::MAX as u64).wrapping_sub(journal_seq as u64)
}

/// `t_raw` from metrics.md: `accepted_at` on clock_skew, else clamp to
/// `[max(accepted_at − 15 min, day_start), accepted_at]` using payload `day_start`.
pub fn t_raw(
    accepted_at: DateTime<Utc>,
    occurred_at: DateTime<Utc>,
    day_start: DateTime<Utc>,
    clock_skew: bool,
) -> DateTime<Utc> {
    if clock_skew {
        return accepted_at;
    }
    let lower = (accepted_at - Duration::minutes(15)).max(day_start);
    occurred_at.max(lower).min(accepted_at)
}

/// Map one journal event to a production or staging raw row.
///
/// `deleted_keys` is the registry snapshot argument (empty until S5/S6 filter).
/// Keys present in the set are stripped from `properties`, `redacted_keys` and
/// `removed_keys` (К-32); S3 accepts an empty snapshot in library tests.
pub fn map_journal_event(
    event: &JournalEvent<'_>,
    mapping_v: u16,
    deleted_keys: &std::collections::BTreeSet<&str>,
) -> Result<MappedRow, MappingError> {
    if mapping_v != CURRENT_MAPPING_V {
        return Err(MappingError::MappingVersion {
            row: mapping_v,
            worker: CURRENT_MAPPING_V,
        });
    }
    if !supported_payload_format(event.payload_format) {
        return Err(MappingError::UnsupportedPayloadFormat(event.payload_format));
    }
    let body = decode_payload(event.payload_format, event.payload)?;
    let row = raw_from_parts(event, mapping_v, &body, deleted_keys)?;
    let row = if row.is_engagement() {
        without_identity(row)
    } else {
        row
    };
    Ok(MappedRow {
        target: RawTarget::from_journal(event.env_kind, event.bill_class, row.is_engagement()),
        row,
    })
}

/// Build a quarantine row from a journal event. Never stores exception text
/// (ADR-0006 §9 / privacy.md): only `error_code` and `field_path`.
///
/// Deleted property keys are stripped from the stored payload (К-32 / ADR-0007 §4:
/// quarantine is behind the deletion filter). Reprocess (3-13) applies the same
/// filter again.
pub fn quarantine_row(
    event: &JournalEvent<'_>,
    mapping_v: u16,
    error_code: &str,
    field_path: &str,
    deleted_keys: &std::collections::BTreeSet<&str>,
) -> Result<QuarantineRow, MappingError> {
    if !supported_payload_format(event.payload_format) {
        return Err(MappingError::UnsupportedPayloadFormat(event.payload_format));
    }
    // Payload must still decode: quarantine stores the cleaned journal payload bytes
    // as UTF-8 text. Exception text is never a column (ADR-0006 §9 / privacy.md).
    let _ = decode_payload(event.payload_format, event.payload)?;
    let raw = std::str::from_utf8(event.payload)
        .map_err(|error| MappingError::Payload(error.to_string()))?;
    let payload = redact_deleted_keys_in_payload(raw, deleted_keys)?;
    Ok(QuarantineRow {
        organization_id: event.organization_id,
        project_id: event.project_id,
        environment_id: event.environment_id,
        generation: event.generation,
        source_class: event.source_class,
        event_id: event.event_id.to_owned(),
        accepted_at: event.accepted_at,
        analytic_date: event.analytic_date,
        journal_epoch: event.journal_epoch,
        journal_txid: event.journal_txid,
        journal_seq: event.journal_seq,
        ver: ver(event.journal_seq),
        mapping_v,
        error_code: error_code.to_owned(),
        bill_class: event.bill_class,
        field_path: field_path.to_owned(),
        payload,
        batch_index: event.batch_index,
        schema_version: event.schema_version,
        cleaner_version: event.cleaner_version,
        payload_format: event.payload_format,
        late: event.late,
        clock_skew: event.clock_skew,
        has_business_key: event.has_business_key,
        env_kind: event.env_kind,
    })
}

/// Strip deleted property-key names from a journal JSON payload (К-32).
pub fn redact_deleted_keys_in_payload(
    payload: &str,
    deleted_keys: &std::collections::BTreeSet<&str>,
) -> Result<String, MappingError> {
    if deleted_keys.is_empty() {
        return Ok(payload.to_owned());
    }
    let mut value: serde_json::Value =
        serde_json::from_str(payload).map_err(|error| MappingError::Payload(error.to_string()))?;
    if let Some(obj) = value.as_object_mut() {
        if let Some(props) = obj.get_mut("properties").and_then(|v| v.as_object_mut()) {
            for key in deleted_keys {
                props.remove(*key);
            }
        }
        if let Some(redacted) = obj.get_mut("redacted_keys").and_then(|v| v.as_object_mut()) {
            for key in deleted_keys {
                redacted.remove(*key);
            }
        }
        if let Some(removed) = obj.get_mut("removed_keys").and_then(|v| v.as_array_mut()) {
            removed.retain(|item| {
                item.as_str()
                    .map(|name| !deleted_keys.contains(name))
                    .unwrap_or(true)
            });
        }
    }
    serde_json::to_string(&value).map_err(|error| MappingError::Payload(error.to_string()))
}

fn supported_payload_format(format: u16) -> bool {
    format == PAYLOAD_FORMAT_CURRENT || format == PAYLOAD_FORMAT_PREVIOUS
}

fn raw_from_parts(
    event: &JournalEvent<'_>,
    mapping_v: u16,
    body: &PayloadBody,
    deleted_keys: &std::collections::BTreeSet<&str>,
) -> Result<RawEvent, MappingError> {
    let config_version =
        u32::try_from(body.config_version).map_err(|_| MappingError::ConfigVersionRange)?;
    let occurred_at = DateTime::<Utc>::from_timestamp_millis(body.occurred_at)
        .ok_or_else(|| MappingError::Payload("occurred_at out of range".into()))?;
    let t_raw = t_raw(
        event.accepted_at,
        occurred_at,
        body.day_start,
        event.clock_skew,
    );

    let (host, path, utm_source, utm_medium, utm_campaign, utm_term, utm_content, r#ref) =
        match &body.url {
            Some(url) => (
                null_as_empty(url.host.as_deref()),
                url.path.clone(),
                null_as_empty(url.utm_source.as_deref()),
                null_as_empty(url.utm_medium.as_deref()),
                null_as_empty(url.utm_campaign.as_deref()),
                null_as_empty(url.utm_term.as_deref()),
                null_as_empty(url.utm_content.as_deref()),
                null_as_empty(url.r#ref.as_deref()),
            ),
            None => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };

    // BTreeMap: Map column key order is sorted by UTF-8 key bytes (g(j) determinism).
    let mut properties = std::collections::BTreeMap::new();
    for (key, value) in &body.properties {
        if deleted_keys.contains(key.as_str()) {
            continue;
        }
        if value.is_null() {
            continue;
        }
        properties.insert(key.clone(), property_text(value)?);
    }

    let redacted_rules = body
        .redacted_rules
        .iter()
        .map(|(key, count)| (key.clone(), saturate_u16(*count)))
        .collect();
    let mut redacted_keys = std::collections::BTreeMap::new();
    for (key, count) in &body.redacted_keys {
        if deleted_keys.contains(key.as_str()) {
            continue;
        }
        redacted_keys.insert(key.clone(), saturate_u16(*count));
    }
    let removed_keys: Vec<String> = body
        .removed_keys
        .iter()
        .filter(|key| !deleted_keys.contains(key.as_str()))
        .cloned()
        .collect();

    Ok(RawEvent {
        organization_id: event.organization_id,
        project_id: event.project_id,
        environment_id: event.environment_id,
        generation: event.generation,
        source_class: event.source_class,
        event_id: event.event_id.to_owned(),
        accepted_at: event.accepted_at,
        analytic_date: event.analytic_date,
        project_tz: body.project_tz.clone(),
        batch_index: event.batch_index,
        journal_txid: event.journal_txid,
        journal_seq: event.journal_seq,
        ver: ver(event.journal_seq),
        mapping_v,
        schema_version: event.schema_version,
        cleaner_version: event.cleaner_version,
        config_version,
        visitor_id: body.visitor_id,
        name: body.name.clone(),
        occurred_at,
        t_raw,
        late: event.late,
        clock_skew: event.clock_skew,
        host,
        path,
        referrer_host: null_as_empty(body.referrer_host.as_deref()),
        referrer_source: null_as_empty(body.referrer_source.as_deref()),
        utm_source,
        utm_medium,
        utm_campaign,
        utm_term,
        utm_content,
        r#ref,
        browser: body.browser_family.clone().unwrap_or_default(),
        os: body.os_family.clone().unwrap_or_default(),
        browser_major: parse_major(body.browser_major.as_deref()),
        os_major: parse_major(body.os_major.as_deref()),
        device_type: body.device_type(),
        properties,
        redacted_rules,
        redacted_keys,
        removed_keys,
        has_business_key: event.has_business_key,
        bill_class: event.bill_class,
        pageview_id: null_as_empty(body.pageview_id.as_deref()),
        engaged_ms: body.engaged_ms.unwrap_or(0),
    })
}

/// An engagement signal is stored without a visitor and without anything
/// derived from the User-Agent (ADR-0011): it may name a pageview of another
/// day, and a visitor next to that name would join two daily identifiers.
/// Ingestion already leaves them out; the table does not depend on it.
fn without_identity(row: RawEvent) -> RawEvent {
    RawEvent {
        visitor_id: None,
        browser: String::new(),
        os: String::new(),
        browser_major: 0,
        os_major: 0,
        device_type: DeviceType::Unknown,
        ..row
    }
}

fn null_as_empty(value: Option<&str>) -> String {
    value.unwrap_or("").to_owned()
}

fn saturate_u16(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn parse_major(raw: Option<&str>) -> u16 {
    raw.and_then(|value| value.parse().ok()).unwrap_or(0)
}

/// Non-string property → JCS literal (metrics.md / консилиум 3-14); strings as-is.
fn property_text(value: &serde_json::Value) -> Result<String, MappingError> {
    match value {
        serde_json::Value::String(text) => Ok(text.clone()),
        other => {
            let bytes = serde_json_canonicalizer::to_vec(other)
                .map_err(|error| MappingError::Payload(error.to_string()))?;
            String::from_utf8(bytes).map_err(|error| MappingError::Payload(error.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn event_with_payload(payload: &[u8], clock_skew: bool) -> JournalEvent<'static> {
        // Leak is fine in unit tests; keeps lifetimes simple for fixtures.
        let payload = Box::leak(payload.to_vec().into_boxed_slice());
        JournalEvent {
            organization_id: Uuid::nil(),
            project_id: Uuid::from_u128(1),
            environment_id: Uuid::from_u128(2),
            generation: 7,
            source_class: SourceClass::PublicBrowser,
            event_id: "evt-1",
            accepted_at: Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 100,
            journal_seq: 42,
            schema_version: 1,
            cleaner_version: 2,
            payload_format: 1,
            late: false,
            clock_skew,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            payload,
        }
    }

    fn minimal_payload(day_start: &str, occurred_ms: i64) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "name": "pageview",
            "occurred_at": occurred_ms,
            "project_tz": "UTC",
            "day_start": day_start,
            "config_version": 4,
            "redacted_rules": {},
            "redacted_keys": {},
            "removed_keys": [],
            "device_type": "desktop",
            "properties": {"plan": "pro", "tier": 1, "flag": true}
        }))
        .expect("fixture")
    }

    #[test]
    fn ver_is_int64_max_minus_seq() {
        assert_eq!(ver(0), i64::MAX as u64);
        assert_eq!(ver(42), (i64::MAX as u64) - 42);
        assert_eq!(ver(i64::MAX), 0);
    }

    #[test]
    fn t_raw_uses_day_start_not_worker_tzdata() {
        let accepted = Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap();
        let day_start = Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap();
        let occurred = Utc.with_ymd_and_hms(2026, 11, 11, 11, 50, 0).unwrap();
        assert_eq!(t_raw(accepted, occurred, day_start, false), occurred);

        let too_early = Utc.with_ymd_and_hms(2026, 11, 10, 23, 0, 0).unwrap();
        assert_eq!(
            t_raw(accepted, too_early, day_start, false),
            day_start.max(accepted - Duration::minutes(15))
        );

        let future = Utc.with_ymd_and_hms(2026, 11, 11, 13, 0, 0).unwrap();
        assert_eq!(t_raw(accepted, future, day_start, false), accepted);
        assert_eq!(t_raw(accepted, future, day_start, true), accepted);
    }

    #[test]
    fn mapping_sets_ver_and_property_jcs() {
        let day = "2026-11-11T00:00:00Z";
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let event = event_with_payload(&minimal_payload(day, occurred), false);
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap();
        assert_eq!(mapped.target, RawTarget::Production);
        assert_eq!(mapped.row.ver, ver(42));
        assert_eq!(mapped.row.mapping_v, CURRENT_MAPPING_V);
        assert_eq!(
            mapped.row.properties.get("plan").map(String::as_str),
            Some("pro")
        );
        assert_eq!(
            mapped.row.properties.get("tier").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            mapped.row.properties.get("flag").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            mapped.row.t_raw,
            Utc.with_ymd_and_hms(2026, 11, 11, 11, 55, 0).unwrap()
        );
    }

    #[test]
    fn staging_and_diagnostic_route_to_staging_table() {
        let day = "2026-11-11T00:00:00Z";
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let payload = minimal_payload(day, occurred);
        let mut staging = event_with_payload(&payload, false);
        staging.env_kind = EnvKind::Staging;
        assert_eq!(
            map_journal_event(&staging, CURRENT_MAPPING_V, &BTreeSet::new())
                .unwrap()
                .target,
            RawTarget::Staging
        );
        let mut diagnostic = event_with_payload(&payload, false);
        diagnostic.bill_class = BillClass::Diagnostic;
        assert_eq!(
            map_journal_event(&diagnostic, CURRENT_MAPPING_V, &BTreeSet::new())
                .unwrap()
                .target,
            RawTarget::Staging
        );
    }

    /// ADR-0011: a signal shares the class of a token event but belongs next
    /// to its pageview; the fields decide, not the class or the name.
    #[test]
    fn an_engagement_signal_routes_to_the_table_of_its_pageview() {
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let mut body: serde_json::Value =
            serde_json::from_slice(&minimal_payload("2026-11-11T00:00:00Z", occurred)).unwrap();
        body["name"] = json!("engagement");
        let named = serde_json::to_vec(&body).unwrap();
        body["pageview_id"] = json!("019a0001-0000-7000-8000-000000000001");
        body["engaged_ms"] = json!(1500);
        // What a payload must not bring into the table (ADR-0011).
        body["visitor_id"] = json!(7);
        body["browser_family"] = json!("Safari");
        body["browser_major"] = json!("18");
        body["os_family"] = json!("Mac OS X");
        body["os_major"] = json!("14");
        let signal = serde_json::to_vec(&body).unwrap();
        let map = |payload: &[u8], env_kind| {
            let event = JournalEvent {
                env_kind,
                bill_class: BillClass::Diagnostic,
                ..event_with_payload(payload, false)
            };
            map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap()
        };
        let mapped = map(&signal, EnvKind::Production);
        assert_eq!(mapped.target, RawTarget::Production);
        assert_eq!(
            (mapped.row.pageview_id.as_str(), mapped.row.engaged_ms),
            ("019a0001-0000-7000-8000-000000000001", 1500)
        );
        let row = &mapped.row;
        assert_eq!(
            (row.visitor_id, row.device_type),
            (None, DeviceType::Unknown)
        );
        assert_eq!((row.browser.as_str(), row.browser_major), ("", 0));
        assert_eq!((row.os.as_str(), row.os_major), ("", 0));
        assert_eq!(map(&signal, EnvKind::Staging).target, RawTarget::Staging);
        let token_event = map(&named, EnvKind::Production);
        assert_eq!(token_event.target, RawTarget::Staging);
        assert_eq!(
            (
                token_event.row.pageview_id.as_str(),
                token_event.row.engaged_ms
            ),
            ("", 0)
        );
    }

    #[test]
    fn quarantine_has_no_exception_text_channel() {
        let day = "2026-11-11T00:00:00Z";
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let event = event_with_payload(&minimal_payload(day, occurred), false);
        let row = quarantine_row(
            &event,
            CURRENT_MAPPING_V,
            "TYPE_MISMATCH",
            "/properties/plan",
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(row.error_code, "TYPE_MISMATCH");
        assert_eq!(row.field_path, "/properties/plan");
        assert!(!row.payload.contains("exception"));
        assert!(!row.field_path.to_ascii_lowercase().contains("exception"));
        assert_eq!(row.ver, ver(42));
    }

    #[test]
    fn quarantine_payload_strips_deleted_keys() {
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let payload = format!(
            r#"{{"name":"pageview","occurred_at":{occurred},"project_tz":"UTC","day_start":"2026-11-11T00:00:00Z","config_version":1,"device_type":"desktop","properties":{{"secret":"x","ok":"y"}},"redacted_rules":{{}},"redacted_keys":{{"secret":1}},"removed_keys":["secret"]}}"#
        );
        let event = event_with_payload(payload.as_bytes(), false);
        let deleted = BTreeSet::from(["secret"]);
        let row = quarantine_row(
            &event,
            CURRENT_MAPPING_V,
            "TYPE_MISMATCH",
            "/properties/ok",
            &deleted,
        )
        .unwrap();
        assert!(!row.payload.contains("secret"));
        assert!(row.payload.contains("ok"));
    }

    #[test]
    fn deleted_keys_snapshot_strips_properties() {
        let day = "2026-11-11T00:00:00Z";
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let event = event_with_payload(&minimal_payload(day, occurred), false);
        let deleted = BTreeSet::from(["plan"]);
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &deleted).unwrap();
        assert!(!mapped.row.properties.contains_key("plan"));
        assert!(mapped.row.properties.contains_key("tier"));
    }

    #[test]
    fn deleted_keys_strip_redacted_and_removed() {
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let payload = format!(
            r#"{{"name":"pageview","occurred_at":{occurred},"project_tz":"UTC","day_start":"2026-11-11T00:00:00Z","config_version":1,"device_type":"desktop","properties":{{"keep":"1","gone":"2"}},"redacted_rules":{{}},"redacted_keys":{{"gone":1,"keep":2}},"removed_keys":["gone","keep"]}}"#
        );
        let event = event_with_payload(payload.as_bytes(), false);
        let deleted = BTreeSet::from(["gone"]);
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &deleted).unwrap();
        assert!(!mapped.row.properties.contains_key("gone"));
        assert!(!mapped.row.redacted_keys.contains_key("gone"));
        assert!(!mapped.row.removed_keys.iter().any(|k| k == "gone"));
        assert!(mapped.row.properties.contains_key("keep"));
        assert!(mapped.row.redacted_keys.contains_key("keep"));
        assert!(mapped.row.removed_keys.iter().any(|k| k == "keep"));
    }

    #[test]
    fn unknown_payload_format_is_rejected() {
        let day = "2026-11-11T00:00:00Z";
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let mut event = event_with_payload(&minimal_payload(day, occurred), false);
        event.payload_format = 99;
        assert!(matches!(
            map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new()),
            Err(MappingError::UnsupportedPayloadFormat(99))
        ));
    }

    /// Same logical event, JSON maps written with opposite key order → identical
    /// RowBinary bytes and identical Map column values (g(j) determinism).
    #[test]
    fn map_columns_are_byte_deterministic_across_json_key_order() {
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let common = format!(
            r#""name":"pageview","occurred_at":{occurred},"project_tz":"UTC","day_start":"2026-11-11T00:00:00Z","config_version":4,"device_type":"desktop","removed_keys":["zeta","alpha"]"#
        );
        // Opposite key order inside every Map; payload object key order also flipped.
        let first = format!(
            r#"{{{common},"properties":{{"zulu":"z","alpha":1,"mid":true}},"redacted_rules":{{"rule_z":2,"rule_a":1}},"redacted_keys":{{"zulu":3,"alpha":4}}}}"#
        );
        let second = format!(
            r#"{{"redacted_keys":{{"alpha":4,"zulu":3}},"redacted_rules":{{"rule_a":1,"rule_z":2}},"properties":{{"mid":true,"alpha":1,"zulu":"z"}},{common}}}"#
        );
        let left = map_journal_event(
            &event_with_payload(first.as_bytes(), false),
            CURRENT_MAPPING_V,
            &BTreeSet::new(),
        )
        .unwrap()
        .row;
        let right = map_journal_event(
            &event_with_payload(second.as_bytes(), false),
            CURRENT_MAPPING_V,
            &BTreeSet::new(),
        )
        .unwrap()
        .row;

        assert_eq!(left.properties, right.properties);
        assert_eq!(left.redacted_rules, right.redacted_rules);
        assert_eq!(left.redacted_keys, right.redacted_keys);
        assert_eq!(
            left.properties.keys().cloned().collect::<Vec<_>>(),
            vec!["alpha".to_owned(), "mid".to_owned(), "zulu".to_owned()]
        );
        assert_eq!(
            crate::rowbinary::encode(&left).expect("rowbinary"),
            crate::rowbinary::encode(&right).expect("rowbinary")
        );
    }

    #[test]
    fn mapping_edge_cases_empty_unicode_null_visitor_and_length_limits() {
        // privacy.md: url ≤ 2048 UTF-8; property string ≤ 256 UTF-8; visitor_id may be null.
        let path = "a".repeat(2048);
        let prop_value = "b".repeat(256);
        // Non-BMP (U+1F600 😀, U+1D11E 𝄞) in keys and values; empty properties sibling case below.
        let occurred = Utc
            .with_ymd_and_hms(2026, 11, 11, 11, 55, 0)
            .unwrap()
            .timestamp_millis();
        let unicode_payload = serde_json::to_vec(&json!({
            "name": "pageview",
            "occurred_at": occurred,
            "project_tz": "UTC",
            "day_start": "2026-11-11T00:00:00Z",
            "config_version": 4,
            "visitor_id": null,
            "url": { "host": "example.test", "path": path },
            "device_type": "desktop",
            "properties": {
                "ascii_key": prop_value,
                "ключ": "значение",
                "emoji_😀": "note_𝄞_end"
            },
            "redacted_rules": { "правило_😀": 1 },
            "redacted_keys": { "ключ": 2 },
            "removed_keys": ["ключ"]
        }))
        .expect("fixture");
        let mapped = map_journal_event(
            &event_with_payload(&unicode_payload, false),
            CURRENT_MAPPING_V,
            &BTreeSet::new(),
        )
        .unwrap()
        .row;
        assert_eq!(mapped.visitor_id, None);
        assert_eq!(mapped.path.len(), 2048);
        assert_eq!(
            mapped.properties.get("ascii_key").map(String::len),
            Some(256)
        );
        assert_eq!(
            mapped.properties.get("ключ").map(String::as_str),
            Some("значение")
        );
        assert_eq!(
            mapped.properties.get("emoji_😀").map(String::as_str),
            Some("note_𝄞_end")
        );
        assert_eq!(mapped.redacted_rules.get("правило_😀"), Some(&1));
        assert_eq!(mapped.redacted_keys.get("ключ"), Some(&2));

        let empty_props = serde_json::to_vec(&json!({
            "name": "pageview",
            "occurred_at": occurred,
            "project_tz": "UTC",
            "day_start": "2026-11-11T00:00:00Z",
            "config_version": 4,
            "device_type": "desktop",
            "properties": {},
            "redacted_rules": {},
            "redacted_keys": {},
            "removed_keys": []
        }))
        .expect("fixture");
        let empty = map_journal_event(
            &event_with_payload(&empty_props, false),
            CURRENT_MAPPING_V,
            &BTreeSet::new(),
        )
        .unwrap()
        .row;
        assert!(empty.properties.is_empty());
        assert!(empty.redacted_rules.is_empty());
        assert!(empty.redacted_keys.is_empty());
        assert_eq!(empty.visitor_id, None);
    }
}
