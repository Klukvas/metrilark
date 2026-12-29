//! What would leave the host, read from the serialised envelopes. Nothing
//! here reaches the internet.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sentry::{Envelope, Transport};
use serde_json::{Value, json};

use super::event::Origin;
use super::throttle::MAX_EVENTS_PER_WINDOW;
use super::{
    Delivery, ErrorReporter, SHUTDOWN_FLUSH_TIMEOUT, check_origin, environment_label,
    log_check_event,
};
use crate::config::{EnvSource, ReportingSettings};
use crate::deploy::DeployEnv;
use crate::telemetry::routes;
use crate::telemetry::samples::{Captured, SECRETS};
use crate::telemetry::{LogFormat, build_subscriber, catch_unwind_logged, install_panic_hook};

/// Keeps every envelope as the bytes the HTTP transport would post.
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl Transport for Recorder {
    fn send_envelope(&self, envelope: Envelope) {
        let mut body = Vec::new();
        envelope.to_writer(&mut body).expect("serialisable");
        let text = String::from_utf8(body).expect("utf-8");
        self.0.lock().expect("recorder").push(text);
    }
}

fn origin() -> Origin {
    Origin {
        service: "api",
        release: "metrilark@0.0.0".to_owned(),
        environment: "test",
    }
}

/// Runs `log` under the production subscriber; returns what would be sent.
fn sent(log: impl FnOnce()) -> Vec<String> {
    let recorder = Arc::new(Recorder::default());
    let reporter = ErrorReporter::with_transport(recorder.clone(), origin());
    let (reader, publisher) = routes::registry();
    publisher.publish(["/reports/{id}"]).expect("first");
    let subscriber = build_subscriber(
        LogFormat::Json,
        Some("trace"),
        Captured::default(),
        reader,
        Some(reporter),
    )
    .expect("valid");
    tracing::subscriber::with_default(subscriber, log);
    recorder.0.lock().expect("recorder").clone()
}

/// The event is the last line of an envelope.
fn event(envelope: &str) -> Value {
    serde_json::from_str(envelope.trim_end().lines().last().expect("lines")).expect("json")
}

#[test]
fn canary_secrets_never_enter_an_envelope() {
    for (kind, text, secret) in SECRETS {
        let envelopes = sent(|| {
            tracing::error!("message {text}");
            tracing::error!(
                code = *text,
                error = *text,
                location = *text,
                sqlstate = *text,
                route = *text,
                method = *text,
                status = *text,
                service = *text,
                reason = *text,
                payload = *text,
                "auth database error"
            );
            tracing::info_span!("http_request", route = *text, method = *text)
                .in_scope(|| tracing::error!(uri = *text, "request completed"));
        });
        assert_eq!(envelopes.len(), 3, "{kind}");
        for envelope in &envelopes {
            assert!(!envelope.contains(secret), "{kind} leaked: {envelope}");
        }
    }
}

#[test]
fn an_event_carries_the_allow_list_and_nothing_else() {
    const ID: &str = "550e8400-e29b-41d4-a716-446655440000";
    let envelopes = sent(|| {
        tracing::info_span!(
            "http_request",
            route = "/reports/{id}",
            method = "GET",
            request_id = ID
        )
        .in_scope(|| {
            tracing::error!(
                code = "auth_db",
                error = "invalid_type:/properties/[key]",
                sqlstate = "23505",
                status = 500,
                request_id = ID,
                event_id = ID,
                project_id = ID,
                environment_id = ID,
                "auth database error"
            );
        });
    });
    assert_eq!(envelopes.len(), 1);
    assert!(!envelopes[0].contains(ID), "{}", envelopes[0]);
    let mut sent = event(&envelopes[0]);
    let fields = sent.as_object_mut().expect("object");
    for generated in ["event_id", "timestamp"] {
        assert!(fields.remove(generated).is_some(), "{generated}");
    }
    // No `level`: `error` is the protocol default and is not written.
    assert_eq!(
        sent,
        json!({
            "logger": "metrilark_core::telemetry::error_report::tests",
            "message": "auth database error",
            "platform": "native",
            "release": "metrilark@0.0.0",
            "environment": "test",
            "fingerprint": ["auth database error", "auth_db", ""],
            "tags": {
                "service": "api",
                "code": "auth_db",
                "error_code": "invalid_type",
                "sqlstate": "23505",
                "route": "/reports/{id}",
                "method": "GET",
                "status": "500",
            },
        })
    );
}

