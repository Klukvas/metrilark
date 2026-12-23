//! Audited negative inputs: these deliberately violate production log rules.

use super::privacy_tests::{capture, events, log_bridge};
use super::samples::Captured;
use super::*;
use serde_json::Value;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

const INPUTS: &[&str] = &[
    "/reports/canary-private-path",
    "CanaryBrowser/5.0 (private device)",
    "https://referrer.example/private-campaign",
    "invalid type: string canary-property-value, expected u16",
    "postgres://canary_user:canary_password@192.0.2.17:5432/app",
    "canary-person@example.org",
    "2001:db8::17",
];

#[test]
fn log_canary_all_68_fields_reject_all_seven_foreign_forms() {
    let keys = [
        "request_id",
        "event_id",
        "project_id",
        "environment_id",
        "source_class",
        "code",
        "size_bytes",
        "duration_ms",
        "route",
        "method",
        "status",
        "latency",
        "service",
        "version",
        "sqlstate",
        "dropped_routes",
        "listener",
        "dependency",
        "timeout_ms",
        "location",
        "build",
        "message",
        "error",
        "panic",
        "reason",
        "guard_cause",
        "guard_decision",
        "guard_value",
        "guard_role",
        "guard_step",
        "guard_signal",
        "guard_from_lsn",
        "guard_to_lsn",
        "guard_caught_up_lsn",
        "guard_pid",
        "guard_rows",
        "guard_tick_ms",
        "guard_entry_ms",
        "guard_syncrep_entry_ms",
        "guard_return_streak_ms",
        "guard_return_spacing_ms",
        "guard_reaper_xact_ms",
        "guard_sampler_xact_ms",
        "sampler_cycle_ms",
        "sampler_key_refresh_ms",
        "sampler_closed_key_ms",
        "sampler_audit_ms",
        "sampler_cycle_rows",
        "sampler_cycle_bytes",
        "sampler_skipped",
        "sampler_reported",
        "sampler_organizations",
        "sampler_cycles",
        "sampler_permille",
        "sampler_step",
        "sampler_direction",
        "sampler_source",
        "sampler_kind",
        "sampler_signal",
        "sampler_invariant",
        "journal_runtime_task",
        "journal_runtime_step",
        "journal_runtime_seconds",
        "cleanup_age_seconds",
        "cleanup_hour_us",
        "deletion_job_id",
        "deletion_kind",
        "deletion_attempts",
    ];
    assert_eq!(keys.len(), 68);
    let mut allowed = redact::ALLOWED.to_vec();
    allowed.sort_unstable();
    let mut expected = keys.to_vec();
    expected.sort_unstable();
    assert_eq!(allowed, expected);
    let contract = include_str!("../../../../docs/contracts/privacy.md");
    let table = contract
        .split("## Логи и трассировка")
        .nth(1)
        .expect("privacy section")
        .split("- **Ключи форматтера**")
        .next()
        .expect("table");
    let mut contract_keys: Vec<_> = table
        .lines()
        .filter(|line| line.trim_start().starts_with('|'))
        .filter_map(|line| line.split('|').nth(1))
        .flat_map(|cell| {
            cell.split('`')
                .enumerate()
                .filter_map(|(i, text)| (i % 2 == 1).then_some(text))
        })
        .collect();
    contract_keys.sort_unstable();
    assert_eq!(allowed, contract_keys, "code and privacy table agree");
    let output = capture(LogFormat::Json, || {
        for sample in INPUTS {
            emit_own_sample(sample);
        }
    });
    let captured = events(&output);
    assert_eq!(captured.len(), 4 * INPUTS.len(), "{output}");
    for sample in captured.chunks(4) {
        let mut event = serde_json::Map::new();
        for part in sample {
            event.extend(part.as_object().expect("event").clone());
        }
        let event = Value::Object(event);
        for key in keys {
            let expected = match key {
                "route" => routes::UNMATCHED,
                "method" => "OTHER",
                _ => redact::REDACTED,
            };
            assert_eq!(event[key], expected, "{key}: {event}");
        }
    }
    for sample in INPUTS {
        assert!(!output.contains(sample), "{sample}: {output}");
    }
    eprintln!("log-canary: own stdout events=28 field checks=476");
}

