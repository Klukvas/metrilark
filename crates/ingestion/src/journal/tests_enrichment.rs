use super::*;
use super::{fake::*, test_support::*};
use crate::{SourceClass, record::BillClass, ua::DeviceType};
use chrono::Duration;
use serde_json::{Value, json};

fn payload(writer: &FakeJournal) -> Value {
    serde_json::from_slice(&writer.snapshot().records.last().expect("record").payload)
        .expect("JSON")
}
#[tokio::test]
async fn typed_record_enrichment_and_privacy_markers() {
    let writer = journal();
    let submitted=crate::validation::Event {
        url:Some("https://user:pass@example.com/u/private@example.net?gclid=private-marker&utm_source=private@example.net#private-marker".into()),
        referrer:Some("https://google.com/private-marker?q=private-marker".into()),
        properties:serde_json::from_value(json!({"email":"private@example.net","contact":"private@example.net","plan":"pro"})).expect("properties"),
        ..event("opaque-id-private-marker",instant(),Some("business-private-marker")) };
    let input = private_request(submitted, &writer);
    assert!(!format!("{input:?}").contains("private-marker"));
    let output = writer.write(input).await.expect("accepted");
    let record = writer.snapshot().records[0].clone();
    let payload = payload(&writer);
    assert_eq!(
        payload["properties"],
        json!({"contact":"[redacted]","plan":"pro"})
    );
    assert_eq!(payload["removed_keys"], json!(["email"]));
    assert_eq!(payload["redacted_keys"], json!({"contact":1}));
    assert_eq!(payload["redacted_rules"]["pii_key"], 1);
    assert!(payload["redacted_rules"]["email"].as_u64().expect("count") >= 3);
    assert_eq!(payload["config_version"], 42);
    assert_eq!(record.record_bytes as usize, record.payload.len() + 120);
    assert_eq!(record.generation, 7);
    assert_eq!(record.bill_class, BillClass::Billable);
    assert_eq!(record.tariff_rules_version, 3);
    assert_eq!(
        (
            record.schema_version,
            record.cleaner_version,
            record.payload_format
        ),
        (1, crate::pii::CLEANER_VERSION, 1)
    );
    assert_no_private_markers(&record, &output, &writer);
}
#[tokio::test]
async fn microseconds_and_tariff_hour_boundary_follow_primary_not_host_clock() {
    let writer = journal();
    let primary = instant() + Duration::microseconds(456);
    writer.clocks.set_utc(primary);
    let boundary = instant() + Duration::hours(1);
    let ctx = IngestContext {
        tariff_versions: vec![
            TariffVersion {
                effective_from: instant() - Duration::days(1),
                version: 3,
            },
            TariffVersion {
                effective_from: boundary,
                version: 4,
            },
        ],
        ..context()
    };
    writer
        .write(input(
            &[event("before", instant(), None)],
            SourceClass::TrustedServer,
            ctx.clone(),
            writer.clocks.monotonic(),
        ))
        .await
        .expect("before");
    assert_eq!(writer.snapshot().records[0].accepted_at, primary);
    assert_eq!(writer.snapshot().records[0].tariff_rules_version, 3);
    writer.clocks.set_utc(boundary);
    writer
        .write(input(
            &[event("at", boundary, None)],
            SourceClass::TrustedServer,
            ctx,
            writer.clocks.monotonic(),
        ))
        .await
        .expect("at");
    assert_eq!(writer.snapshot().records[1].tariff_rules_version, 4);
}
#[tokio::test]
async fn cache_coverage_and_missing_salt_fail_closed() {
    let writer = journal();
    let ctx = IngestContext {
        coverage: Coverage {
            from: instant(),
            until: instant(),
        },
        ..context()
    };
    assert!(matches!(
        writer
            .write(input(
                &[event("coverage", instant(), None)],
                SourceClass::TrustedServer,
                ctx,
                writer.clocks.monotonic()
            ))
            .await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::ProjectSnapshot,
            ..
        })
    ));
    let mut input = input(
        &[event("salt", instant(), None)],
        SourceClass::PublicBrowser,
        context(),
        writer.clocks.monotonic(),
    );
    input.visitor_input =
        VisitorInput::new(Some("203.0.113.7".parse().expect("IP")), Some("UA"), ua());
    assert!(matches!(
        writer.write(input).await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::SaltStore,
            ..
        })
    ));
    assert!(writer.snapshot().records.is_empty());
}
fn browser_context() -> IngestContext {
    let ctx = context();
    let salt = VisitorSalt {
        timezone: chrono_tz::UTC,
        analytic_date: instant().date_naive(),
        usage: ctx.coverage.clone(),
        bytes: vec![7; 32].into(),
    };
    IngestContext {
        salts: vec![salt],
        ..ctx
    }
}
#[tokio::test]
async fn visitor_uses_one_snapshot_and_source_null_rules() {
    let writer = journal();
    let mut browser = input(
        &[event("browser", instant(), None)],
        SourceClass::PublicBrowser,
        browser_context(),
        writer.clocks.monotonic(),
    );
    browser.visitor_input =
        VisitorInput::new(Some("203.0.113.7".parse().expect("IP")), Some(" UA "), ua());
    writer.write(browser).await.expect("visitor");
    let expected = crate::visitor::visitor_id(
        &vec![7; 32].into(),
        tenant(SourceClass::PublicBrowser).project_id,
        tenant(SourceClass::PublicBrowser).environment_id,
        Some("203.0.113.7".parse().expect("IP")),
        Some("UA"),
        SourceClass::PublicBrowser,
    )
    .expect("visitor");
    assert_eq!(payload(&writer)["visitor_id"], json!(expected));
    writer
        .write(request(&[event("server", instant(), None)], &writer))
        .await
        .expect("server");
    assert!(payload(&writer)["visitor_id"].is_null());
}
/// ADR-0011: the record of an engagement signal has no visitor and nothing of
/// the User-Agent, so `pageview_id` cannot join two daily identifiers. The day
/// salt is not even asked for.
#[tokio::test]
async fn an_engagement_signal_is_written_without_a_visitor() {
    let writer = journal();
    let signal = crate::validation::Event {
        name: "engagement".into(),
        pageview_id: Some("pageview-of-yesterday".into()),
        engaged_ms: Some(1_500),
        ..event("signal", instant(), None)
    };
    for (id, context) in [("signal", browser_context()), ("no-salt", context())] {
        let mut request = input(
            &[crate::validation::Event {
                event_id: id.into(),
                ..signal.clone()
            }],
            SourceClass::PublicBrowser,
            context,
            writer.clocks.monotonic(),
        );
        let agent = "Mozilla/5.0 (compatible; Googlebot/2.1)";
        request.visitor_input = VisitorInput::new(
            Some("203.0.113.7".parse().expect("IP")),
            Some(agent),
            crate::ua::UaParser::new()
                .expect("UA parser")
                .parse(Some(agent)),
        );
        writer.write(request).await.expect("signal");
        let payload = payload(&writer);
        assert_eq!(payload["pageview_id"], "pageview-of-yesterday");
        for field in [
            "visitor_id",
            "browser_family",
            "browser_major",
            "os_family",
            "os_major",
        ] {
            assert!(payload[field].is_null(), "{field}");
        }
        assert_eq!(payload["device_type"], "unknown");
    }
    assert_eq!(writer.snapshot().records.len(), 2);
}
#[tokio::test]
async fn bot_class_and_staging_are_typed_separately() {
    let writer = journal();
    let mut input = input(
        &[event("bot", instant(), None)],
        SourceClass::PublicBrowser,
        context(),
        writer.clocks.monotonic(),
    );
    let tenant = AuthorizedTenant {
        env_kind: EnvKind::Staging,
        ..input.tenant.clone()
    };
    let candidate = Candidate::prepare(
        0,
        &event("bot", instant(), None),
        &tenant,
        &input.context,
        &ring(1),
        None,
    );
    input = WriteInput {
        tenant,
        candidates: vec![candidate],
        ..input
    };
    input.visitor_input = VisitorInput::new(
        None,
        None,
        crate::ua::ParsedUa {
            device_type: DeviceType::Bot,
            ..ua()
        },
    );
    writer.write(input).await.expect("bot");
    assert_eq!(writer.snapshot().records[0].bill_class, BillClass::Bot);
    assert_eq!(writer.snapshot().records[0].env_kind, EnvKind::Staging);
}
#[tokio::test]
async fn timezone_floor_survives_second_switch_and_rejects_uncovered_past() {
    let writer = journal();
    let switch = "2026-11-11T10:00:00Z".parse().expect("switch");
    let floor = "2026-11-12".parse().expect("date");
    let ctx = first_switch_context(switch);
    writer
        .write(input(
            &[event("first-switch", instant(), None)],
            SourceClass::TrustedServer,
            ctx,
            writer.clocks.monotonic(),
        ))
        .await
        .expect("switch");
    assert_eq!(writer.snapshot().records[0].analytic_date, floor);
    assert_eq!(payload(&writer)["day_start"], "2026-11-11T10:00:00Z");
    assert_eq!(payload(&writer)["project_tz"], "Pacific/Pago_Pago");
    let second = "2026-11-11T11:00:00Z".parse().expect("second");
    let state = second_switch_state(switch, second, floor);
    writer.clocks.set_utc(second);
    let ctx = IngestContext {
        timezone: state,
        ..context()
    };
    writer
        .write(input(
            &[event("second-switch", second, None)],
            SourceClass::TrustedServer,
            ctx.clone(),
            writer.clocks.monotonic(),
        ))
        .await
        .expect("second");
    assert_eq!(writer.snapshot().records[1].analytic_date, floor);
    assert_eq!(payload(&writer)["day_start"], "2026-11-11T10:00:00Z");
    assert_eq!(payload(&writer)["project_tz"], "UTC");
    writer.clocks.set_utc(switch - Duration::milliseconds(1));
    assert!(
        writer
            .write(input(
                &[event("old", switch, None)],
                SourceClass::TrustedServer,
                ctx,
                writer.clocks.monotonic()
            ))
            .await
            .is_err()
    );
}

