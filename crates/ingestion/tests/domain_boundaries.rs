use metrilark_ingestion::{SourceClass, privacy::*, validation::Event};
use serde_json::json;

fn stage_for(host: &str) -> StageOne {
    let event: Event = serde_json::from_value(json!({
        "schema_version": 1,
        "event_id": "0123456789abcdef",
        "name": "pageview",
        "occurred_at": "2026-11-11T10:00:00Z",
        "url": format!("https://{host}/"),
        "referrer": format!("https://{host}/")
    }))
    .expect("valid event");
    stage_one(&event).expect("valid URL")
}

fn stored_settings() -> ProjectSettings {
    // Saving raw www.www.example.com removes exactly one www label.
    assert_eq!(
        normalize_hostname("www.www.example.com").as_deref(),
        Some("www.example.com")
    );
    ProjectSettings {
        production: true,
        hostname_filter: true,
        project_domains: vec!["www.example.com".into()],
        ..Default::default()
    }
}

#[test]
fn hostname_filter_preserves_saved_domain_boundary_for_url_and_origin() {
    let settings = stored_settings();
    for (host, allowed) in [
        ("example.com", false),
        ("evil.example.com", false),
        ("www.www.example.com", true),
        ("a.www.example.com", true),
    ] {
        let stage1 = stage_for(host);
        assert_eq!(
            check_project(
                "pageview",
                &stage1,
                None,
                SourceClass::PublicBrowser,
                &settings
            )
            .is_ok(),
            allowed,
            "URL host {host}"
        );
        assert_eq!(
            check_project(
                "pageview",
                &stage_for("www.www.example.com"),
                Some(&format!("https://{host}:443/")),
                SourceClass::PublicBrowser,
                &settings
            )
            .is_ok(),
            allowed,
            "Origin host {host}"
        );
    }
}

#[test]
fn internal_referrer_uses_stage_one_canonical_host_once() {
    let settings = stored_settings();
    for (raw_host, canonical, internal) in [
        ("example.com", "example.com", false),
        ("evil.example.com", "evil.example.com", false),
        ("www.www.example.com", "www.example.com", true),
        ("a.www.example.com", "a.www.example.com", true),
    ] {
        let stage1 = stage_for(raw_host);
        assert_eq!(stage1.referrer_host.as_deref(), Some(canonical));
        assert_eq!(
            stage_two(&stage1, &settings).referrer_host.as_deref(),
            (!internal).then_some(canonical),
            "referrer {raw_host}"
        );
        assert_eq!(
            within_domains(canonical, &settings.project_domains),
            internal
        );
    }
}