macro_rules! foreign_events {
    ($target:literal, $sample:expr) => {{
        tracing::warn!(target: $target, route = $sample, method = $sample, error = $sample, message = $sample);
        tracing::error!(target: $target, route = $sample, method = $sample, error = $sample, message = $sample);
        tracing::info!(target: $target, message = $sample);
        tracing::debug!(target: $target, message = $sample);
        tracing::trace!(target: $target, message = $sample);
    }};
}

/// The guard's keys are allowlisted only with their `guard_` prefix (4-08
/// S5): the same words without it stay unknown, so another subsystem cannot
/// log a free value under them.
#[test]
fn log_canary_unprefixed_guard_keys_stay_redacted() {
    let unprefixed = [
        "cause", "decision", "value", "role", "step", "signal", "from_lsn", "pid", "rows",
    ];
    for key in unprefixed {
        assert!(!redact::ALLOWED.contains(&key), "{key}");
        assert!(
            redact::ALLOWED.contains(&format!("guard_{key}").as_str()),
            "{key}"
        );
    }
    let output = capture(LogFormat::Json, || {
        tracing::warn!(
            cause = "no_sync_standby",
            decision = "synchronous",
            value = "on",
            role = "ingest_writer",
            step = "observe",
            signal = "SIGTERM",
            from_lsn = "0/3000060",
            pid = 4242,
            rows = 3,
            guard_value = "on",
            guard_role = "ingest_writer",
            "listening"
        );
    });
    let captured = events(&output);
    assert_eq!(captured.len(), 1, "{output}");
    for key in unprefixed {
        assert_eq!(captured[0][key], redact::REDACTED, "{key}: {output}");
    }
    assert_eq!(captured[0]["guard_value"], "on", "{output}");
    assert_eq!(captured[0]["guard_role"], "ingest_writer", "{output}");
}

/// The journal tasks' keys are allowlisted only with their subsystem prefix
/// (4-08 S6): `sampler_`, `journal_runtime_` or `cleanup_`. The same words
/// without it stay unknown, so another subsystem cannot log a free value
/// under them.
#[test]
fn log_canary_unprefixed_journal_task_keys_stay_redacted() {
    let pairs = [
        ("cycle_ms", "sampler_cycle_ms"),
        ("cycle_rows", "sampler_cycle_rows"),
        ("skipped", "sampler_skipped"),
        ("reported", "sampler_reported"),
        ("organizations", "sampler_organizations"),
        ("cycles", "sampler_cycles"),
        ("permille", "sampler_permille"),
        ("direction", "sampler_direction"),
        ("source", "sampler_source"),
        ("kind", "sampler_kind"),
        ("invariant", "sampler_invariant"),
        ("task", "journal_runtime_task"),
        ("seconds", "journal_runtime_seconds"),
        ("age_seconds", "cleanup_age_seconds"),
        ("hour_us", "cleanup_hour_us"),
        ("step", "sampler_step"),
        ("signal", "sampler_signal"),
    ];
    for (bare, prefixed) in pairs {
        assert!(!redact::ALLOWED.contains(&bare), "{bare}");
        assert!(redact::ALLOWED.contains(&prefixed), "{prefixed}");
    }
    let output = capture(LogFormat::Json, || {
        tracing::warn!(
            cycle_ms = 5000,
            cycle_rows = 20000,
            skipped = 7,
            reported = 2,
            organizations = 3,
            cycles = 4,
            permille = 312,
            direction = "add",
            source = "guard",
            kind = "keys",
            invariant = "session_user",
            task = "journal_cleanup",
            seconds = 300,
            age_seconds = 7,
            hour_us = 3_600_000_000_i64,
            step = "cycle",
            signal = "shutdown",
            sampler_kind = "keys",
            journal_runtime_task = "journal_cleanup",
            cleanup_hour_us = 3_600_000_000_i64,
            "listening"
        );
    });
    let captured = events(&output);
    assert_eq!(captured.len(), 1, "{output}");
    for (bare, _) in pairs {
        assert_eq!(captured[0][bare], redact::REDACTED, "{bare}: {output}");
    }
    assert_eq!(captured[0]["sampler_kind"], "keys", "{output}");
    assert_eq!(
        captured[0]["journal_runtime_task"], "journal_cleanup",
        "{output}"
    );
    assert_eq!(
        captured[0]["cleanup_hour_us"], 3_600_000_000_i64,
        "{output}"
    );
}

