//! E-mail addresses: ASCII, international, UTF-8 local parts and overlaps with URLs.

use super::*;

#[test]
fn email_redaction_covers_all_ascii_atext_punctuation_and_routes() {
    let mut failures = Vec::new();
    let mut addresses = vec![
        "canary!@example.org".to_owned(),
        "пользователь@пример.рф".to_owned(),
        "canary!%40example.org".to_owned(),
    ];
    for punctuation in "!#$%&'*+-/=?^_`{|}~.".chars() {
        addresses.push(format!("canary{punctuation}part@example.org"));
    }
    assert_eq!(addresses.len(), 23);
    for address in &addresses {
        for safe in [
            redact::redact_text(address).into_owned(),
            redact::redact_diagnostic(address),
        ] {
            if safe != redact::REDACTED {
                failures.push(format!("{address} -> {safe}"));
            }
        }
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
        let mut writer = make.make_writer();
        writer.write_all(address.as_bytes()).expect("write");
        drop(writer);
        if sink.text() != redact::REDACTED {
            failures.push(format!("ModeText {address} -> {}", sink.text()));
        }
    }
    const ROUTES: [&str; 4] = [
        "/canary!@example.org",
        "/canary#part@example.org",
        "/canary/part@example.org",
        "/mlk_prod_pk_public",
    ];
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let (reader, publisher) = routes::registry();
        publisher.publish(ROUTES).expect("publish");
        let sink = Captured::default();
        tracing::subscriber::with_default(
            subscriber_with_routes(format, Some("trace"), sink.clone(), reader)
                .expect("subscriber"),
            || {
                for route in ROUTES {
                    tracing::info_span!("http_request", route)
                        .in_scope(|| tracing::info!(route, "listening"));
                }
            },
        );
        let output = sink.text();
        let events: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|item| item.expect("event"))
            .collect();
        assert_eq!(events.len(), 4);
        for (index, event) in events.iter().enumerate() {
            let expected = if index < 3 {
                routes::UNMATCHED
            } else {
                ROUTES[index]
            };
            if event["route"] != expected || event["span"]["route"] != expected {
                failures.push(format!("{format:?} {event}"));
            }
        }
    }
    for ordinary in [
        "listener public retry 3",
        "mlk_prod_pk_public",
        "retry@3",
        "pkg@0.24.6",
    ] {
        assert_eq!(redact::redact_text(ordinary), ordinary);
    }
    let dsn = redact::redact_text("postgres://canary_user:canary_pw@203.0.113.9:5432/app");
    assert!(
        dsn.starts_with("postgres://[redacted]@")
            && !dsn.contains("canary_")
            && !dsn.contains("203.0.113.9"),
        "{dsn}"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn email_overlaps_cannot_disable_query_or_fragment_tail_redaction() {
    let cases = [
        "/report?email=alice@example.org&token=opaque_tail",
        "/recover#alice@example.org&opaque_tail",
        "https://example.org?email=alice@example.net&token=opaque_tail",
        "https://example.org#alice@example.net&opaque_tail",
        "https://example.org?email=alice@example.net opaque_tail https://nested.example?email=bob@example.net opaque_tail",
        "postgres://canary_user:canary_pw@192.0.2.9?email=alice@example.org&opaque_tail",
        "Authorization: alice@example.org#opaque_tail 2001:db8::1..2001:db8::2",
        "dt=alice@example.org#opaque_tail 2001:db8::1..2001:db8::2",
        "Cookie: __Host-mlk_session=alice@example.org#opaque_tail 2001:db8::1..2001:db8::2",
        "https://app.example/report?email=alice%40example.org&token=opaque_tail",
        "postgres://canary_user:canary_pw@192.0.2.9/path?email=alice@example.org&token=opaque_tail",
        "/report?email=alice@example.org&token=opaque_tail\\nnext=opaque_tail",
    ];
    let mut failures = Vec::new();
    for text in cases {
        for safe in text_outputs(text) {
            if [
                "alice",
                "bob@example.net",
                "example.org",
                "opaque_tail",
                "canary_user",
                "canary_pw",
                "192.0.2.9",
                "2001:db8::1",
                "2001:db8::2",
            ]
            .iter()
            .any(|needle| safe.contains(needle))
                || !safe.contains(redact::REDACTED)
            {
                failures.push(format!("{text} -> {safe}"));
            }
        }
    }
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let events = route_events(format, &[cases[0], cases[1], "/mlk_prod_pk_public"]);
        assert_eq!(events.len(), 3);
        for event in &events[..2] {
            assert_eq!(event["route"], routes::UNMATCHED);
            assert_eq!(event["span"]["route"], routes::UNMATCHED);
            assert!(!event.to_string().contains("opaque_tail"));
        }
        assert_eq!(events[2]["route"], "/mlk_prod_pk_public");
    }
    for email in [
        "canary#part@example.org",
        "alice#@example.org",
        "canary?part@example.org",
        "canary/part@example.org",
        "canary=part@example.org",
    ] {
        for safe in text_outputs(email) {
            assert_eq!(safe, redact::REDACTED, "standalone {email}");
        }
    }
    let dsn = redact::redact_text("postgres://canary_user:canary_pw@192.0.2.9:5432/app");
    assert_eq!(dsn, "postgres://[redacted]@[redacted]:5432/app");
    for (dsn, expected) in [
        (
            "https://user%40example.org:pw@service.example/path",
            "https://[redacted]@service.example/path",
        ),
        (
            "https://user@part:pw@service.example/path",
            "https://[redacted]@service.example/path",
        ),
        (
            "postgres://user%40example.org:pw@192.0.2.9:5432/app",
            "postgres://[redacted]@[redacted]:5432/app",
        ),
    ] {
        for safe in text_outputs(dsn) {
            assert_eq!(safe, expected);
        }
    }
    for (text, expected) in [
        ("/path?", "/path?[redacted]"),
        ("#", "#[redacted]"),
        ("Cookie: ", "Cookie: [redacted]"),
    ] {
        for safe in text_outputs(text) {
            assert_eq!(safe, expected);
        }
        assert!(
            matches!(redact::redact_text(expected), std::borrow::Cow::Borrowed(_)),
            "idempotent marker {expected}"
        );
    }
    for plain in [
        "std::f64::consts",
        "pkg@0.24.6",
        "mlk_prod_pk_public",
        "mlk%5fprod%5fpk%5fpublic",
    ] {
        assert!(
            matches!(redact::redact_text(plain), std::borrow::Cow::Borrowed(_)),
            "unchanged {plain}"
        );
    }

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn international_emails_are_replaced_as_whole_addresses() {
    let addresses = [
        "alice@例子。中国",
        "alice%40例子。中国",
        "alice@例子．中国",
        "alice%40例子｡中国",
        "Jose\u{301}@example.org",
        "alice@example.xn--p1ai",
        "alice%40example.xn--p1ai",
        "alice@xn--e1afmkfd.xn--p1ai",
    ];
    let mut failures = Vec::new();
    for address in addresses {
        for safe in text_outputs(address) {
            if safe != redact::REDACTED {
                failures.push(format!("{address} -> {safe}"));
            }
        }
    }
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let events = route_events(
            format,
            &[
                "/alice@例子。中国",
                "/alice%40例子｡中国",
                "/Jose\u{301}@example.org",
                "/alice@example.xn--p1ai",
                "/mlk_prod_pk_public",
            ],
        );
        assert_eq!(events.len(), 5);
        for event in &events[..4] {
            if event["route"] != routes::UNMATCHED || event["span"]["route"] != routes::UNMATCHED {
                failures.push(format!("{format:?} {event}"));
            }
        }
        assert_eq!(events[4]["route"], "/mlk_prod_pk_public");
    }
    for ordinary in [
        "Jose\u{301}",
        "retry@3",
        "pkg@0.24.6",
        "mlk_prod_pk_public",
        "listener public retry 3",
    ] {
        assert_eq!(redact::redact_text(ordinary), ordinary);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn utf8_email_local_parts_include_non_ascii_symbols() {
    let mut failures = Vec::new();
    for address in ["💌@example.test", "💌%40example.test", "a💌b@example.test"] {
        for safe in text_outputs(address) {
            if safe != redact::REDACTED {
                failures.push(format!("{address} -> {safe}"));
            }
        }
    }
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let events = route_events(
            format,
            &[
                "/💌@example.test",
                "/💌%40example.test",
                "/a💌b@example.test",
                "/mlk_prod_pk_public",
            ],
        );
        assert_eq!(events.len(), 4);
        for event in &events[..3] {
            if event["route"] != routes::UNMATCHED || event["span"]["route"] != routes::UNMATCHED {
                failures.push(format!("{format:?} {event}"));
            }
        }
        assert_eq!(events[3]["route"], "/mlk_prod_pk_public");
    }
    for ordinary in ["💌 notification", "mlk_prod_pk_public", "pkg@0.24.6"] {
        assert!(matches!(
            redact::redact_text(ordinary),
            std::borrow::Cow::Borrowed(_)
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
