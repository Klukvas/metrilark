//! Event targets: native and `log`-bridge targets cannot carry data.

use super::*;

#[test]
fn bridge_target_cannot_carry_a_dynamic_secret() {
    log_bridge();
    let target = String::from("hyper::mlk_prod_sk_canary_dynamic_target");
    let output = capture(LogFormat::Json, || {
        log::warn!(target: target.as_str(), "listening");
        log::warn!(target: "hyper::client::connect", "listening");
    });
    assert!(!output.contains("canary_dynamic_target"), "{output}");
    assert_eq!(
        events(&output),
        vec![serde_json::json!({"level": "WARN", "target": "hyper::client::connect"})]
    );
}

#[test]
fn native_targets_drop_secret_tokens_and_keep_real_module_paths() {
    let output = capture(LogFormat::Json, || {
        tracing::warn!(target: "hyper::mlk_prod_sk_canary_native_key", "listening");
        tracing::error!(target: "hyper::MLK_STG_DT_canary_native_diagnostic", "listening");
        tracing::warn!(target: "metrilark_core::mlk_prod_sk_canary_native_own", "listening");
        tracing::warn!(target: "hyper::face::add", "listening");
        tracing::warn!(target: "hyper::client::connect", "listening");
        tracing::warn!(target: "hyper::mlk_prod_pk_canary_public", "listening");
    });
    assert!(!output.contains("canary_native"), "{output}");
    let secondary = redact::redact_json_line(
        r#"{"target":"hyper::mlk_prod_sk_canary_secondary","span":{"name":"mlk_stg_dt_canary_secondary"}}"#,
    );
    assert!(!secondary.contains("canary_secondary"), "{secondary}");
    let targets: Vec<_> = events(&output)
        .into_iter()
        .map(|event| event["target"].as_str().expect("target").to_owned())
        .collect();
    assert_eq!(
        targets,
        [
            "hyper::face::add",
            "hyper::client::connect",
            "hyper::mlk_prod_pk_canary_public"
        ]
    );
}

#[test]
fn bridge_ip_segments_are_private_even_when_they_look_like_modules() {
    log_bridge();
    let mut failures = Vec::new();
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let output = capture(format, || {
            for target in [
                "hyper::fdab::beef",
                "hyper::client::fdab::beef",
                "hyper::fdab::beef::client",
                "metrilark_core::fdab::beef",
            ] {
                let dynamic = target.to_owned();
                log::warn!(target: dynamic.as_str(), "listening");
            }
            log::warn!(target: "hyper::client::connect", "listening");
            tracing::warn!(target: "hyper::face::add", "listening");
        });
        let captured = events(&output);
        if output.contains("fdab::beef")
            || captured
                != vec![
                    serde_json::json!({"level":"WARN", "target":"hyper::client::connect"}),
                    serde_json::json!({"level":"WARN", "target":"hyper::face::add"}),
                ]
        {
            failures.push(format!("{format:?}: {output}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn target_segments_must_start_with_ascii_letter_or_underscore() {
    log_bridge();
    let mut failures = Vec::new();
    for target in [
        "123456789",
        "123hyper::client",
        "hyper::123456789",
        "hyper::client::123456789",
        "metrilark_core::123456789",
        "hyper::::client",
        "hyper::",
        "::hyper",
        "",
    ] {
        if redact::has_formatter_shape("target", target, false) {
            failures.push(format!("formatter accepted {target}"));
        }
    }
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let output = capture(format, || {
            tracing::warn!(target: "123456789", "listening");
            tracing::warn!(target: "123hyper::client", "listening");
            tracing::warn!(target: "hyper::::client", "listening");
            tracing::warn!(target: "hyper::", "listening");
            tracing::warn!(target: "hyper::123456789", "listening");
            tracing::warn!(target: "hyper::client::123456789", "listening");
            tracing::warn!(target: "metrilark_core::123456789", "listening");
            for target in [
                "123456789",
                "123hyper::client",
                "hyper::123456789",
                "hyper::client::123456789",
                "metrilark_core::123456789",
                "hyper::::client",
                "hyper::",
                "::hyper",
                "",
            ] {
                let dynamic = target.to_owned();
                log::warn!(target: dynamic.as_str(), "listening");
            }
            tracing::warn!(target: "h2", "listening");
            log::warn!(target: "h2", "listening");
            tracing::warn!(target: "hyper::client2", "listening");
            log::warn!(target: "hyper::client2", "listening");
            tracing::warn!(target: "hyper::face::add", "listening");
        });
        let captured = events(&output);
        let targets: Vec<_> = captured
            .iter()
            .map(|event| event["target"].as_str().expect("target"))
            .collect();
        if targets
            != [
                "h2",
                "h2",
                "hyper::client2",
                "hyper::client2",
                "hyper::face::add",
            ]
        {
            failures.push(format!("{format:?}: {output}"));
        }
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(
            sink.clone(),
            if matches!(format, LogFormat::Pretty) {
                writer::Mode::Pretty
            } else {
                writer::Mode::Json
            },
        );
        let mut writer = make.make_writer();
        std::io::Write::write_all(
            &mut writer,
            b"{\"level\":\"WARN\",\"target\":\"123hyper::client\"}",
        )
        .expect("write");
        drop(writer);
        if sink.text().contains("123hyper") {
            failures.push(format!("writer root: {}", sink.text()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
