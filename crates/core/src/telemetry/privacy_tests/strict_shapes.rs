//! Values with a strict shape skip the text scan; this proves the scan would
//! have left every such value unchanged, so skipping it hides nothing.

use super::*;

const HEX: &[u8] = b"0123456789abcdefABCDEF";
const TYPE_ID_TAIL: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Deterministic xorshift, so a failure reproduces exactly.
struct Sequence(u64);

impl Sequence {
    fn pick(&mut self, alphabet: &[u8]) -> char {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        char::from(alphabet[(self.0 % alphabet.len() as u64) as usize])
    }
}

fn uuid_sample(sequence: &mut Sequence) -> String {
    [8, 4, 4, 4, 12]
        .iter()
        .map(|&length| (0..length).map(|_| sequence.pick(HEX)).collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

fn type_id_sample(sequence: &mut Sequence) -> String {
    let head = sequence.pick(b"01234567");
    let tail: String = (0..25).map(|_| sequence.pick(TYPE_ID_TAIL)).collect();
    format!("prj_{head}{tail}")
}

#[test]
fn strict_shapes_are_never_changed_by_the_text_scan() {
    let mut sequence = Sequence(0x9e37_79b9_7f4a_7c15);
    let mut samples: Vec<(&str, String)> = Vec::new();
    for _ in 0..5_000 {
        let uuid = uuid_sample(&mut sequence);
        samples.push(("request_id", uuid.clone()));
        samples.push(("project_id", uuid.clone()));
        samples.push(("environment_id", uuid.clone()));
        samples.push(("event_id", uuid.to_ascii_lowercase()));
        samples.push(("project_id", type_id_sample(&mut sequence)));
    }
    // Fixed extremes: a narrow future rule (a run of digits, say) would
    // hardly ever meet a random sample.
    for uuid in [
        "12345678-1234-1234-1234-123456789012",
        "00000000-0000-0000-0000-000000000000",
        "ffffffff-ffff-ffff-ffff-ffffffffffff",
        "FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF",
    ] {
        samples.push(("request_id", uuid.to_owned()));
        samples.push(("environment_id", uuid.to_owned()));
        samples.push(("project_id", uuid.to_owned()));
        samples.push(("event_id", uuid.to_ascii_lowercase()));
    }
    for type_id in [
        "prj_00000000000000000000000000",
        "prj_7zzzzzzzzzzzzzzzzzzzzzzzzz",
        "prj_01234567890123456789012345",
    ] {
        samples.push(("project_id", type_id.to_owned()));
    }
    for word in ["production", "staging"] {
        samples.push(("environment_id", word.to_owned()));
    }
    for state in ["00000", "P0001", "42501", "28P01", "ZZZZZ"] {
        samples.push(("sqlstate", state.to_owned()));
    }
    for lsn in [
        "0/0",
        "0/3000060",
        "1/A",
        "FFFFFFFF/FFFFFFFF",
        "C0A80001/7F000001",
    ] {
        for key in ["guard_from_lsn", "guard_to_lsn", "guard_caught_up_lsn"] {
            samples.push((key, lsn.to_owned()));
        }
    }
    for signal in ["SIGTERM", "SIGINT"] {
        samples.push(("guard_signal", signal.to_owned()));
    }
    for message in catalog::MESSAGES {
        samples.push(("message", (*message).to_owned()));
    }
    let mut failures = Vec::new();
    for (key, value) in &samples {
        if redact::strict_shape(key, value) != Some(true) {
            failures.push(format!("{key}: sample is not a strict shape: {value}"));
        }
        if redact::redact_text(value) != value.as_str() {
            failures.push(format!("{key}: the scan would change {value}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn strict_keys_still_reject_values_of_another_shape() {
    let output = capture(LogFormat::Json, || {
        tracing::info!(
            sqlstate = "28P01",
            version = 202611130001i64,
            dropped_routes = 2u64,
            "listening"
        );
    });
    let event: Value = serde_json::from_str(output.trim()).expect("one event");
    assert_eq!(event["sqlstate"], "28P01");
    assert_eq!(event["version"], 202611130001i64);
    assert_eq!(event["dropped_routes"], 2);
    for invalid in ["28p01", "2800", "280001", "P0001\n", "a@b.c"] {
        let line = json!({"sqlstate": invalid, "dropped_routes": "2"}).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe["sqlstate"], redact::REDACTED);
        assert_eq!(safe["dropped_routes"], redact::REDACTED);
    }
    for (key, value) in [
        ("request_id", "203.0.113.42"),
        ("event_id", "550E8400-E29B-41D4-A716-446655440000"),
        ("project_id", "mlk_prod_sk_canary"),
        ("environment_id", "canary@example.org"),
        ("message", "listening on 203.0.113.42"),
        ("sqlstate", "28p01"),
    ] {
        let output = capture(LogFormat::Json, || match key {
            "request_id" => tracing::info!(request_id = value, "listening"),
            "event_id" => tracing::info!(event_id = value, "listening"),
            "project_id" => tracing::info!(project_id = value, "listening"),
            "environment_id" => tracing::info!(environment_id = value, "listening"),
            "sqlstate" => tracing::info!(sqlstate = value, "listening"),
            _ => tracing::info!(message = value),
        });
        assert!(!output.contains(value), "{key}: {output}");
        let line = json!({ key: value }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe[key], redact::REDACTED, "{key}: {safe}");
    }
}

#[test]
fn guard_positions_signals_and_numbers_reject_other_shapes() {
    for (key, value) in [
        ("guard_from_lsn", "0/3000a60"),
        ("guard_to_lsn", "/1"),
        ("guard_caught_up_lsn", "123456789/0"),
        ("guard_to_lsn", "0/1/2"),
        ("guard_from_lsn", "192.0.2.17/32"),
        ("guard_signal", "SIGKILL"),
        ("guard_signal", "sigterm"),
        ("guard_pid", "12"),
        ("guard_rows", "canary@example.org"),
        ("guard_tick_ms", "1000"),
    ] {
        let line = json!({ key: value }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe[key], redact::REDACTED, "{key}={value}");
    }
    let line = json!({"guard_pid": 4242, "guard_rows": 3, "guard_to_lsn": "1/A", "guard_signal": "SIGINT"}).to_string();
    let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
    assert_eq!(
        (
            &safe["guard_pid"],
            &safe["guard_rows"],
            &safe["guard_to_lsn"],
            &safe["guard_signal"]
        ),
        (&json!(4242), &json!(3), &json!("1/A"), &json!("SIGINT"))
    );
}

#[test]
fn journal_task_numbers_and_codes_reject_other_shapes() {
    let numbers = [
        "sampler_cycle_ms",
        "sampler_cycle_bytes",
        "sampler_skipped",
        "sampler_permille",
        "journal_runtime_seconds",
        "cleanup_age_seconds",
        "cleanup_hour_us",
    ];
    let codes = [
        "sampler_step",
        "sampler_direction",
        "sampler_source",
        "sampler_kind",
        "sampler_signal",
        "journal_runtime_task",
        "journal_runtime_step",
    ];
    for key in numbers {
        for value in ["12", "canary@example.org"] {
            let line = json!({ key: value }).to_string();
            let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
            assert_eq!(safe[key], redact::REDACTED, "{key}={value}");
        }
        let line = json!({ key: 4242 }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe[key], 4242, "{key}");
    }
    for key in codes {
        for value in [
            "canary@example.org",
            "Session_User",
            "driver error",
            "192.0.2.17",
        ] {
            let line = json!({ key: value }).to_string();
            let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
            assert_eq!(safe[key], redact::REDACTED, "{key}={value}");
        }
        let line = json!({ key: 7 }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe[key], redact::REDACTED, "{key}: a number");
        let line = json!({ key: "journal_cleanup" }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe[key], "journal_cleanup", "{key}");
    }
    for value in [
        "canary@example.org",
        "Session User",
        "time-zone",
        "_leading",
        "statement_timeout1",
        "192.0.2.17",
    ] {
        let line = json!({ "sampler_invariant": value }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe["sampler_invariant"], redact::REDACTED, "{value}");
    }
    for value in [
        "TimeZone",
        "DateStyle",
        "idle_in_transaction_session_timeout",
    ] {
        let line = json!({ "sampler_invariant": value }).to_string();
        let safe: Value = serde_json::from_str(&redact::redact_json_line(&line)).expect("json");
        assert_eq!(safe["sampler_invariant"], value);
    }
}
