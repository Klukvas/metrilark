use chrono::{NaiveDate, TimeZone, Timelike};
use metrilark_ingestion::{SourceClass, fingerprint::*, privacy::*, time::*, ua::*, validation::*};
use serde_json::json;

#[test]
fn schema_numeric_const_one_accepts_equivalent_encodings() {
    let validator = EventValidator::new().expect("valid fixture value");
    for version in ["1", "1.0", "1e0"] {
        let raw = format!(
            r#"{{"schema_version":{version},"event_id":"0123456789abcdef","name":"pageview","occurred_at":"2026-11-11T10:00:00Z"}}"#
        );
        assert!(validator.schema_valid(&serde_json::from_str(&raw).expect("valid fixture value")));
        assert_eq!(
            validator
                .validate(&raw, SourceClass::PublicBrowser)
                .expect("valid fixture value")
                .schema_version,
            1
        );
    }
}

#[test]
fn local_date_midnight_gap_starts_at_first_valid_instant() {
    let date: NaiveDate = "2026-09-06".parse().expect("valid fixture value");
    let zone = chrono_tz::America::Santiago;
    assert!(
        zone.from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("valid fixture value"))
            .single()
            .is_none()
    );
    let start = local_day_start(date, zone)
        .expect("valid fixture value")
        .with_timezone(&zone);
    assert_eq!(start.date_naive(), date);
    assert_eq!(start.hour(), 1);
    assert_eq!(start.minute(), 0);
    assert_eq!(start.second(), 0);
}

#[test]
fn entirely_skipped_local_date_has_no_start() {
    assert_eq!(
        local_day_start(
            "2011-12-30".parse().expect("valid fixture value"),
            chrono_tz::Pacific::Apia
        ),
        None
    );
    assert!(
        local_day_start(
            "2011-12-29".parse().expect("valid fixture value"),
            chrono_tz::Pacific::Apia
        )
        .is_some()
    );
    assert!(
        local_day_start(
            "2011-12-31".parse().expect("valid fixture value"),
            chrono_tz::Pacific::Apia
        )
        .is_some()
    );
}

#[test]
fn custom_scheme_backslash_is_protected_before_canonical_reparse() {
    let first = clean_url(r"custom:/users\jane").expect("valid fixture value");
    assert_eq!(first.path, "/users%5Cjane");
    assert_eq!(first.canonical(), "/users%5Cjane");
    let reparsed = clean_url(&first.canonical()).expect("valid fixture value");
    assert_eq!(first, reparsed);
}

#[test]
fn user_values_and_secret_bytes_have_redacted_debug() {
    let canary = "UNIQUE_PRIVATE_CANARY";
    let url = clean_url(&format!("https://{canary}.invalid/{canary}?ref={canary}"))
        .expect("valid fixture value");
    let settings = ProjectSettings {
        project_domains: vec![canary.into()],
        ..Default::default()
    };
    let ua = ParsedUa {
        browser_family: Some(canary.into()),
        browser_major: Some(canary.into()),
        os_family: Some(canary.into()),
        os_major: Some(canary.into()),
        device_type: DeviceType::Unknown,
    };
    let key = Key {
        kid: 1,
        bytes: vec![197; 32].into(),
    };
    let ring = Keyring::new(1, vec![key.clone()]).expect("valid fixture value");
    let debug = format!("{url:?}{settings:?}{ua:?}{key:?}{ring:?}");
    assert!(!debug.contains(canary));
    assert!(!debug.contains("197"));
    assert!(debug.contains("redacted"));
}

#[test]
fn keyed_tags_reject_non_256_bit_keys() {
    assert!(tag(&vec![0; 31].into(), &json!({})).is_err());
    assert!(tag(&vec![0; 33].into(), &json!({})).is_err());
}

#[test]
fn keyring_and_visitor_reject_wrong_secret_lengths() {
    let key = Key {
        kid: 1,
        bytes: vec![0; 31].into(),
    };
    assert!(Keyring::new(1, vec![key]).is_err());
    let result = metrilark_ingestion::visitor::visitor_id(
        &vec![0; 31].into(),
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
        Some("127.0.0.1".parse().expect("test IP")),
        None,
        SourceClass::PublicBrowser,
    );
    assert!(result.is_err());
}

#[test]
fn unicode_dot_separators_in_host_follow_whatwg() {
    // WHATWG maps U+3002 to a dot; the Python reference differs until 2-23 fixes it.
    let cleaned = clean_url("https://a\u{3002}b/").expect("valid host");
    assert_eq!(cleaned.host.as_deref(), Some("a.b"));
}