#[test]
fn only_our_own_errors_are_sent() {
    let envelopes = sent(|| {
        tracing::warn!("request completed");
        tracing::info!("listening");
        tracing::error!(target: "hyper", "auth database error");
        tracing::error!(target: "ureq", "auth database error");
    });
    assert!(envelopes.is_empty(), "{envelopes:?}");
}

#[test]
fn a_flood_of_one_error_is_capped() {
    let envelopes = sent(|| {
        for _ in 0..1000 {
            tracing::error!(code = "auth_db", "auth database error");
        }
        tracing::error!(code = "other", "auth database error");
    });
    assert_eq!(envelopes.len(), MAX_EVENTS_PER_WINDOW as usize + 1);
}

#[test]
fn an_unset_environment_is_not_called_development() {
    assert_eq!(environment_label(None), "unset");
    assert_eq!(environment_label(Some(DeployEnv::Production)), "production");
}

/// The panic hook and the global subscriber are process state: a child.
#[test]
fn panic_report_child() {
    if std::env::var("METRILARK_REPORTED_PANIC_CANARY").is_err() {
        return;
    }
    install_panic_hook();
    let recorder = Arc::new(Recorder::default());
    let reporter = ErrorReporter::with_transport(recorder.clone(), origin());
    let subscriber = build_subscriber(
        LogFormat::Json,
        Some("info"),
        Captured::default(),
        routes::RouteReader::default(),
        Some(reporter),
    )
    .expect("subscriber");
    tracing::subscriber::set_global_default(subscriber).expect("first subscriber");
    assert!(std::panic::catch_unwind(|| panic!("canary_reported_payload")).is_err());
    let caught = catch_unwind_logged("mapping_panic_caught", || panic!("canary_caught_payload"));
    assert!(caught.is_err());
    for envelope in recorder.0.lock().expect("recorder").iter() {
        let event = envelope.trim_end().lines().last().expect("event");
        writeln!(std::io::stdout(), "sent {event}").expect("stdout");
    }
}

#[test]
fn an_uncaught_panic_is_reported_as_a_location_only() {
    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "telemetry::error_report::tests::panic_report_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("METRILARK_REPORTED_PANIC_CANARY", "1")
        .output()
        .expect("isolated child");
    let stdout = String::from_utf8(output.stdout).expect("stdout");
    assert!(output.status.success(), "{stdout}");
    let events: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.split_once("sent {").map(|(_, rest)| rest))
        .collect();
    assert_eq!(events.len(), 1, "the caught panic is a warning: {stdout}");
    let event: Value = serde_json::from_str(&format!("{{{}", events[0])).expect("json");
    assert_eq!(event["message"], "panic");
    let location = event["tags"]["location"].as_str().expect("location");
    assert!(location.starts_with("tests.rs:"), "{location}");
    assert!(!stdout.contains("canary_"), "{stdout}");
}

