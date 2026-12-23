use super::SamplerEvent;
use crate::budget_sampler::audit::AuditKind;
use crate::budget_sampler::config::SamplerTimings;
use crate::budget_sampler::types::AwaitReason;
use crate::budget_sampler::volume::FreeSource;
use crate::test_log::{keys, logged};
use metrilark_core::telemetry::catalog;
use serde_json::{Value, json};

fn logged_events(events: &[SamplerEvent]) -> (Vec<Value>, String) {
    logged(|| events.iter().for_each(SamplerEvent::log))
}

fn every_event() -> Vec<SamplerEvent> {
    vec![
        SamplerEvent::Started {
            timings: SamplerTimings::PRODUCTION,
            cycle_rows: 20_000,
            cycle_bytes: 1,
        },
        SamplerEvent::LeaderAcquired,
        SamplerEvent::QuotaMirrorFlushed { skipped: 7 },
        SamplerEvent::QuotaMirrorFailed { reason: "timeout" },
        SamplerEvent::QuotaAnomalyChecked { reported: 2 },
        SamplerEvent::QuotaAnomalyFailed { reason: "database" },
        SamplerEvent::QuotaAnomalyGroupSkipped { reason: "overflow" },
        SamplerEvent::QuotaRetentionFailed { reason: "database" },
        SamplerEvent::SeedWaitingTooLong,
        SamplerEvent::QuotaWindowsUnavailable { reason: "database" },
        SamplerEvent::LeaderLost { step: "cycle" },
        SamplerEvent::CursorInitialized,
        SamplerEvent::RecountDone {
            organizations: 3,
            direction: "add",
        },
        SamplerEvent::AwaitingSeed {
            reason: AwaitReason::ForeignCursorOrigin,
        },
        SamplerEvent::Closed,
        SamplerEvent::CasConflict,
        SamplerEvent::CatchUp {
            cycles: 4,
            drained: true,
        },
        SamplerEvent::CatchUp {
            cycles: 9,
            drained: false,
        },
        SamplerEvent::FreeSource {
            source: FreeSource::None,
        },
        SamplerEvent::FreeSource {
            source: FreeSource::Estimate,
        },
        SamplerEvent::FreeSource {
            source: FreeSource::Guard,
        },
        SamplerEvent::SizeMismatch {
            kind: AuditKind::Keys,
            permille: 312,
        },
        SamplerEvent::StepFailed {
            step: "cycle",
            sqlstate: Some("22003".into()),
        },
        SamplerEvent::Stopping { signal: "shutdown" },
        SamplerEvent::Exit {
            code: "budget_sampler_session_invariant",
            invariant: Some("session_user"),
        },
    ]
}

#[test]
fn every_event_is_a_catalog_message_with_its_code_and_level() {
    let events = every_event();
    let (lines, text) = logged_events(&events);
    assert_eq!(lines.len(), events.len(), "{text}");
    let mut codes = std::collections::BTreeSet::new();
    for (event, line) in events.iter().zip(&lines) {
        let message = line["message"].as_str().expect("message");
        assert!(catalog::approved(message), "{line}");
        assert_eq!(line["code"], event.code(), "{line}");
        assert!(event.code().starts_with("budget_sampler_"), "{line}");
        assert_eq!(line["level"], event.level().to_ascii_uppercase(), "{line}");
        assert_eq!(
            line["target"], "metrilark_ingestion::budget_sampler::events",
            "{line}"
        );
        codes.insert(event.code());
    }
    assert_eq!(codes.len(), 22, "every closed budget_sampler_* code");
    assert!(!text.contains("[redacted]"), "{text}");
}

