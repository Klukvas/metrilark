use metrilark_control::{
    domain::{hostname_matches, normalize},
    project::{ProjectInput, SettingsPatch},
};

#[test]
fn canonical_domains_and_nontransitional_idna() {
    for (raw, expected) in [
        ("Example.COM", "example.com"),
        ("WWW.Example.COM.", "example.com"),
        ("www.www.example.com", "www.example.com"),
        ("example.internal", "example.internal"),
        ("bücher.de", "xn--bcher-kva.de"),
        ("xn--bcher-kva.de", "xn--bcher-kva.de"),
        ("XN--BCHER-KVA.DE", "xn--bcher-kva.de"),
        ("пример.рф", "xn--e1afmkfd.xn--p1ai"),
        ("xn--e1afmkfd.xn--p1ai", "xn--e1afmkfd.xn--p1ai"),
        ("例え.jp", "xn--r8jz45g.jp"),
        ("xn--r8jz45g.jp", "xn--r8jz45g.jp"),
        ("faß.de", "xn--fa-hia.de"),
        ("xn--fa-hia.de", "xn--fa-hia.de"),
        ("ＥＸＡＭＰＬＥ．ＣＯＭ", "example.com"),
        ("example。com", "example.com"),
        ("127.0.0.1", "127.0.0.1"),
        ("192.0.2.1", "192.0.2.1"),
        ("192.168.1.1", "192.168.1.1"),
        ("255.255.255.255", "255.255.255.255"),
        ("0.0.0.0", "0.0.0.0"),
    ] {
        assert_eq!(normalize(raw), Ok(expected.to_owned()), "{raw}");
    }
}

#[test]
fn rejects_malformed_hostnames_and_noncanonical_ipv4() {
    for raw in [
        "",
        ".",
        "example.com..",
        ".example.com",
        "example..com",
        "https://example.com",
        "example.com:80",
        "example.com/path",
        "user@example.com",
        "*.example.com",
        "example.com?x",
        "example.com#x",
        "example\\com",
        "[::1]",
        "::1",
        "2001:db8::1",
        "xn--zz.com",
        "_dmarc.example.com",
        "a\u{200d}b.com",
        "-example.com",
        "example-.com",
        "ab--cd.com",
        " example.com",
        "example.com ",
        "example. com",
        "example\n.com",
        "127.1",
        "0x7f.0.0.1",
        "0177.0.0.1",
        "127.000.0.1",
        "256.0.0.1",
        "1",
        "example.123",
        "1.2.3.4.5",
    ] {
        assert_eq!(normalize(raw), Err("invalid_format"), "{raw}");
    }
}

#[test]
fn public_suffix_and_single_label_have_distinct_codes() {
    for raw in [
        "com",
        "co.uk",
        "www.co.uk",
        "рф",
        "xn--p1ai",
        "github.io",
        "vercel.app",
        "www.github.io",
        "公司.cn",
        "xn--55qx5d.cn",
        "foo.ck",
    ] {
        assert_eq!(normalize(raw), Err("domain_public_suffix"), "{raw}");
    }
    for raw in ["localhost", "intranet", "www.", "www"] {
        assert_eq!(normalize(raw), Err("domain_single_label"), "{raw}");
    }
    assert_eq!(normalize("a.github.io"), Ok("a.github.io".into()));
    assert_eq!(normalize("user.github.io"), Ok("user.github.io".into()));
    assert_eq!(normalize("user.vercel.app"), Ok("user.vercel.app".into()));
    assert_eq!(normalize("a.www.ck"), Ok("a.www.ck".into()));
}