#[test]
fn log_canary_foreign_roots_and_nested_targets_are_metadata_only() {
    assert_eq!(
        layer::FOREIGN_ROOTS,
        [
            "sqlx",
            "hyper",
            "h2",
            "tower_http",
            "reqwest",
            "rustls",
            "lettre"
        ]
    );
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let output = capture(format, || {
            for sample in INPUTS {
                emit_foreign_sample(sample);
                tracing::error!(target: "hyper_evil", message = *sample);
                tracing::error!(target: "other_crate", message = *sample);
            }
        });
        let captured = events(&output);
        assert_eq!(captured.len(), 14 * 7 * 2, "{output}");
        for event in captured {
            let object = event.as_object().expect("event");
            assert_eq!(object.len(), 2, "{event}");
            assert!(matches!(object["level"].as_str(), Some("WARN" | "ERROR")));
            assert!(object.contains_key("target"));
        }
        for sample in INPUTS {
            assert!(!output.contains(sample), "{sample}: {output}");
        }
        eprintln!("log-canary: {format:?} foreign stdout events=196 lower/unknown discarded=308");
    }
}

struct Counted<'a>(&'a AtomicUsize);
impl fmt::Debug for Counted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fetch_add(1, Ordering::Relaxed);
        f.write_str("canary-debug-payload")
    }
}

#[test]
fn debug_of_foreign_fields_error_and_reason_is_never_called() {
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let calls = AtomicUsize::new(0);
        let output = capture(format, || {
            tracing::warn!(target: "hyper", error = ?Counted(&calls), reason = ?Counted(&calls), payload = ?Counted(&calls), "listening");
            tracing::warn!(error = ?Counted(&calls), reason = ?Counted(&calls), "listening");
            tracing::warn!(error = %format_args!("{:?}", Counted(&calls)), reason = %format_args!("{:?}", Counted(&calls)), "listening");
            let foreign = tracing::info_span!(target: "hyper", "foreign", error = ?Counted(&calls));
            foreign.in_scope(|| tracing::info!("listening"));
        });
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(events(&output).len(), 4);
        assert!(!output.contains("canary-debug-payload"));
    }
}

#[test]
fn metadata_collisions_and_explicit_parent_records_keep_their_origins() {
    let (reader, publisher) = routes::registry();
    let sink = Captured::default();
    let subscriber =
        subscriber_with_routes(LogFormat::Json, Some("trace"), sink.clone(), reader.clone())
            .expect("subscriber");
    tracing::subscriber::with_default(subscriber, || {
        // Before publication, even a later-approved literal fails closed.
        tracing::info!(route = "/p/{id}", "listening");
        publisher.publish(["/p/{id}"]).expect("publish");
        publisher.publish(["/p/{id}"]).expect("equal snapshot");
        assert!(publisher.publish(["/p/{id}", "/rogue"]).is_err());
        let own = tracing::info_span!(
            "http_request",
            route = "/p/{id}",
            request_id = tracing::field::Empty
        );
        own.record("request_id", "canary-private-id");
        let foreign = tracing::info_span!(target: "hyper", parent: &own, "foreign", route = "/private-foreign");
        tracing::info!(parent: &foreign,
            target = "hyper", level = "ERROR", timestamp = "canary-time",
            name = "canary-name", fields = "canary-fields", span = "canary-span", spans = "canary-spans",
            local_addr = "[fd00::1]:8123", status = -1.25, duration_ms = -2,
            route = "/rogue", method = "PRIVATE", opaque = true,
            "listening"
        );
    });
    let output = sink.text();
    let captured = events(&output);
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0]["route"], routes::UNMATCHED);
    let event = &captured[1];
    assert_eq!(event["target"], "metrilark_core::telemetry::canary");
    assert_eq!(event["level"], "INFO");
    assert!(
        event["timestamp"]
            .as_str()
            .expect("timestamp")
            .ends_with('Z')
    );
    assert_eq!(event["local_addr"], "[fd00::1]:8123");
    assert_eq!(event["status"], -1.25);
    assert_eq!(event["duration_ms"], -2);
    assert_eq!(event["opaque"], true);
    assert_eq!(event["route"], routes::UNMATCHED);
    assert_eq!(event["method"], "OTHER");
    assert_eq!(event["spans"].as_array().expect("spans").len(), 1);
    assert_eq!(event["span"]["route"], "/p/{id}");
    assert_eq!(event["span"]["request_id"], redact::REDACTED);
    for marker in ["canary-", "/private-foreign", "/rogue"] {
        assert!(!output.contains(marker), "{output}");
    }
    assert_eq!(
        routes::RouteReader::default().resolve("/p/{id}"),
        routes::UNMATCHED
    );
}

