//! `metrilark sentry check` at the process boundary: no database settings, no
//! part of the DSN in any output, and a non-zero exit unless delivered.
use std::net::TcpListener;
use std::process::{Command, Output};

const DSN: &str = "METRILARK__SENTRY__DSN";
const KEY: &str = "dsnkeycanary";

fn check(overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(["sentry", "check"])
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

fn text(output: &Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text
}

#[test]
fn off_sends_nothing_and_succeeds() {
    for environment in [vec![], vec![(DSN, "off")]] {
        let result = check(&environment);
        assert!(result.status.success(), "{}", text(&result));
        assert_eq!(
            result.stdout,
            b"error reporting is off (sentry.dsn = off): nothing sent\n"
        );
        assert!(result.stderr.is_empty());
    }
}

#[test]
fn a_refused_host_fails_without_quoting_the_dsn() {
    let dsn = format!("https://{KEY}@o0.ingest.us.sentry.io/424242");
    let result = check(&[(DSN, &dsn)]);
    let text = text(&result);
    assert!(!result.status.success(), "{text}");
    assert!(text.contains("must be in the EU region"), "{text}");
    for part in [KEY, "o0.ingest", "424242"] {
        assert!(!text.contains(part), "{text}");
    }
}

#[test]
fn a_receiver_that_never_answers_is_a_failure_without_the_dsn() {
    let silent = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let port = silent.local_addr().expect("address").port().to_string();
    let dsn = format!("https://{KEY}@127.0.0.1:{port}/424242");
    // A log filter must not keep the event from being sent.
    let result = check(&[(DSN, &dsn), ("RUST_LOG", "off")]);
    let text = text(&result);
    assert!(!result.status.success(), "{text}");
    assert!(text.ends_with("sentry_check_not_delivered\n"), "{text}");
    assert!(
        text.contains("\"message\":\"error reporting check event\""),
        "{text}"
    );
    for part in [KEY, "424242", "127.0.0.1", &port] {
        assert!(!text.contains(part), "{part}: {text}");
    }
}

#[test]
fn extra_arguments_are_refused() {
    let result = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(["sentry", "check", "--force"])
        .output()
        .expect("run CLI process");
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"invalid_arguments\n");
}
