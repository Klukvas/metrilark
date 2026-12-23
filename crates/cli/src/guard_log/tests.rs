use super::log;
use metrilark_core::telemetry::{self, LogFormat, catalog};
use metrilark_ingestion::journal_guard::{GuardEvent, GuardTimings};
use serde_json::{Value, json};
use std::io;
use std::sync::{Arc, Mutex};

/// What the production writer would put on stdout.
#[derive(Default)]
struct Captured(Mutex<Vec<u8>>);

impl io::Write for &Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Each event under the production JSON subscriber, one parsed line each.
fn logged(events: &[GuardEvent]) -> (Vec<Value>, String) {
    let sink = Arc::new(Captured::default());
    let subscriber =
        telemetry::subscriber(LogFormat::Json, Some("info"), Arc::clone(&sink)).expect("valid");
    tracing::subscriber::with_default(subscriber, || events.iter().for_each(log));
    let text = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    let lines = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect();
    (lines, text)
}

fn every_event() -> Vec<GuardEvent> {
    vec![
        GuardEvent::Started {
            timings: GuardTimings::PRODUCTION,
        },
        GuardEvent::AllowDegraded { value: "on" },
        GuardEvent::AllowDegraded { value: "invalid" },
        GuardEvent::Reconciled {
            decision: "continue_degraded",
        },
        GuardEvent::StandbyNode,
        GuardEvent::PrimaryNode,
        GuardEvent::Degraded {
            cause: "no_sync_standby",
            from_lsn: Some(0x0300_0060),
        },
        GuardEvent::DegradeForbidden {
            cause: "syncrep_wait",
        },
        GuardEvent::RestoredSynchronous,
        GuardEvent::ReturnStarted,
        GuardEvent::ReturnLsn {
            to_lsn: (1 << 32) | 0xA,
        },
        GuardEvent::ReturnAborted {
            cause: "no_sync_standby",
        },
        GuardEvent::Synchronous {
            to_lsn: 0x0300_0060,
            caught_up_lsn: 0x0300_0070,
        },
        GuardEvent::Terminated {
            pid: 4242,
            role: "ingest_writer",
        },
        GuardEvent::RetentionDeleted { rows: 3 },
        GuardEvent::StepFailed {
            step: "observe",
            sqlstate: Some("57P01".into()),
        },
        GuardEvent::Stopping { signal: "SIGTERM" },
        GuardEvent::Exit {
            code: "journal_guard_unknown_standby_names",
        },
    ]
}

#[test]
fn every_event_is_a_catalog_message_with_its_code_and_level() {
    let events = every_event();
    let (lines, _) = logged(&events);
    assert_eq!(lines.len(), events.len());
    let mut codes = std::collections::BTreeSet::new();
    for (event, line) in events.iter().zip(&lines) {
        let message = line["message"].as_str().expect("message");
        assert!(catalog::approved(message), "{line}");
        assert_eq!(line["code"], event.code(), "{line}");
        assert_eq!(line["level"], event.level().to_ascii_uppercase(), "{line}");
        assert_eq!(line["target"], "metrilark_cli::journal_guard", "{line}");
        codes.insert(event.code());
    }
    assert_eq!(codes.len(), 17, "every closed journal_guard_* code");
}

#[test]
fn fields_keep_their_names_and_values() {
    let (lines, text) = logged(&every_event());
    let field = |index: usize, key: &str| lines[index][key].clone();
    let started = &lines[0];
    for (key, millis) in [
        ("guard_tick_ms", 1000),
        ("guard_entry_ms", 10_000),
        ("guard_syncrep_entry_ms", 10_000),
        ("guard_return_streak_ms", 60_000),
        ("guard_return_spacing_ms", 300_000),
        ("guard_reaper_xact_ms", 20_000),
        ("guard_sampler_xact_ms", 660_000),
    ] {
        assert_eq!(started[key], millis, "{key}: {started}");
    }
    assert_eq!(field(1, "guard_value"), "on");
    assert_eq!(field(2, "guard_value"), "invalid");
    assert_eq!(field(3, "guard_decision"), "continue_degraded");
    assert_eq!(
        (field(6, "guard_cause"), field(6, "guard_from_lsn")),
        (json!("no_sync_standby"), json!("0/3000060"))
    );
    assert_eq!(field(7, "guard_cause"), "syncrep_wait");
    assert_eq!(field(10, "guard_to_lsn"), "1/A");
    assert_eq!(field(11, "guard_cause"), "no_sync_standby");
    assert_eq!(
        (field(12, "guard_to_lsn"), field(12, "guard_caught_up_lsn")),
        (json!("0/3000060"), json!("0/3000070"))
    );
    assert_eq!(
        (field(13, "guard_pid"), field(13, "guard_role")),
        (json!(4242), json!("ingest_writer"))
    );
    assert_eq!(field(14, "guard_rows"), 3);
    assert_eq!(
        (field(15, "guard_step"), field(15, "sqlstate")),
        (json!("observe"), json!("57P01"))
    );
    assert_eq!(field(16, "guard_signal"), "SIGTERM");
    assert_eq!(field(17, "reason"), "journal_guard_unknown_standby_names");
    assert!(!text.contains("[redacted]"), "{text}");
}

#[test]
fn an_unknown_position_is_left_out() {
    let (lines, _) = logged(&[GuardEvent::Degraded {
        cause: "unlogged_at_start",
        from_lsn: None,
    }]);
    assert_eq!(lines[0]["guard_cause"], "unlogged_at_start");
    assert!(lines[0].get("guard_from_lsn").is_none(), "{}", lines[0]);
}

#[test]
fn a_driver_text_never_reaches_a_line() {
    let (lines, text) = logged(&[GuardEvent::StepFailed {
        step: "observe",
        sqlstate: Some("password=secret".into()),
    }]);
    assert!(!text.contains("secret"), "{text}");
    assert_eq!(lines[0]["guard_step"], "observe");
    assert!(lines[0].get("sqlstate").is_none(), "{text}");
}