#[test]
fn safe_error_has_only_closed_schema_segments() {
    use super::error::{SafeLogError, SchemaField, SchemaSegment};
    let error = SafeLogError::new(
        "invalid_type",
        &[
            SchemaSegment::Field(SchemaField::Properties),
            SchemaSegment::DynamicKey,
        ],
    )
    .expect("schema");
    assert_eq!(error.as_str(), "invalid_type:/properties/[key]");
    let output = capture(LogFormat::Json, || {
        tracing::warn!(error = error.as_str(), "listening");
    });
    assert_eq!(
        events(&output)[0]["error"],
        "invalid_type:/properties/[key]"
    );
    assert!(SafeLogError::new("invalid type with user data", &[]).is_none());
    let maximum: Vec<_> = std::iter::repeat_n(SchemaSegment::Field(SchemaField::Password), 21)
        .chain([SchemaSegment::DynamicKey; 2])
        .collect();
    let long_code: &'static str =
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    for code in ["e", long_code] {
        let error = SafeLogError::new(code, &maximum).expect("201-byte path is accepted");
        assert_eq!(error.as_str().len(), code.len() + 202);
        let mut excessive = maximum.clone();
        excessive.push(SchemaSegment::DynamicKey);
        assert!(SafeLogError::new(code, &excessive).is_none());
    }
}

#[test]
fn second_line_masks_dsn_ipv6_fragments_and_header_variants() {
    for text in [
        "postgres://canary_user:canary_pass@192.0.2.17:5432/app",
        "postgres://canary_user:canary_pass@[2001:db8::17]:5432/app",
        "postgres://canary_user:canary_pass@db.internal/app",
        "postgres://canary_user:canary_pass@canary_tail@192.0.2.17:5432/app",
    ] {
        let out = redact::redact_text(text);
        assert!(out.contains("postgres://[redacted]@"), "{out}");
        assert!(
            !out.contains("canary_user") && !out.contains("canary_pass"),
            "{out}"
        );
    }
    for ip in [
        "::",
        "::1",
        "::ffff:192.0.2.17",
        "2001:db8::",
        "face::add",
        "e2::",
        "2001:db8::ff",
        "2001:db8:0:0:0:0:0:1",
    ] {
        assert_eq!(redact::redact_text(ip), redact::REDACTED, "{ip}");
    }
    for text in [
        "#canary_fragment",
        "https://example.org#canary_fragment",
        "csrfToken=canary_header",
        "CSRF_TOKEN=canary_header",
        "X-CSRF-TOKEN=canary_header",
    ] {
        let out = redact::redact_text(text);
        assert!(!out.contains("canary_"), "{out}");
    }
    for addr in [
        "127.0.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "192.168.0.1:80",
        "0.0.0.0:0",
        "[::]:0",
        "[::1]:80",
        "[fc00::1]:80",
        "[fdff::1]:80",
    ] {
        assert!(redact::private_listener(addr), "{addr}");
    }
    for addr in [
        "999.0.0.1:80",
        "203.0.113.1:80",
        "172.15.0.1:80",
        "[fe80::1]:80",
        "[2001:db8::1]:80",
        "127.0.0.1:99999",
    ] {
        assert!(!redact::private_listener(addr), "{addr}");
    }
}