#[test]
fn every_line_is_flat_json_with_static_values() {
    let (lines, _) = logged_events(&every_event());
    let started = &lines[0];
    for (key, value) in [
        ("sampler_cycle_ms", 5000),
        ("sampler_key_refresh_ms", 45_000),
        ("sampler_cycle_rows", 20_000),
        ("sampler_cycle_bytes", 1),
    ] {
        assert_eq!(started[key], value, "{key}: {started}");
    }
    assert!(started["sampler_closed_key_ms"].is_u64(), "{started}");
    assert!(started["sampler_audit_ms"].is_u64(), "{started}");
    let field = |index: usize, key: &str| lines[index][key].clone();
    assert_eq!(field(2, "sampler_skipped"), 7);
    assert_eq!(field(3, "reason"), "timeout");
    assert_eq!(field(4, "sampler_reported"), 2);
    assert_eq!(field(6, "reason"), "overflow");
    assert_eq!(field(9, "reason"), "database");
    assert_eq!(field(10, "sampler_step"), "cycle");
    assert_eq!(
        (
            field(12, "sampler_organizations"),
            field(12, "sampler_direction")
        ),
        (json!(3), json!("add"))
    );
    assert_eq!(field(13, "reason"), "foreign_cursor_origin");
    assert_eq!(
        (field(16, "sampler_cycles"), field(16, "sampler_drained")),
        (json!(4), json!(true))
    );
    assert_eq!(
        (field(17, "sampler_cycles"), field(17, "sampler_drained")),
        (json!(9), json!(false))
    );
    assert_eq!(field(18, "sampler_source"), "none");
    assert_eq!(field(19, "sampler_source"), "estimate");
    assert_eq!(field(20, "sampler_source"), "guard");
    assert_eq!(
        (field(22, "sampler_step"), field(22, "sqlstate")),
        (json!("cycle"), json!("22003"))
    );
    assert_eq!(field(23, "sampler_signal"), "shutdown");
    assert_eq!(
        (field(24, "reason"), field(24, "sampler_invariant")),
        (
            json!("budget_sampler_session_invariant"),
            json!("session_user")
        )
    );
    assert_eq!(
        keys(&lines[21]),
        ["code", "message", "sampler_kind", "sampler_permille"]
    );
    assert_eq!(
        (field(21, "sampler_kind"), field(21, "sampler_permille")),
        (json!("keys"), json!(312))
    );
    assert_eq!(keys(&lines[1]), ["code", "message"]);
    assert_eq!(keys(&lines[9]), ["code", "message", "reason"]);
}

#[test]
fn size_mismatch_is_a_closed_line_without_data() {
    let (lines, _) = logged_events(&[SamplerEvent::SizeMismatch {
        kind: AuditKind::Journal,
        permille: 201,
    }]);
    assert_eq!(lines[0]["level"], "WARN");
    assert_eq!(lines[0]["sampler_kind"], "journal");
    assert_eq!(lines[0]["sampler_permille"], 201);
}

#[test]
fn a_driver_text_never_reaches_a_line() {
    let (lines, text) = logged_events(&[SamplerEvent::StepFailed {
        step: "cycle",
        sqlstate: Some("password=x\"}".into()),
    }]);
    assert!(!text.contains("password"), "{text}");
    assert_eq!(keys(&lines[0]), ["code", "message", "sampler_step"]);
    assert_eq!(lines[0]["level"], "ERROR");
}

#[test]
fn exit_names_a_closed_session_invariant_without_driver_text() {
    let names: Vec<_> = crate::budget_sampler::leader::SESSION_CHECKS
        .iter()
        .map(|(name, _)| *name)
        .chain([crate::budget_sampler::leader::RECOUNT_TIMEOUTS])
        .collect();
    let exits: Vec<_> = names
        .iter()
        .map(|name| SamplerEvent::Exit {
            code: "budget_sampler_session_invariant",
            invariant: Some(*name),
        })
        .collect();
    let (lines, _) = logged_events(&exits);
    for (name, line) in names.iter().zip(&lines) {
        assert_eq!(line["sampler_invariant"], *name, "{line}");
    }
    let (lines, text) = logged_events(&[SamplerEvent::Exit {
        code: "budget_sampler_session_invariant",
        invariant: Some("driver secret"),
    }]);
    assert!(!text.contains("driver secret"), "{text}");
    assert_eq!(keys(&lines[0]), ["code", "message", "reason"]);
}
