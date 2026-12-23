use metrilark_tracing_lint::check_source;

#[test]
fn raw_identifiers_cannot_bypass_message_error_or_reason_rules() {
    let mut failures = Vec::new();
    for source in [
        "fn bad(value: &str) { tracing::info!(r#message = value); }",
        "fn bad(value: &str) { tracing::warn!(r#error = format_args!(\"{value}\"), \"safe\"); }",
        "fn bad(value: &str) { tracing::warn!(r#reason = format!(\"{value}\"), \"safe\"); }",
        "use r#tracing as r#t; fn bad(value: &str) { r#t::r#info!(\"bad {value}\"); }",
    ] {
        let report = check_source(source).expect("valid AST");
        if !report
            .findings
            .iter()
            .any(|finding| finding.rule == "tracing-message" && finding.line == 1)
        {
            failures.push(format!("{source}: {report:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for source in [
        "use tracing as r#type; fn ordinary() { r#type::r#info!(\"safe\"); }",
        "fn ordinary() { tracing::event!(tracing::Level::INFO, { \"r#message\" = value }, \"safe\"); }",
    ] {
        let report = check_source(source).expect("AST");
        assert!(report.findings.is_empty(), "{report:?}");
        assert!(report.messages.contains("safe"));
    }
}

#[test]
fn nested_field_and_prefix_expressions_are_checked_at_the_inner_macro() {
    for source in [
        "fn f() { tracing::info!(status = {\n tracing::info!(\"bad {value}\"); 200 }, \"safe\"); }",
        "fn f() { tracing::info!(parent: {\n tracing::warn!(\"bad {value}\"); parent }, \"safe\"); }",
        "fn f() { tracing::info!(status = { use tracing as t; use t::info as note;\n note!(\"bad {value}\"); 200 }, \"safe\"); }",
    ] {
        let report = check_source(source).expect("AST");
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.rule == "tracing-message" && finding.line == 2),
            "{report:?}"
        );
        assert!(report.macros >= 2, "{report:?}");
    }
}

#[test]
fn negative_fixtures_fail_the_policy_rule_at_the_macro_location() {
    for source in [
        "fn f() { tracing::info!(\"hello {}\", user); }",
        "fn f() { tracing::info!(message = input); }",
        "fn f() { tracing::event!(target: \"metrilark_core\", tracing::Level::ERROR, error = format!(\"{}\", input), \"failed\"); }",
        "fn f() { tracing::warn!(reason = format_args!(\"{}\", input), \"failed\"); }",
        "use tracing as t; use t::info; fn f() { info!(\"hello {user}\"); }",
        "use tracing::{warn as warning}; fn f() { warning!(\"hello {user}\"); }",
        "mod nested { use tracing::info as log; fn f() { log!(message = %input); } }",
        "fn f() { tokio::select! { _ = work() => tracing::error!(\"bad {value}\"), }; }",
        "fn f() { tokio::select! { _ = work() => { use tracing as t; use t::info as note; note!(\"bad {value}\"); } }; }",
        "#[cfg(feature = \"test-hooks\")] fn f() { tracing::warn!(\"bad {value}\"); }",
        "fn f() { tracing::event!(tracing::Level::INFO, { \"message\" = input }); }",
        "fn f() { tracing::info!(?message); }",
        "#[cfg(test)] mod tests { fn f() { tracing::info!(\"ok\"); } } fn real() { tracing::info!(\"bad {value}\"); }",
    ] {
        let report = check_source(source).expect("valid Rust AST fixture");
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.rule == "tracing-message"
                    && finding.line == 1
                    && finding.column > 0),
            "policy must reject the macro, not just arbitrary syntax: {source}\n{report:?}"
        );
    }
}

#[test]
fn positive_fixtures_cover_real_grammar_and_narrow_test_exemptions() {
    for source in [
        "fn f() { tracing::info!(listener = \"public\", \"listening\"); }",
        "fn f() { tracing::event!(target: \"metrilark_core\", parent: &parent, tracing::Level::WARN, { \"error\" = safe.as_str(), http.status = 400 }, \"failed\"); }",
        "use tracing::{self as trace_api, error as fail}; fn f() { trace_api::info!(%local_addr, \"listening\"); fail!(?error, \"failed\"); }",
        "use tracing as t; fn f() { t::info!(%error, ?reason, field = 4, \"failed\"); }",
        "fn f() { tokio::select! { _ = work() => tracing::error!(\"failed\"), }; }",
        "#[cfg(test)] mod tests { fn f() { tracing::info!(\"bad {value}\"); } } fn real() { tracing::info!(\"safe\"); }",
        "#[cfg(test)] #[test] fn test() { tracing::info!(message = input); } fn real() { tracing::info!(\"safe\"); }",
    ] {
        let report = check_source(source).expect("valid Rust AST fixture");
        assert!(report.findings.is_empty(), "{source}\n{report:?}");
        assert!(
            report.macros > 0 && !report.messages.is_empty(),
            "fixture must exercise the entrypoint"
        );
    }
}

#[test]
fn unsupported_wrappers_fail_explicitly() {
    let report =
        check_source("fn f() { unknown_wrapper!(tracing::info!(\"safe\")); }").expect("AST");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "unsupported-wrapper" && finding.line == 1)
    );
}

#[test]
fn unicode_character_limit_is_not_a_byte_limit() {
    let accepted = format!("fn f() {{ tracing::info!({:?}); }}", "я".repeat(200));
    let rejected = format!("fn f() {{ tracing::info!({:?}); }}", "я".repeat(201));
    assert!(check_source(&accepted).expect("AST").findings.is_empty());
    assert_eq!(
        check_source(&rejected).expect("AST").findings[0].rule,
        "tracing-message"
    );
}

#[test]
fn escaped_implicit_braces_are_decoded_but_explicit_field_braces_are_verbatim() {
    let implicit = check_source("fn f() { tracing::info!(\"safe {{braces}}\"); }").expect("AST");
    assert!(implicit.findings.is_empty());
    assert!(implicit.messages.contains("safe {braces}"));
    let explicit =
        check_source("fn f() { tracing::info!(message = \"safe {braces}\"); }").expect("AST");
    assert!(explicit.findings.is_empty());
    assert!(explicit.messages.contains("safe {braces}"));
}

#[test]
fn test_only_imports_remain_exempt_without_exempting_production() {
    let source = "#[cfg(test)] use tracing::*; #[cfg(test)] #[macro_use] extern crate tracing; fn real() { tracing::info!(\"safe\"); }";
    let report = check_source(source).expect("AST");
    assert!(report.findings.is_empty(), "{report:?}");
    assert_eq!(report.macros, 1);
}
