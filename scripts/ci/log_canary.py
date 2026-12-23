#!/usr/bin/env python3
"""Focused logging suite with named-test guards: renamed/empty filters fail."""

import argparse
import subprocess


def require_tests(listing: str, required: set[str]) -> None:
    selected = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
    missing = required - selected
    if not selected or missing:
        raise RuntimeError(f"log-canary: empty/incomplete test selection; missing={sorted(missing)}")
    print(f"log-canary: selected={len(selected)} required={len(required)}", flush=True)


def run() -> None:
    cases = [
        (["-p", "metrilark-core", "--lib", "telemetry"], {
            "telemetry::canary::log_canary_all_68_fields_reject_all_seven_foreign_forms",
            "telemetry::privacy_tests::route_templates::registered_routes_must_also_pass_secondary_redaction",
            "telemetry::privacy_tests::headers::header_names_ignore_all_hyphen_and_underscore_separators",
            "telemetry::privacy_tests::ip_addresses::ipv6_ranges_and_label_suffixes_hide_every_address_in_all_text_sinks",
            "telemetry::privacy_tests::fields::raw_field_names_have_the_same_visitor_semantics",
            "telemetry::privacy_tests::fields::nonmessage_debug_fields_are_rejected_without_formatting",
            "telemetry::privacy_tests::fields::span_message_debug_is_not_an_implicit_event_message",
            "telemetry::privacy_tests::fields::i128_and_u128_are_numbers_or_redacted_never_debug_strings",
            "telemetry::privacy_tests::headers::single_and_double_quoted_headers_are_masked_in_text_writer",
            "telemetry::canary::log_canary_foreign_roots_and_nested_targets_are_metadata_only",
            "telemetry::canary::log_canary_unprefixed_guard_keys_stay_redacted",
            "telemetry::canary::log_canary_unprefixed_journal_task_keys_stay_redacted",
            "telemetry::privacy_tests::strict_shapes::journal_task_numbers_and_codes_reject_other_shapes",
            "telemetry::canary::log_canary_real_process_stdout_and_stderr_have_nonzero_safe_events",
            "telemetry::canary::debug_of_foreign_fields_error_and_reason_is_never_called",
            "telemetry::canary::logtracer_callsite_is_normalized_but_log_target_field_cannot_spoof_it",
            "telemetry::panic::tests::panic_stdout_and_stderr_never_contain_opaque_payloads",
            "telemetry::panic::location_tests::panic_location_cannot_echo_an_ip_or_secret_basename",
            "telemetry::privacy_tests::targets::bridge_target_cannot_carry_a_dynamic_secret",
            "telemetry::privacy_tests::targets::bridge_ip_segments_are_private_even_when_they_look_like_modules",
            "telemetry::privacy_tests::targets::target_segments_must_start_with_ascii_letter_or_underscore",
            "telemetry::privacy_tests::tokens::each_secret_prefix_byte_may_be_percent_encoded_once_in_all_sinks",
            "telemetry::privacy_tests::emails::email_redaction_covers_all_ascii_atext_punctuation_and_routes",
            "telemetry::privacy_tests::writer_shapes::container_context_cannot_launder_span_names",
            "telemetry::privacy_tests::writer_shapes::native_span_names_require_clear_snake_case",
            "telemetry::privacy_tests::writer_shapes::timestamps_require_ascii_utc_calendar_values",
            "telemetry::privacy_tests::emails::email_overlaps_cannot_disable_query_or_fragment_tail_redaction",
            "telemetry::privacy_tests::emails::international_emails_are_replaced_as_whole_addresses",
            "telemetry::privacy_tests::fields::private_local_addr_is_only_an_event_formatter_field",
            "telemetry::privacy_tests::emails::utf8_email_local_parts_include_non_ascii_symbols",
            "telemetry::privacy_tests::diagnostics::diagnostic_quote_payloads_share_the_immutable_view",
            "telemetry::privacy_tests::targets::native_targets_drop_secret_tokens_and_keep_real_module_paths",
            "telemetry::privacy_tests::ip_addresses::ipv6_label_and_colon_delimiters_do_not_leak",
            "telemetry::privacy_tests::fields::route_and_method_always_use_their_exact_fallbacks",
            "telemetry::privacy_tests::fields::presence_filter_does_not_format_debug_values",
            "telemetry::privacy_tests::strict_shapes::strict_shapes_are_never_changed_by_the_text_scan",
            "telemetry::privacy_tests::strict_shapes::strict_keys_still_reject_values_of_another_shape",
            "telemetry::privacy_tests::route_templates::publish_drops_templates_the_scan_would_change_before_comparing_snapshots",
        }),
        (["-p", "metrilark-core", "--test", "config", "settings_debug_hides_clickhouse_url_query_and_all_database_passwords"], {
            "settings_debug_hides_clickhouse_url_query_and_all_database_passwords",
        }),
        (["-p", "metrilark-server", "--lib", "bootstrap_"], {
            "service::tests::bootstrap_stderr_never_echoes_opaque_unknown_configuration_keys",
            "service::tests::bootstrap_keeps_known_static_diagnostic_controls",
        }),
        (["-p", "metrilark-server", "--lib", "privacy_tests"], {
            "privacy_tests::real_axum_template_registry_fallback_and_numeric_response_fields",
            "privacy_tests::actual_registered_routes_require_secondary_safe_templates",
            "privacy_tests::bind_logs_a_concrete_listener_address_without_debug_formatting",
            "privacy_tests::request_id_is_absent_without_a_valid_caddy_header_and_kept_with_it",
        }),
    ]
    # Real binaries must install the panic hook before runtime construction.
    for package in ("metrilark-api", "metrilark-ingest", "metrilark-worker"):
        required = {
            "runtime_panic_is_safe_before_async_main",
            "serves_ops_endpoints_while_dependencies_are_down_and_stops_on_sigterm",
            "release_build_starts_in_production_without_the_marker",
        }
        if package == "metrilark-api":
            required |= {
                "public_listener_answers_404_until_routes_exist",
                "invalid_configuration_exits_with_ex_config_and_names_the_key",
                "invalid_rust_log_exits_with_ex_config",
                "empty_password_exits_with_ex_config_without_binding",
                "ops_listener_serves_request_durations_by_route_template",
            }
        cases.append((["-p", package, "--test", "process"], required))
        cases.append((["-p", package, "--features", "test-hooks", "--test", "process", "test_hooks::"], {
            "test_hooks::refuses_to_start_in_production",
            "test_hooks::announces_the_build_outside_production",
        }))
    for arguments, required in cases:
        command = ["cargo", "test", "--locked", *arguments]
        listing = subprocess.run([*command, "--", "--list"], check=True, text=True, capture_output=True)
        require_tests(listing.stdout, required)
        subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)