fn first_switch_context(switch: chrono::DateTime<chrono::Utc>) -> IngestContext {
    let state = TimezoneState {
        timezone: chrono_tz::Pacific::Kiritimati,
        floor_date: None,
        floor_day_start: None,
        effective_at: None,
        pending: Some(TimezoneSwitch {
            timezone: chrono_tz::Pacific::Pago_Pago,
            effective_at: switch,
        }),
    };
    IngestContext {
        timezone: state,
        ..context()
    }
}
fn second_switch_state(
    switch: chrono::DateTime<chrono::Utc>,
    second: chrono::DateTime<chrono::Utc>,
    floor: chrono::NaiveDate,
) -> TimezoneState {
    TimezoneState {
        timezone: chrono_tz::Pacific::Pago_Pago,
        floor_date: Some(floor),
        floor_day_start: Some(switch),
        effective_at: Some(switch),
        pending: Some(TimezoneSwitch {
            timezone: chrono_tz::UTC,
            effective_at: second,
        }),
    }
}

fn private_request(event: crate::validation::Event, writer: &FakeJournal) -> WriteInput {
    let request = request(&[event], writer);
    let raw_ua = "Mozilla/5.0 private-UA-marker";
    let parsed = crate::ua::UaParser::new()
        .expect("UA parser")
        .parse(Some(raw_ua));
    let salt = VisitorSalt {
        timezone: chrono_tz::UTC,
        analytic_date: instant().date_naive(),
        usage: context().coverage,
        bytes: b"private-salt-marker-0123456789abcd".to_vec().into(),
    };
    WriteInput {
        context: std::sync::Arc::new(IngestContext {
            salts: vec![salt],
            ..context()
        }),
        visitor_input: VisitorInput::new(
            Some("203.0.113.77".parse().expect("IP")),
            Some(raw_ua),
            parsed,
        ),
        ..request
    }
}
#[tokio::test]
async fn server_is_billable_even_when_user_agent_is_a_bot() {
    let writer = journal();
    let request = request(&[event("server-bot", instant(), None)], &writer);
    let input = WriteInput {
        visitor_input: VisitorInput::new(
            None,
            None,
            crate::ua::ParsedUa {
                device_type: DeviceType::Bot,
                ..ua()
            },
        ),
        ..request
    };
    writer.write(input).await.expect("server");
    assert_eq!(writer.snapshot().records[0].bill_class, BillClass::Billable);
}