#[test]
fn limits_apply_to_ace_labels_and_total_dns_length() {
    assert!(normalize(&format!("{}.com", "a".repeat(63))).is_ok());
    assert_eq!(
        normalize(&format!("{}.com", "a".repeat(64))),
        Err("invalid_format")
    );
    let length253 = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(length253.len(), 253);
    assert_eq!(normalize(&length253), Ok(length253.clone()));
    assert_eq!(normalize(&format!("{length253}.")), Ok(length253.clone()));
    assert_eq!(normalize(&format!("{length253}d")), Err("invalid_format"));
    // 57 repeated non-ASCII letters encode to a 63-byte ACE label.
    let unicode253 = format!(
        "{}.{}.{}.{}",
        "é".repeat(57),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    let normalized = normalize(&unicode253).expect("253 ACE octets fit");
    assert_eq!(normalized.len(), 253);
    assert!(unicode253.chars().count() < normalized.len());
    assert_eq!(normalize(&format!("{unicode253}d")), Err("invalid_format"));
    assert_eq!(
        normalize(&format!("{}.com", "é".repeat(58))),
        Err("invalid_format")
    );
}

fn project(values: &[&str]) -> ProjectInput {
    ProjectInput {
        name: "Project".into(),
        timezone: "UTC".into(),
        domains: values.iter().map(|value| (*value).to_owned()).collect(),
    }
}

#[test]
fn domains_deduplicate_after_normalizing_and_preserve_input_order() {
    let input = project(&[
        "Other.COM",
        "WWW.Example.COM.",
        "example.com",
        "bücher.de",
        "XN--BCHER-KVA.DE",
        "other.com",
    ]);
    let expected = vec!["other.com", "example.com", "xn--bcher-kva.de"];
    assert_eq!(input.validated().expect("valid project").domains, expected);
    let patch = SettingsPatch {
        domains: Some(input.domains),
        ..Default::default()
    };
    assert_eq!(
        patch
            .validated()
            .expect("valid patch")
            .domains
            .expect("domains"),
        expected
    );
}

#[test]
fn domain_count_is_checked_before_normalizing_and_errors_omit_values() {
    let too_many = project(&["example.com"; 21]);
    let failure = too_many.validated().expect_err("too many input entries");
    assert_eq!(
        (failure.path.as_str(), failure.code),
        ("/domains", "too_long")
    );
    let bad = project(&["example.com", "private@invalid"]);
    let failure = bad.validated().expect_err("invalid domain");
    assert_eq!(
        (failure.path.as_str(), failure.code),
        ("/domains/1", "invalid_format")
    );
    assert!(!format!("{failure:?}").contains("private"));
    assert!(project(&["example.com"; 20]).validated().is_ok());
    assert!(
        project(&[])
            .validated()
            .expect("empty domain list allowed")
            .domains
            .is_empty()
    );
}

#[test]
fn hostname_matching_obeys_label_boundaries_and_ip_equality() {
    for (hostname, domain, expected) in [
        ("example.com", "example.com", true),
        ("a.b.example.com", "example.com", true),
        ("notexample.com", "example.com", false),
        ("example.com.evil.net", "example.com", false),
        ("127.0.0.1", "127.0.0.1", true),
        ("127.0.0.2", "127.0.0.1", false),
        ("a.127.0.0.1", "127.0.0.1", false),
        ("127.0.0.1", "0.0.1", false),
        ("::1", "::1", true),
        ("a.::1", "::1", false),
    ] {
        assert_eq!(
            hostname_matches(hostname, domain),
            expected,
            "{hostname} / {domain}"
        );
    }
}

#[test]
fn referrer_project_domain_contract_vectors() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/privacy/referrer.json"
    ))
    .expect("valid contract fixture");
    let mut checked = 0;
    for case in fixture["cases"].as_array().expect("cases") {
        let Some(domains) = case["input"]["project_domains"].as_array() else {
            continue;
        };
        let host = case["expected"]["stage1"]
            .as_str()
            .expect("normalized host");
        let is_hostname = !case["input"]["referrer"]
            .as_str()
            .expect("referrer")
            .starts_with("android-app:");
        let matched = is_hostname
            && domains.iter().any(|domain| {
                let domain =
                    normalize(domain.as_str().expect("project domain")).expect("valid domain");
                hostname_matches(host, &domain)
            });
        let actual = if matched {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(host.into())
        };
        assert_eq!(actual, case["expected"]["stage2"], "{}", case["id"]);
        checked += 1;
    }
    assert_eq!(checked, 12);
}