#[test]
fn ipv6_before_sentence_punctuation_never_survives_second_line() {
    for text in ["peer 2001:db8::1.", "peer ::ffff:192.0.2.17."] {
        let out = redact::redact_text(text);
        assert_eq!(out, "peer [redacted].", "{text}: {out}");
    }
}

#[test]
fn writer_malformed_and_invalid_utf8_are_fail_closed() {
    use std::io::Write;
    for bytes in [
        b"not json canary-raw".as_slice(),
        b"{\"error\":\"canary-raw\"}\xff".as_slice(),
        b"[\"canary-raw\"]".as_slice(),
    ] {
        let sink = Captured::default();
        let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Json);
        let mut writer = make.make_writer();
        writer.write_all(bytes).expect("buffer");
        drop(writer);
        let output = sink.text();
        assert!(!output.contains("canary-raw"));
        assert_eq!(events(&output).len(), 1);
        assert!(output.contains("log line dropped"));
    }
}

#[test]
fn logtracer_callsite_is_normalized_but_log_target_field_cannot_spoof_it() {
    log_bridge();
    let calls = AtomicUsize::new(0);
    let output = capture(LogFormat::Json, || {
        log::warn!(target: "hyper", "{:?}", Counted(&calls));
        log::warn!(target: "metrilark_spoofed", "{:?}", Counted(&calls));
        log::info!(target: "hyper", "canary-low-bridge");
        tracing::event!(target: "hyper", tracing::Level::WARN, { "log.target" = "metrilark_spoofed", error = ?Counted(&calls) }, "listening");
    });
    let captured = events(&output);
    assert_eq!(captured.len(), 3, "{output}");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        captured[0],
        serde_json::json!({"level": "WARN", "target": "hyper"})
    );
    assert_eq!(
        captured[1],
        serde_json::json!({"level": "WARN", "target": "metrilark_spoofed"})
    );
    assert_eq!(
        captured[2],
        serde_json::json!({"level": "WARN", "target": "hyper"})
    );
}

#[test]
fn filters_cannot_format_span_values_before_the_safe_layer() {
    assert!(filter_from(Some("trace,[http_request{error=canary}]=trace")).is_err());
    assert!(filter_from(Some("warn,metrilark_server=trace,[http_request]=debug")).is_ok());
}

#[test]
fn stdout_child() {
    if std::env::var("METRILARK_LOG_CANARY").as_deref() != Ok("child") {
        return;
    }
    let subscriber =
        subscriber(LogFormat::Json, Some("trace"), std::io::stdout).expect("subscriber");
    tracing::subscriber::with_default(subscriber, || {
        for sample in INPUTS {
            emit_own_sample(sample);
            emit_foreign_sample(sample);
        }
        tracing::info!(
            listener = "public",
            status = 200,
            request_id = "550e8400-e29b-41d4-a716-446655440000",
            "listening"
        );
    });
}

#[test]
fn log_canary_real_process_stdout_and_stderr_have_nonzero_safe_events() {
    let result = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "telemetry::canary::stdout_child",
            "--nocapture",
            "--quiet",
            "--test-threads=1",
        ])
        .env("METRILARK_LOG_CANARY", "child")
        .output()
        .expect("child");
    let stdout = String::from_utf8(result.stdout).expect("stdout");
    let stderr = String::from_utf8(result.stderr).expect("stderr");
    assert!(result.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let captured: Vec<Value> = stdout
        .lines()
        .filter_map(|line| {
            line.find('{')
                .map(|start| serde_json::from_str(&line[start..]).expect("stdout JSON"))
        })
        .collect();
    // Each own sample is four events: a callsite holds at most 32 fields.
    assert_eq!(captured.len(), 4 * 7 + 196 + 1, "{stdout}");
    let foreign: Vec<_> = captured
        .iter()
        .filter(|event| {
            event["target"]
                .as_str()
                .is_some_and(|target| !target.starts_with("metrilark_"))
        })
        .collect();
    assert_eq!(foreign.len(), 196);
    assert!(
        foreign
            .iter()
            .all(|event| event.as_object().expect("object").len() == 2)
    );
    let control: Vec<_> = captured
        .iter()
        .filter(|event| event["message"] == "listening")
        .collect();
    assert_eq!(control.len(), 1);
    assert_eq!(control[0]["listener"], "public");
    assert_eq!(control[0]["status"], 200);
    assert_eq!(
        control[0]["request_id"],
        "550e8400-e29b-41d4-a716-446655440000"
    );
    for sample in INPUTS {
        assert!(
            !stdout.contains(sample) && !stderr.contains(sample),
            "{stdout}\n{stderr}"
        );
    }
    for secret in ["canary_password", "canary_user"] {
        assert!(!stdout.contains(secret) && !stderr.contains(secret));
    }
    eprintln!(
        "log-canary: real process stdout events=225 foreign=196 own-negative=7 positive=1 stderr-bytes=0"
    );
}