fn assert_no_private_markers(
    record: &crate::record::JournalRecord,
    output: &WriteOutput,
    writer: &FakeJournal,
) {
    let payload = payload(writer);
    for text in [
        String::from_utf8(record.payload.clone()).expect("utf8"),
        format!("{record:?}{output:?}{:?}", writer.snapshot()),
    ] {
        for marker in [
            "private-marker",
            "private@example.net",
            "business-private-marker",
            "user:pass",
            "private-UA-marker",
            "203.0.113.77",
            "private-salt-marker-0123456789abcd",
        ] {
            assert!(!text.contains(marker), "leaked marker");
        }
    }
    for key in ["ip", "raw_ua", "salt", "fp_tag", "bk_tag", "business_key"] {
        assert!(payload.get(key).is_none());
    }
}

#[tokio::test]
async fn equal_tariff_boundaries_stamp_the_highest_version_independent_of_row_order() {
    for versions in [[1, 3], [3, 1]] {
        let writer = journal();
        let ctx = IngestContext {
            tariff_versions: versions
                .into_iter()
                .map(|version| TariffVersion {
                    effective_from: instant(),
                    version,
                })
                .collect(),
            ..context()
        };
        writer
            .write(input(
                &[event("same-tariff-boundary", instant(), None)],
                SourceClass::TrustedServer,
                ctx,
                writer.clocks.monotonic(),
            ))
            .await
            .expect("accepted");
        assert_eq!(writer.snapshot().records[0].tariff_rules_version, 3);
    }
}
