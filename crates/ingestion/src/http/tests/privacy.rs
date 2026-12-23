use super::{super::*, support::*};
use crate::{SourceClass, journal::*, record::BillClass};
use axum::extract::ConnectInfo;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};

fn browser_scope() -> Resolved {
    let scope = resolved(SourceClass::PublicBrowser);
    let context = IngestContext {
        salts: vec![VisitorSalt {
            timezone: chrono_tz::UTC,
            analytic_date: now().date_naive(),
            usage: scope.context.coverage.clone(),
            bytes: vec![7; 32].into(),
        }],
        ..(*scope.context).clone()
    };
    Resolved {
        context: Arc::new(context),
        ..scope
    }
}
#[tokio::test]
async fn forwarded_ip_and_bounded_ua_enrich_but_raw_pii_never_survives() {
    let h = Harness::with(browser_scope());
    let router = ingest_router_with_config(
        h.writer.clone(),
        h.control.clone(),
        ring(),
        HttpConfig {
            trusted_proxies: vec!["127.0.0.1".parse().expect("proxy")],
            ..HttpConfig::default()
        },
    )
    .expect("router");
    let mut payload = event();
    payload["url"] = json!(
        "https://user:pass@example.com/u/private@example.net?gclid=secret-marker&utm_source=private@example.net#secret-marker"
    );
    payload["properties"] = json!({"email":"private@example.net","contact":"private@example.net","address":"203.0.113.7","other":"+12025550123","secret_token":"mlk_prod_sk_secret-marker","plan":"pro"});
    let mut req = request(SourceClass::PublicBrowser, payload.to_string());
    req.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:3000".parse::<SocketAddr>().expect("peer"),
    ));
    req.headers_mut().insert(
        "x-forwarded-for",
        "192.0.2.99, 203.0.113.7, 127.0.0.1".parse().expect("xff"),
    );
    req.headers_mut().insert(
        "user-agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_6) AppleWebKit/605.1.15 private-ua-marker"
            .parse()
            .expect("ua"),
    );
    let (status, _, response) = call(&router, req).await;
    assert_eq!(status, 202);
    let record = h.writer.journal.snapshot().records[0].clone();
    let stored: Value = serde_json::from_slice(&record.payload).expect("payload");
    assert!(!stored["visitor_id"].is_null());
    assert_eq!(stored["device_type"], "desktop");
    assert_eq!(record.bill_class, BillClass::Billable);
    assert_no_markers(&h.writer.inputs.lock().expect("input")[0], record, response);
}
fn assert_no_markers(input: &WriteInput, record: crate::record::JournalRecord, response: Value) {
    let debug = format!("{:?} {:?} {:?}", input, record, response);
    let serialized = String::from_utf8(record.payload).expect("utf8");
    for marker in [
        "private@example.net",
        "203.0.113.7",
        "+12025550123",
        "mlk_prod_sk_secret-marker",
        "private-ua-marker",
        "secret-marker",
    ] {
        assert!(!debug.contains(marker), "Debug marker {marker}");
        assert!(!serialized.contains(marker), "payload marker {marker}");
        assert!(!response.to_string().contains(marker));
    }
}
#[tokio::test]
async fn browser_business_key_rules_are_all_returned_without_values() {
    let h = Harness::new(SourceClass::PublicBrowser);
    let mut payload = event();
    payload["business_key"] = json!("private@example.net");
    let (status, _, body) = h.send(payload).await;
    assert_eq!(status, 400);
    assert_eq!(
        body["details"]["fields"],
        json!([{"path":"/business_key","code":"browser_source"},{"path":"/business_key","code":"charset"}])
    );
    assert!(!body.to_string().contains("private@example.net"));
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn hostname_and_name_refusals_keep_original_positions_and_no_writes() {
    let scope = browser_scope();
    let settings = crate::privacy::ProjectSettings {
        production: true,
        hostname_filter: true,
        project_domains: vec!["example.com".into()],
        blocked_event_names: vec!["blocked".into()],
        ..Default::default()
    };
    let scope = Resolved {
        context: Arc::new(IngestContext {
            settings,
            ..(*scope.context).clone()
        }),
        ..scope
    };
    let h = Harness::with(scope);
    let mut foreign = event();
    foreign["url"] = json!("https://foreign.example/path");
    let mut blocked = event();
    blocked["name"] = json!("blocked");
    let (status, _, body) = h.send(json!({"events":[foreign,blocked]})).await;
    assert_eq!(status, 202);
    assert_eq!(body["results"][0]["code"], "hostname_not_allowed");
    assert_eq!(body["results"][1]["code"], "event_name_blocked");
    assert_eq!(h.writer.calls(), 0);
}

#[tokio::test]
async fn origin_null_and_missing_are_absent_and_backend_ignores_origin() {
    let scope = browser_scope();
    let settings = crate::privacy::ProjectSettings {
        production: true,
        hostname_filter: true,
        project_domains: vec!["example.com".into()],
        ..Default::default()
    };
    let scope = Resolved {
        context: Arc::new(IngestContext {
            settings,
            ..(*scope.context).clone()
        }),
        ..scope
    };
    let h = Harness::with(scope);
    for origin in [None, Some("null"), Some("https://foreign.example")] {
        let mut req = request(SourceClass::PublicBrowser, event().to_string());
        if let Some(origin) = origin {
            req.headers_mut()
                .insert("origin", origin.parse().expect("header"));
        }
        assert_eq!(
            call(&h.router, req).await.0,
            if origin == Some("https://foreign.example") {
                400
            } else {
                202
            }
        );
    }
    let trusted = Harness::new(SourceClass::TrustedServer);
    let mut req = request(SourceClass::TrustedServer, event().to_string());
    req.headers_mut()
        .insert("origin", "https://foreign.example".parse().expect("header"));
    assert_eq!(call(&trusted.router, req).await.0, 202);
}
#[tokio::test]
async fn parsed_browser_bot_is_not_billable() {
    let h = Harness::with(browser_scope());
    let mut req = request(SourceClass::PublicBrowser, event().to_string());
    req.headers_mut().insert(
        "user-agent",
        "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
            .parse()
            .expect("ua"),
    );
    assert_eq!(call(&h.router, req).await.0, 202);
    assert_eq!(
        h.writer.journal.snapshot().records[0].bill_class,
        BillClass::Bot
    );
}
#[tokio::test]
async fn untrusted_peer_cannot_spoof_forwarded_address() {
    let h = Harness::with(browser_scope());
    let mut req = request(SourceClass::PublicBrowser, event().to_string());
    req.extensions_mut().insert(ConnectInfo(
        "198.51.100.7:3000".parse::<SocketAddr>().expect("peer"),
    ));
    req.headers_mut()
        .insert("x-forwarded-for", "203.0.113.99".parse().expect("xff"));
    assert_eq!(call(&h.router, req).await.0, 202);
    let payload: Value =
        serde_json::from_slice(&h.writer.journal.snapshot().records[0].payload).expect("payload");
    let visitor = crate::visitor::visitor_id(
        &vec![7; 32].into(),
        h.resolved.tenant.project_id,
        h.resolved.tenant.environment_id,
        Some("198.51.100.7".parse().expect("ip")),
        None,
        SourceClass::PublicBrowser,
    )
    .expect("visitor");
    assert_eq!(payload["visitor_id"], json!(visitor));
}