fn emit_own_sample(sample: &str) {
    tracing::warn!(
        request_id = sample,
        event_id = sample,
        project_id = sample,
        environment_id = sample,
        source_class = sample,
        code = sample,
        size_bytes = sample,
        duration_ms = sample,
        route = sample,
        method = sample,
        status = sample,
        latency = sample,
        service = sample,
        version = sample,
        sqlstate = sample,
        dropped_routes = sample,
        listener = sample,
        dependency = sample,
        timeout_ms = sample,
        location = sample,
        build = sample,
        message = sample,
        error = sample,
        panic = sample,
        reason = sample
    );
    // A callsite holds at most 32 fields: the journal-guard keys (4-08 S5)
    // go in a second event of the same sample.
    tracing::warn!(
        guard_cause = sample,
        guard_decision = sample,
        guard_value = sample,
        guard_role = sample,
        guard_step = sample,
        guard_signal = sample,
        guard_from_lsn = sample,
        guard_to_lsn = sample,
        guard_caught_up_lsn = sample,
        guard_pid = sample,
        guard_rows = sample,
        guard_tick_ms = sample,
        guard_entry_ms = sample,
        guard_syncrep_entry_ms = sample,
        guard_return_streak_ms = sample,
        guard_return_spacing_ms = sample,
        guard_reaper_xact_ms = sample,
        guard_sampler_xact_ms = sample
    );
    // The journal task keys (4-08 S6) go in a third.
    tracing::warn!(
        sampler_cycle_ms = sample,
        sampler_key_refresh_ms = sample,
        sampler_closed_key_ms = sample,
        sampler_audit_ms = sample,
        sampler_cycle_rows = sample,
        sampler_cycle_bytes = sample,
        sampler_skipped = sample,
        sampler_reported = sample,
        sampler_organizations = sample,
        sampler_cycles = sample,
        sampler_permille = sample,
        sampler_step = sample,
        sampler_direction = sample,
        sampler_source = sample,
        sampler_kind = sample,
        sampler_signal = sample,
        sampler_invariant = sample,
        journal_runtime_task = sample,
        journal_runtime_step = sample,
        journal_runtime_seconds = sample,
        cleanup_age_seconds = sample,
        cleanup_hour_us = sample
    );
    // The deletion runner keys (stage 5, P2) go in a fourth.
    tracing::warn!(
        deletion_job_id = sample,
        deletion_kind = sample,
        deletion_attempts = sample
    );
}

fn emit_foreign_sample(sample: &str) {
    foreign_events!("sqlx", sample);
    foreign_events!("sqlx::query", sample);
    foreign_events!("hyper", sample);
    foreign_events!("hyper::client", sample);
    foreign_events!("h2", sample);
    foreign_events!("h2::codec", sample);
    foreign_events!("tower_http", sample);
    foreign_events!("tower_http::trace", sample);
    foreign_events!("reqwest", sample);
    foreign_events!("reqwest::client", sample);
    foreign_events!("rustls", sample);
    foreign_events!("rustls::conn", sample);
    foreign_events!("lettre", sample);
    foreign_events!("lettre::smtp", sample);
}
