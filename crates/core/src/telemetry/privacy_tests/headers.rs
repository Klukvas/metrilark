//! Sensitive header names in free text, in every quoting and separator style.

use super::*;

#[test]
fn single_and_double_quoted_headers_are_masked_in_text_writer() {
    use std::io::Write;
    for text in [
        "'csrfToken': 'canary_quote'",
        "{'Authorization': 'canary_quote'}",
        r"\'x-csrf-token\': \'canary_quote\'",
        r#"\"Cookie\": \"canary_quote\""#,
        "{'x_csrf_token': 'canary_quote'}",
    ] {
        let safe = redact::redact_text(text);
        assert!(
            !safe.contains("canary_quote") && safe.contains(redact::REDACTED),
            "{text} -> {safe}"
        );
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
        let mut writer = make.make_writer();
        writer.write_all(text.as_bytes()).expect("write");
        drop(writer);
        assert!(!sink.text().contains("canary_quote"), "{}", sink.text());
    }
    let ordinary = "listener public route /v1/events, retry 3";
    assert_eq!(redact::redact_text(ordinary), ordinary);
}

#[test]
fn header_names_ignore_all_hyphen_and_underscore_separators() {
    for text in [
        "'x__csrf--token': 'opaque_sep'",
        "'c_s_r_f_token': 'opaque_sep'",
        "{'A_u_t_h_o_r_i_z_a_t_i_o_n': 'opaque_sep'}",
    ] {
        let safe = redact::redact_text(text);
        assert!(
            !safe.contains("opaque_sep") && safe.contains(redact::REDACTED),
            "{safe}"
        );
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
        let mut writer = make.make_writer();
        writer.write_all(text.as_bytes()).expect("write");
        drop(writer);
        assert!(!sink.text().contains("opaque_sep"));
    }
    assert_eq!(
        redact::redact_text("listener public retry 3"),
        "listener public retry 3"
    );
}