/// A receiver that accepts connections into its backlog and never answers.
#[test]
fn an_unreachable_receiver_blocks_neither_reports_nor_shutdown() {
    let silent = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let port = silent.local_addr().expect("address").port();
    let dsn = format!("https://public@127.0.0.1:{port}/1")
        .parse()
        .expect("dsn");
    let reporter = ErrorReporter::over_http(dsn, origin()).expect("transport");

    let started = Instant::now();
    // Distinct codes get past the cap and overfill the queue.
    for index in 0..200 {
        reporter.report(&json!({ "message": "panic", "code": format!("c{index}") }));
    }
    assert!(started.elapsed() < Duration::from_secs(1), "report blocked");

    let started = Instant::now();
    assert!(!reporter.flush(SHUTDOWN_FLUSH_TIMEOUT));
    assert!(started.elapsed() < SHUTDOWN_FLUSH_TIMEOUT + Duration::from_secs(1));
    // Dropping the transport would join its thread; production never does
    // (the subscriber holds it until exit), so neither does this test.
    std::mem::forget(reporter);
}

/// Answers one request with `status` and returns the body it was sent.
fn receiver(status: &'static str) -> (u16, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let port = listener.local_addr().expect("address").port();
    let served = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("one connection");
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("header");
            let line = line.trim_end().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().expect("length");
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).expect("body");
        write!(
            reader.get_mut(),
            "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        )
        .expect("answer");
        String::from_utf8(body).expect("utf-8")
    });
    (port, served)
}

/// Sends the check event to a local receiver over the real transport.
fn checked(status: &'static str) -> (Delivery, String) {
    let (port, served) = receiver(status);
    // Plain http only here: the settings accept nothing but https.
    let dsn = format!("http://public@127.0.0.1:{port}/1")
        .parse()
        .expect("dsn");
    let reporter = ErrorReporter::over_http(dsn, origin()).expect("transport");
    let subscriber = build_subscriber(
        LogFormat::Json,
        Some("info"),
        Captured::default(),
        routes::RouteReader::default(),
        Some(reporter.clone()),
    )
    .expect("valid");
    tracing::subscriber::with_default(subscriber, log_check_event);
    let delivery = reporter.delivery();
    (delivery, served.join().expect("receiver"))
}

#[test]
fn the_check_event_is_one_allow_listed_event_the_receiver_accepted() {
    let (delivery, body) = checked("200 OK");
    assert_eq!(delivery, Delivery::Accepted);
    assert_eq!(body.matches("\"type\":\"event\"").count(), 1, "{body}");
    let mut sent = event(&body);
    let fields = sent.as_object_mut().expect("object");
    for generated in ["event_id", "timestamp"] {
        assert!(fields.remove(generated).is_some(), "{generated}");
    }
    assert_eq!(
        sent,
        json!({
            "logger": "metrilark_core::telemetry::error_report",
            "message": "error reporting check event",
            "platform": "native",
            "release": "metrilark@0.0.0",
            "environment": "test",
            "fingerprint": ["error reporting check event", "sentry_check", ""],
            "tags": { "service": "api", "code": "sentry_check" },
        })
    );
}

#[test]
fn a_report_the_receiver_refuses_is_not_called_delivered() {
    let (delivery, _) = checked("403 Forbidden");
    assert_eq!(delivery, Delivery::Refused(403));
}

#[test]
fn the_check_event_names_the_cli_and_the_configured_release_and_environment() {
    let environment = [
        ("METRILARK__ENV", "production"),
        ("METRILARK__SENTRY__RELEASE", "metrilark@abc123"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let settings = ReportingSettings::load_from(EnvSource::Map(environment.into())).expect("valid");
    let recorder = Arc::new(Recorder::default());
    let reporter =
        ErrorReporter::with_transport(recorder.clone(), check_origin(&settings, "0.0.0"));
    let subscriber = build_subscriber(
        LogFormat::Json,
        Some("error"),
        Captured::default(),
        routes::RouteReader::default(),
        Some(reporter),
    )
    .expect("valid");
    tracing::subscriber::with_default(subscriber, log_check_event);
    let envelopes = recorder.0.lock().expect("recorder");
    assert_eq!(envelopes.len(), 1);
    let sent = event(&envelopes[0]);
    assert_eq!(sent["tags"]["service"], "cli");
    assert_eq!(sent["release"], "metrilark@abc123");
    assert_eq!(sent["environment"], "production");
}
