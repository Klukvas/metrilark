//! Registered route templates still pass the secondary text redaction.

use super::*;

#[test]
fn registered_routes_must_also_pass_secondary_redaction() {
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let (reader, publisher) = routes::registry();
        publisher
            .publish([
                "/mlk_prod_sk_canary_route",
                "/mlk_stg_dt_canary_route",
                "/mlk_prod_pk_public",
                "/p/{id}",
            ])
            .expect("publish");
        let sink = Captured::default();
        let subscriber = subscriber_with_routes(format, Some("trace"), sink.clone(), reader)
            .expect("subscriber");
        tracing::subscriber::with_default(subscriber, || {
            for route in [
                "/mlk_prod_sk_canary_route",
                "/mlk_stg_dt_canary_route",
                "/mlk_prod_pk_public",
                "/p/{id}",
            ] {
                tracing::info_span!("http_request", route)
                    .in_scope(|| tracing::info!(route, "listening"));
            }
        });
        let output = sink.text();
        let captured: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|item| item.expect("event"))
            .collect();
        assert_eq!(captured.len(), 4);
        for (event, expected) in captured.iter().zip([
            routes::UNMATCHED,
            routes::UNMATCHED,
            "/mlk_prod_pk_public",
            "/p/{id}",
        ]) {
            assert_eq!(event["route"], expected, "{output}");
            assert_eq!(event["span"]["route"], expected, "{output}");
        }
    }
}

#[test]
fn publish_drops_templates_the_scan_would_change_before_comparing_snapshots() {
    let (reader, publisher) = routes::registry();
    assert_eq!(
        publisher
            .publish(["/p/{id}", "/mlk_prod_sk_canary_template"])
            .expect("first publish"),
        1
    );
    assert_eq!(reader.resolve("/p/{id}"), "/p/{id}");
    assert_eq!(
        reader.resolve("/mlk_prod_sk_canary_template"),
        routes::UNMATCHED
    );
    // The dropped template is not part of the snapshot, so the same list or
    // the safe part alone is a harmless repeat; a new safe template is not.
    assert!(
        publisher
            .publish(["/p/{id}", "/mlk_prod_sk_canary_template"])
            .is_ok()
    );
    assert!(publisher.publish(["/p/{id}"]).is_ok());
    assert!(publisher.publish(["/p/{id}", "/q/{id}"]).is_err());
    assert_eq!(reader.resolve("/q/{id}"), routes::UNMATCHED);
}
