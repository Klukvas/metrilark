use metrilark_ingestion::ua::{DeviceType, ParsedUa, UaParser};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Corpus {
    test_cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    user_agent_string: String,
    family: String,
    major: Option<String>,
}

fn load_corpora() -> (Corpus, Corpus) {
    let browser =
        serde_saphyr::from_str(include_str!("../../../vendor/uap-core/tests/test_ua.yaml"))
            .expect("pinned upstream browser corpus");
    let os = serde_saphyr::from_str(include_str!("../../../vendor/uap-core/tests/test_os.yaml"))
        .expect("pinned upstream OS corpus");
    (browser, os)
}

fn expected_family(family: &str) -> Option<&str> {
    (family != "Other").then_some(family)
}

fn assert_upstream_fields(parsed: &ParsedUa, browser: &Case, os: &Case) {
    assert_eq!(
        parsed.browser_family.as_deref(),
        expected_family(&browser.family)
    );
    assert_eq!(parsed.browser_major, browser.major);
    assert_eq!(parsed.os_family.as_deref(), expected_family(&os.family));
    assert_eq!(parsed.os_major, os.major);
}

fn representative_cases() -> [(&'static str, &'static str, DeviceType); 11] {
    [
        ("Chrome", "Google Web Preview", DeviceType::Bot),
        ("Firefox", "Ubuntu", DeviceType::Desktop),
        ("Safari", "Version/5", DeviceType::Desktop),
        ("Mobile Safari", "iPad", DeviceType::Tablet),
        ("Mobile Safari", "iPod", DeviceType::Mobile),
        ("Chrome Mobile", "Android", DeviceType::Mobile),
        ("Android", "Android 3.0", DeviceType::Tablet),
        ("Android", "Mobile", DeviceType::Mobile),
        ("Googlebot", "Googlebot", DeviceType::Bot),
        ("Other", "SomethingWeNeverKnewExisted", DeviceType::Unknown),
        ("Apple Watch App", "Watch3,4", DeviceType::Unknown),
    ]
}

#[test]
fn official_uap_core_corpus_snapshots_all_retained_fields() {
    let (browsers, systems) = load_corpora();
    let parser = UaParser::new().expect("pinned parser rules compile");
    let mut outputs = BTreeMap::new();
    for (family, marker, device_type) in representative_cases() {
        let (browser, os) = browsers
            .test_cases
            .iter()
            .filter(|case| case.family == family && case.user_agent_string.contains(marker))
            .find_map(|browser| {
                systems
                    .test_cases
                    .iter()
                    .find(|os| os.user_agent_string == browser.user_agent_string)
                    .map(|os| (browser, os))
            })
            .expect("representative UA exists in both pinned upstream corpora");
        let parsed = parser.parse(Some(&browser.user_agent_string));
        assert_upstream_fields(&parsed, browser, os);
        assert_eq!(parsed.device_type, device_type, "{family}/{marker}");
        assert!(
            outputs
                .insert(format!("{family}/{marker}"), parsed)
                .is_none()
        );
    }
    assert_eq!(outputs.len(), 11);
    insta::assert_json_snapshot!(outputs);
}

#[test]
fn cubot_phone_is_mobile_and_search_robots_are_bots() {
    let parser = UaParser::new().expect("pinned parser rules compile");
    let phone = "Mozilla/5.0 (Linux; U; Android 4.2.1; en-gb; CUBOT ONE Build/JOP40D) AppleWebKit/534.30 (KHTML, like Gecko) Version/4.0 Mobile Safari/534.30";
    assert_eq!(parser.parse(Some(phone)).device_type, DeviceType::Mobile);
    for robot in [
        "Googlebot",
        "Bingbot",
        "YandexBot",
        "NewRelicPinger/1.0 (1025794)",
        "Rackspace Monitoring/1.1 (https://monitoring.api.rackspacecloud.com)",
    ] {
        assert_eq!(parser.parse(Some(robot)).device_type, DeviceType::Bot);
    }
}
