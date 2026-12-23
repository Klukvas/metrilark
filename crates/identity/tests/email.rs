use metrilark_identity::{EmailError, EmailForms};
#[test]
fn forms_keep_account_identity_but_share_mail_budget() {
    let email = EmailForms::parse("\u{2003}Bo.b+tag@GOOGLEMAIL.com\u{a0}").expect("email");
    assert_eq!(email.raw(), "Bo.b+tag@googlemail.com");
    assert_eq!(email.canonical(), "bo.b+tag@googlemail.com");
    assert_eq!(email.limit(), "bob@gmail.com");
    assert!(!format!("{email:?}").contains("Bo.b"));
}
#[test]
fn idna_is_nontransitional_and_local_is_ascii_dot_atom() {
    assert_eq!(
        EmailForms::parse("Bob@faß.de").expect("idn").canonical(),
        "bob@xn--fa-hia.de"
    );
    for value in [
        "a..b@example.com",
        ".a@example.com",
        "a.@example.com",
        "a@localhost",
        "a@[127.0.0.1]",
        "a b@example.com",
        "a@@example.com",
    ] {
        assert!(EmailForms::parse(value).is_err(), "accepted invalid shape");
    }
    assert_eq!(
        EmailForms::parse("é@example.com").err(),
        Some(EmailError::Unsupported)
    );
    assert_eq!(
        EmailForms::parse("a b@example.com").err(),
        Some(EmailError::Invalid)
    );
}
#[test]
fn limits_apply_after_domain_conversion() {
    assert!(EmailForms::parse(&format!("{}@example.com", "a".repeat(65))).is_err());
    assert!(EmailForms::parse("a@-example.com").is_err());
    assert!(EmailForms::parse("a@example.com.").is_err());
}

#[test]
fn display_forms_follow_contract_vectors() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/vectors/auth.json"
    ))
    .expect("auth vectors");
    for vector in vectors["email_display"]
        .as_array()
        .expect("display vectors")
    {
        let email = EmailForms::parse(vector["input"].as_str().expect("input")).expect("email");
        assert_eq!(
            email.raw(),
            vector["email"].as_str().expect("email"),
            "{}",
            vector["id"]
        );
        assert_eq!(
            metrilark_identity::email_display(email.raw()),
            vector["email_display"].as_str().expect("display"),
            "{}",
            vector["id"]
        );
    }
}

#[test]
fn display_never_decodes_invalid_idna() {
    for value in ["invalid", "User@xn--.de"] {
        assert_eq!(metrilark_identity::email_display(value), value);
    }
}
