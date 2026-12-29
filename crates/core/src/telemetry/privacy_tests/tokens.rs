//! Backend key, diagnostic and read token prefixes, including percent-encoded bytes.

use super::*;

#[test]
fn each_secret_prefix_byte_may_be_percent_encoded_once_in_all_sinks() {
    let mut failures = Vec::new();
    let mut samples = Vec::new();
    for prefix in [
        "mlk_prod_sk_",
        "mlk_stg_dt_",
        "mlk_rt_",
        "MLK_PROD_SK_",
        "MLK_STG_DT_",
        "MLK_RT_",
    ] {
        samples.push(format!("/{prefix}canaryvalue_12-AB%2F%39"));
        for index in 0..prefix.len() {
            for upper_hex in [false, true] {
                let byte = prefix.as_bytes()[index];
                let encoded = if upper_hex {
                    format!("%{byte:02X}")
                } else {
                    format!("%{byte:02x}")
                };
                samples.push(format!(
                    "/{}{encoded}{}canaryvalue_12-AB%2F%39",
                    &prefix[..index],
                    &prefix[index + 1..]
                ));
            }
        }
        let full: String = prefix.bytes().map(|byte| format!("%{byte:02X}")).collect();
        samples.push(format!("/{full}canaryvalue_12-AB%2F%39"));
    }
    assert_eq!(samples.len(), 132, "nonempty byte/case matrix");
    for text in &samples {
        for safe in [
            redact::redact_text(text).into_owned(),
            redact::redact_diagnostic(text),
        ] {
            if safe != "/[redacted]" {
                failures.push(format!("{text} -> {safe}"));
            }
        }
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
        let mut writer = make.make_writer();
        writer.write_all(text.as_bytes()).expect("write");
        drop(writer);
        if sink.text() != "/[redacted]" {
            failures.push(format!("ModeText {text} -> {}", sink.text()));
        }
    }
    const ROUTES: [&str; 7] = [
        "/%6Dlk_prod_sk_canaryvalue",
        "/%6d%6c%6b%5f%70%72%6f%64%5f%73%6b%5fcanaryvalue",
        "/%4D%4C%4B%5F%53%54%47%5F%44%54%5Fcanaryvalue",
        "/mlk_prod_pk_publicvalue",
        "/%6Dlk_prod_pk_publicvalue",
        "/%6d%6c%6b%5f%70%72%6f%64%5f%70%6b%5fpublicvalue",
        "/%4D%4C%4B%5F%50%52%4F%44%5F%50%4B%5Fpublicvalue",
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
        let captured: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|item| item.expect("event"))
            .collect();
        assert_eq!(captured.len(), ROUTES.len());
        for (index, event) in captured.iter().enumerate() {
            let expected = if index < 3 {
                routes::UNMATCHED
            } else {
                ROUTES[index]
            };
            if event["route"] != expected || event["span"]["route"] != expected {
                failures.push(format!("{format:?} registered route: {event}"));
            }
        }
        for text in &ROUTES[3..] {
            assert_eq!(redact::redact_text(text), *text);
            assert_eq!(redact::redact_diagnostic(text), *text);
        }
    }
    assert_eq!(
        redact::redact_text("/%256Dlk_prod_sk_canaryvalue"),
        "/%256Dlk_prod_sk_canaryvalue",
        "no second decoding pass"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    eprintln!(
        "log-canary: percent-prefix samples=132 text-sink checks=396 registered-route events=14 public-route controls=8"
    );
}
