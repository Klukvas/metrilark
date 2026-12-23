use metrilark_ingestion::{
    SourceClass::*, fingerprint::*, ids::*, privacy::*, time::*, ua::*, validation::*, visitor::*,
};
use serde_json::json;
fn valid_event() -> serde_json::Value {
    json!({"schema_version":1,"event_id":"0123456789abcdef","name":"pageview","occurred_at":"2026-11-11T10:00:00Z"})
}
#[test]
fn strict_time_parsing_and_utc_rollover() {
    for invalid in [
        "2026-02-30T00:00:00Z",
        "2026-11-11T10:00:00-00:00",
        "2026-11-11T10:00:60Z",
        "2026-11-11t10:00:00z",
        "2019-12-31T00:00:00Z",
        "2026-11-11T10:00:00.0000000000Z",
    ] {
        assert!(parse_occurred_at(invalid).is_err(), "{invalid}");
    }
    assert_eq!(
        parse_occurred_at("2026-11-11T10:00:00.123999999Z")
            .expect("valid fixture value")
            .timestamp_subsec_millis(),
        123
    );
    assert_eq!(
        parse_occurred_at("2020-01-01T00:00:00+01:00")
            .expect("valid fixture value")
            .to_rfc3339(),
        "2019-12-31T23:00:00+00:00"
    );
    assert_eq!(
        parse_occurred_at("9999-12-31T23:59:59-01:00")
            .expect("valid fixture value")
            .to_rfc3339(),
        "+10000-01-01T00:59:59+00:00"
    );
}
#[test]
fn source_time_window_boundaries() {
    let received = parse_occurred_at("2026-11-11T10:00:00Z").expect("valid fixture value");
    use chrono::Duration;
    assert!(
        !check_time(received + Duration::minutes(10), received, PublicBrowser)
            .expect("valid fixture value")
            .clock_skew
    );
    assert!(
        check_time(
            received + Duration::minutes(10) + Duration::milliseconds(1),
            received,
            PublicBrowser
        )
        .expect("valid fixture value")
        .clock_skew
    );
    assert!(check_time(received + Duration::hours(24), received, PublicBrowser).is_ok());
    assert_eq!(
        check_time(
            received + Duration::hours(24) + Duration::milliseconds(1),
            received,
            PublicBrowser
        )
        .unwrap_err()
        .code,
        "invalid_occurred_at"
    );
    assert!(check_time(received + Duration::minutes(15), received, TrustedServer).is_ok());
    assert!(
        check_time(
            received + Duration::minutes(15) + Duration::milliseconds(1),
            received,
            TrustedServer
        )
        .is_err()
    );
}
#[test]
fn source_late_window_boundaries() {
    use chrono::Duration;
    let received = parse_occurred_at("2026-11-11T10:00:00Z").expect("valid fixture value");
    for (source, hours) in [(PublicBrowser, 24), (TrustedServer, 72)] {
        assert!(
            !check_time(received - Duration::minutes(10), received, source)
                .expect("valid fixture value")
                .late
        );
        assert!(
            check_time(
                received - Duration::minutes(10) - Duration::milliseconds(1),
                received,
                source
            )
            .expect("valid fixture value")
            .late
        );
        assert!(check_time(received - Duration::hours(hours), received, source).is_ok());
        assert_eq!(
            check_time(
                received - Duration::hours(hours) - Duration::milliseconds(1),
                received,
                source
            )
            .unwrap_err()
            .code,
            "event_too_old"
        );
    }
}
#[test]
fn analytic_day_uses_received_at_and_floor() {
    let received = parse_occurred_at("2026-11-11T23:30:00Z").expect("valid fixture value");
    let zone = project_timezone("Europe/Kyiv").expect("valid fixture value");
    assert_eq!(
        analytic_date(received, zone, None).to_string(),
        "2026-11-12"
    );
    let floor = "2026-11-13".parse().expect("valid fixture value");
    assert_eq!(analytic_date(received, zone, Some(floor)), floor);
    let date = "2026-11-11".parse().expect("valid fixture value");
    assert_eq!(
        local_day_start(date, zone)
            .expect("valid fixture value")
            .with_timezone(&zone)
            .date_naive(),
        date
    );
}
#[test]
fn raw_limits_preserve_per_event_failures() {
    let validator = EventValidator::new().expect("valid fixture value");
    assert_eq!(
        split_body(&vec![b' '; BODY_LIMIT + 1])
            .unwrap_err()
            .http_status,
        413
    );
    let event = valid_event().to_string();
    let batch = format!(
        "{{\"events\":[{event},{}]}}",
        " ".repeat(EVENT_LIMIT + 1) + &event
    );
    // Whitespace before the value is not part of the raw JSON value.
    let split = split_body(batch.as_bytes()).expect("valid fixture value");
    assert_eq!(split.events[1].get(), event);
    let batch = json!({"events":vec![valid_event();101]}).to_string();
    assert_eq!(split_body(batch.as_bytes()).unwrap_err().http_status, 413);
    for body in [
        "{\"events\":[]}",
        "{\"batch_id\":null,\"events\":[{}]}",
        "{\"events\":[{}],\"events\":[{}]}",
    ] {
        assert!(split_body(body.as_bytes()).is_err());
    }
    let bad = "{\"schema_version\":1,\"schema_version\":1}";
    let body = format!("{{\"events\":[{event},{bad}]}}");
    let split = split_body(body.as_bytes()).expect("valid fixture value");
    assert!(
        validator
            .validate(split.events[0].get(), PublicBrowser)
            .is_ok()
    );
    assert!(
        validator
            .validate(split.events[1].get(), PublicBrowser)
            .is_err()
    );
    assert!(unique_json("{\"a\":[{\"b\":1,\"b\":2}]}").is_err());
}
#[test]
fn keyring_rotation_checks_every_live_kid() {
    let ring = Keyring::new(
        2,
        vec![
            Key {
                kid: 1,
                bytes: vec![1; 32].into(),
            },
            Key {
                kid: 2,
                bytes: vec![2; 32].into(),
            },
        ],
    )
    .expect("valid fixture value");
    let object = business_object(uuid::Uuid::nil(), "purchase", "order-1");
    let candidates = ring
        .business_candidates(&object)
        .expect("valid fixture value");
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].1,
        ring.tag_for(1, &object).expect("valid fixture value")
    );
    assert_ne!(candidates[0].1, candidates[1].1);
    assert_eq!(
        ring.current_tag(&object).expect("valid fixture value"),
        candidates[1]
    );
    assert!(ring.tag_for(3, &object).is_err());
    assert!(
        Keyring::new(
            2,
            vec![Key {
                kid: 1,
                bytes: vec![1; 32].into()
            }]
        )
        .is_err()
    );
}
#[test]
fn stage_two_and_debug_do_not_affect_stage_one() {
    let validator = EventValidator::new().expect("valid fixture value");
    let mut raw = valid_event();
    raw["business_key"] = json!("UNIQUE_BK_CANARY");
    raw["url"] = json!("https://example.com/users/jane");
    raw["referrer"] = json!("https://example.com/");
    raw["properties"] = json!({"plan":"pro","tier":2});
    let event = validator
        .validate(&raw.to_string(), TrustedServer)
        .expect("valid fixture value");
    let stage1 = stage_one(&event).expect("valid fixture value");
    assert!(!format!("{stage1:?}{event:?}").contains("UNIQUE_BK_CANARY"));
    let settings = ProjectSettings {
        project_domains: vec!["example.com".into()],
        path_templates: vec!["/users/:id".into()],
        property_denylist: vec!["tier".into()],
        property_allowlist: Some(vec!["plan".into()]),
        ..ProjectSettings::default()
    };
    let cleaned = stage_two(&stage1, &settings);
    assert_eq!(cleaned.url.expect("valid fixture value").path, "/users/:id");
    assert!(cleaned.referrer_host.is_none());
    assert_eq!(
        cleaned.properties,
        json!({"plan":"pro"})
            .as_object()
            .expect("valid fixture value")
            .clone()
    );
    assert_eq!(stage1.url.expect("valid fixture value").path, "/users/jane");
}
#[test]
fn ua_parser_classifies_and_truncates() {
    let parser = UaParser::new().expect("valid fixture value");
    for (raw, want) in [
        (
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            DeviceType::Bot,
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36",
            DeviceType::Desktop,
        ),
        (
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Mobile/15E148 Safari/604.1",
            DeviceType::Mobile,
        ),
        (
            "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) Version/18.0 Safari/604.1",
            DeviceType::Tablet,
        ),
        ("", DeviceType::Unknown),
    ] {
        assert_eq!(parser.parse(Some(raw)).device_type, want);
    }
    let input = "€".repeat(200);
    assert_eq!(truncate_utf8(&input, 512).len(), 510);
    assert_eq!(
        parser.parse(Some(&input)),
        parser.parse(Some(truncate_utf8(&input, 512)))
    );
}
#[test]
fn visitor_without_ip_or_for_server_is_null() {
    assert_eq!(
        visitor_id(
            &vec![0; 32].into(),
            uuid::Uuid::nil(),
            uuid::Uuid::nil(),
            None,
            None,
            PublicBrowser
        )
        .expect("valid fixture value"),
        None
    );
    assert_eq!(
        visitor_id(
            &vec![0; 32].into(),
            uuid::Uuid::nil(),
            uuid::Uuid::nil(),
            Some("127.0.0.1".parse().expect("valid fixture value")),
            None,
            TrustedServer
        )
        .expect("valid fixture value"),
        None
    );
}
#[test]
fn credentials_check_channel_before_format() {
    assert_eq!(
        check_channel(Channel::Pid, "mlk_prod_sk_"),
        ChannelOutcome::WrongKeyType
    );
    assert_eq!(
        check_channel(Channel::Bearer, "mlk_stg_pk_"),
        ChannelOutcome::WrongKeyType
    );
    assert!(normalize_public("mlK_prod_pk_00000000000000000000000000tsp03gg", "pk").is_err());
}
