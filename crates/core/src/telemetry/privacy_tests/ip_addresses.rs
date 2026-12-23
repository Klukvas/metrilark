//! IPv4 and IPv6 addresses inside free text, next to punctuation and labels.

use super::*;

#[test]
fn ipv6_ranges_and_label_suffixes_hide_every_address_in_all_text_sinks() {
    for (text, expected) in [
        ("2001:db8::1..2001:db8::2", "[redacted]..[redacted]"),
        ("2001:db8::1:timeout", "[redacted]:timeout"),
    ] {
        for safe in [
            redact::redact_text(text).into_owned(),
            redact::redact_diagnostic(text),
        ] {
            assert_eq!(safe, expected, "{text}");
        }
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
        let mut writer = make.make_writer();
        writer.write_all(text.as_bytes()).expect("write");
        drop(writer);
        assert_eq!(sink.text(), expected);
    }
}

#[test]
fn ipv6_label_and_colon_delimiters_do_not_leak() {
    for (text, expected) in [
        ("2001:db8::1:", "[redacted]:"),
        ("peer:2001:db8::1", "peer:[redacted]"),
        ("peer:::ffff:192.0.2.17:", "peer:[redacted]:"),
        ("peer:[2001:db8::1]:443", "peer:[[redacted]]:443"),
    ] {
        assert_eq!(redact::redact_text(text), expected, "{text}");
    }
    for module in [
        "f64::from",
        "std::f64::consts",
        "metrilark_core::config",
        "serde::de::Error",
    ] {
        assert_eq!(redact::redact_text(module), module);
    }
}