def run_tracing() -> None:
    command = ["cargo", "test", "--locked", "-p", "metrilark-tracing-lint"]
    listing = subprocess.run([*command, "--", "--list"], check=True, text=True, capture_output=True)
    require_tests(listing.stdout, {
        "negative_fixtures_fail_the_policy_rule_at_the_macro_location",
        "positive_fixtures_cover_real_grammar_and_narrow_test_exemptions",
        "unsupported_wrappers_fail_explicitly",
        "unicode_character_limit_is_not_a_byte_limit",
        "escaped_implicit_braces_are_decoded_but_explicit_field_braces_are_verbatim",
        "nested_field_and_prefix_expressions_are_checked_at_the_inner_macro",
        "auto_and_explicit_binary_roots_cannot_bypass_the_real_cli",
        "static_include_is_audited_and_dynamic_include_is_fail_closed",
        "cargo_inventory_has_a_nonempty_positive_control",
        "closed_macro_origins_reject_unknown_shadowed_and_conditional_invocations",
        "closed_macro_origins_keep_scoped_absolute_and_type_import_controls",
        "raw_identifiers_cannot_bypass_message_error_or_reason_rules",
        "local_macro_aliases_are_resolved_or_rejected_explicitly",
        "inherited_aliases_keep_their_declaration_scope_origins",
        "include_owner_shadows_and_alias_capture_are_not_lost",
        "untrusted_test_attributes_do_not_exempt_production_bodies",
        "macro_only_import_cannot_erase_a_captured_namespace",
        "nested_main_and_lib_modules_audit_the_real_child_not_a_decoy",
        "mod_rs_and_custom_cargo_roots_keep_their_real_module_directories",
        "include_fragments_with_modules_are_not_treated_as_cargo_roots",
        "real_tracing_renamed_to_log_is_not_a_trusted_foreign_macro",
        "custom_lib_names_and_builtin_hijacks_are_not_trusted_externs",
        "canonical_registry_bindings_and_unrelated_type_aliases_are_supported",
        "block_local_external_modules_do_not_escape_inventory",
        "raw_protected_fields_are_rejected_by_the_real_cli",
        "external_same_name_import_resolution_terminates_with_positive_audit",
        "import_forms_are_resolved_or_explicitly_rejected_by_real_cli",
        "include_in_tracing_or_tokio_tokens_cannot_bypass_real_cli",
        "conditional_path_attributes_are_inventory_or_policy_checked",
        "test_only_imports_remain_exempt_without_exempting_production",
    })
    subprocess.run(command, check=True)
    subprocess.run(["cargo", "run", "--locked", "-p", "metrilark-tracing-lint", "--", "."], check=True)


if __name__ == "__main__":
    # Exercise the guard's negative path without another runner/dependency.
    try:
        require_tests("0 tests", {"required"})
    except RuntimeError:
        pass
    else:
        raise RuntimeError("log-canary empty-selection guard failed its control")
    parser = argparse.ArgumentParser()
    parser.add_argument("--tracing", action="store_true")
    options = parser.parse_args()
    if options.tracing:
        run_tracing()
    else:
        run()
