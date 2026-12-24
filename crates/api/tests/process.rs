//! Runs the real `api` binary. No database is needed: every dependency points
//! at a port where nothing listens, so the process must stay up and unready.

use metrilark_testkit::{EXIT_CONFIG, Process, UNREACHABLE_DEPENDENCIES, command};

const API: &str = env!("CARGO_BIN_EXE_api");

#[test]
fn serves_ops_endpoints_while_dependencies_are_down_and_stops_on_sigterm() {
    metrilark_testkit::assert_serves_ops_and_stops(
        API,
        &[
            ("METRILARK__API__LISTEN_ADDR", "127.0.0.1:0"),
            ("METRILARK__API__OPS_LISTEN_ADDR", "127.0.0.1:0"),
        ],
        &["clickhouse", "control_db"],
    );
}

#[test]
fn public_listener_answers_404_until_routes_exist() {
    let mut command = command(API);
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .env("METRILARK__API__LISTEN_ADDR", "127.0.0.1:0")
        .env("METRILARK__API__OPS_LISTEN_ADDR", "127.0.0.1:0");
    let mut process = Process::spawn(command);
    let public = process.listener_addr("public");
    let (status, _) = metrilark_testkit::get(public, "/healthz?token=secret-value");
    assert_eq!(status, 404, "ops endpoints are not on the public listener");
    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown exits with 0");
    let logs = process.stdout();
    assert!(
        logs.contains(r#""route":"[unmatched]""#),
        "the request is logged: {logs}"
    );
    assert!(
        !logs.contains("secret-value"),
        "query strings stay out of logs"
    );
}

#[test]
fn invalid_configuration_exits_with_ex_config_and_names_the_key() {
    let mut process = Process::spawn({
        let mut command = command(API);
        command.env("METRILARK__CONTROL_DB__MAX_CONNECTIONS", "0");
        command
    });
    assert_eq!(process.wait().code(), Some(EXIT_CONFIG));
    assert!(process.stderr().contains("control_db.max_connections"));
}

#[test]
fn invalid_rust_log_exits_with_ex_config() {
    let mut process = Process::spawn({
        let mut command = command(API);
        command.env("RUST_LOG", "metrilark=loud");
        command
    });
    assert_eq!(process.wait().code(), Some(EXIT_CONFIG));
    assert!(process.stderr().contains("RUST_LOG"));
}

#[test]
fn empty_password_exits_with_ex_config_without_binding() {
    let mut process = Process::spawn({
        let mut command = command(API);
        command
            .env("METRILARK__CONTROL_DB__USER", "cp_api")
            .env("METRILARK__CONTROL_DB__PASSWORD", "")
            .env("METRILARK__CLICKHOUSE__PASSWORD", "unused");
        command
    });
    assert_eq!(process.wait().code(), Some(EXIT_CONFIG));
    let stdout = process.stdout();
    assert!(stdout.contains("control_db.password_file"), "{stdout}");
    assert!(!stdout.contains("\"listening\""), "{stdout}");
}

/// `api billing-reconcile` (4-04 S12) serves no HTTP and prints exactly one
/// JSON line: here the database is down, so the ending is `failed`, exit 1.
#[test]
fn billing_reconcile_prints_one_json_line() {
    let mut process = Process::spawn({
        let mut command = command(API);
        command
            .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
            .env("METRILARK__CONTROL_DB__ACQUIRE_TIMEOUT_MS", "500")
            .args(["billing-reconcile", "--since", "2026-12-01T00:00:00Z"]);
        command
    });
    assert_eq!(process.wait().code(), Some(1));
    let stdout = process.stdout();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    let line: serde_json::Value = serde_json::from_str(lines[0]).expect("one JSON line");
    assert_eq!(line["result"], "failed");
    assert_eq!(line["checked"], 0);
    let stderr = process.stderr();
    assert!(!stderr.contains("listening"), "{stderr}");
}

#[test]
fn billing_reconcile_without_since_is_a_usage_error() {
    for args in [
        &["billing-reconcile"][..],
        &["billing-reconcile", "--since", "yesterday"][..],
    ] {
        let mut process = Process::spawn({
            let mut command = command(API);
            command.args(args);
            command
        });
        assert_eq!(process.wait().code(), Some(64), "{args:?}");
        assert_eq!(process.stdout(), "", "{args:?}");
        assert!(process.stderr().contains("--since"), "{args:?}");
    }
}

const OPS_ENV: &[(&str, &str)] = &[
    ("METRILARK__API__LISTEN_ADDR", "127.0.0.1:0"),
    ("METRILARK__API__OPS_LISTEN_ADDR", "127.0.0.1:0"),
];

#[cfg(feature = "test-hooks")]
mod test_hooks {
    use super::{API as BIN, OPS_ENV};

    #[test]
    fn refuses_to_start_in_production() {
        metrilark_testkit::assert_refuses_production(BIN);
    }

    /// D-2: the local stand runs a release build.
    #[test]
    fn refuses_staging_local() {
        let stderr = metrilark_testkit::assert_refuses_to_start(
            BIN,
            Some("staging-local"),
            &[],
            "test-hooks",
        );
        assert!(stderr.contains("staging_local_refused"), "{stderr}");
    }

    #[test]
    fn announces_the_build_outside_production() {
        let logs = metrilark_testkit::start_and_stop_in(BIN, "test", OPS_ENV);
        assert!(
            logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
            "{logs}"
        );
    }
}

#[cfg(feature = "fake-providers")]
mod fake_providers {
    use super::{API as BIN, OPS_ENV};
    use metrilark_testkit::assert_refuses_to_start;

    const KEY_VAR: &str = "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE";
    /// A synthetic test key of exactly 32 bytes.
    const TEST_KEY: &str = "fake-test-signing-key-32-bytes!!";

    #[test]
    fn refuses_to_start_outside_test_env() {
        for (env, code) in [
            (Some("production"), "environment_refused"),
            (Some("staging"), "environment_refused"),
            (Some("development"), "environment_refused"),
            (None, "environment_required"),
        ] {
            let stderr =
                assert_refuses_to_start(BIN, env, &[(KEY_VAR, TEST_KEY)], "fake-providers");
            assert!(stderr.contains(code), "{env:?}: {stderr}");
        }
    }

    #[test]
    fn refuses_to_start_without_signing_key() {
        let short = &TEST_KEY[1..];
        assert_eq!(short.len(), 31);
        for (key, code) in [
            (None, "signing_key_missing"),
            (Some(short), "signing_key_too_short"),
        ] {
            let env: Vec<_> = key.map(|key| (KEY_VAR, key)).into_iter().collect();
            let stderr = assert_refuses_to_start(BIN, Some("test"), &env, "fake-providers");
            assert!(stderr.contains(code), "{key:?}: {stderr}");
            assert!(!stderr.contains(TEST_KEY), "the key stays out of output");
        }
    }

    #[test]
    fn announces_the_build_in_test() {
        let env: Vec<_> = OPS_ENV
            .iter()
            .copied()
            .chain([(KEY_VAR, TEST_KEY)])
            .collect();
        let logs = metrilark_testkit::start_and_stop_in(BIN, "test", &env);
        assert!(
            logs.contains(metrilark_testkit::FAKE_PROVIDERS_MARKER),
            "{logs}"
        );
        assert!(!logs.contains(TEST_KEY), "the key stays out of logs");
    }
}

#[cfg(not(feature = "fake-providers"))]
mod fake_providers {
    use super::API as BIN;

    #[test]
    fn release_build_refuses_fake_in_provider_list() {
        for env in [Some("test"), Some("staging-local"), Some("production")] {
            let stderr = metrilark_testkit::assert_refuses_to_start(
                BIN,
                env,
                &[
                    ("METRILARK__BILLING__PROVIDERS", r#"["fake"]"#),
                    ("METRILARK__BILLING__FAKE__URL", "http://127.0.0.1:1"),
                ],
                "billing.providers",
            );
            assert!(
                !stderr.contains(metrilark_testkit::FAKE_PROVIDERS_MARKER),
                "{stderr}"
            );
        }
    }
}

#[cfg(not(any(feature = "test-hooks", feature = "fake-providers")))]
#[test]
fn production_requires_auth_secret_files_before_binding() {
    let mut command = command(API);
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .env("METRILARK__ENV", "production");
    let mut process = Process::spawn(command);
    assert_eq!(process.wait().code(), Some(EXIT_CONFIG));
    let logs = process.stdout();
    assert!(!logs.contains("listening"));
    assert!(!logs.contains(metrilark_testkit::TEST_HOOKS_MARKER));
}

/// Production needs an https origin, authenticated STARTTLS SMTP and every auth
/// secret from a file (inline values are refused), so the fixture provides exactly that.
#[cfg(not(any(feature = "test-hooks", feature = "fake-providers")))]
#[test]
fn release_build_starts_in_production_without_the_marker() {
    let dir = std::env::temp_dir().join(format!("metrilark-api-prod-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("secret dir");
    let secrets = [
        ("MASTER", "fake-prod-master-key-32-characters-minimum"),
        ("PEPPER", "fake-prod-pepper-key-32-characters-minimum"),
        ("SUPPRESSION_KEY", "fake-prod-suppression-key-32-characters"),
        ("SMTP__USERNAME", "fake-smtp-user"),
        ("SMTP__PASSWORD", "fake-smtp-password"),
    ];
    let mut command = command(API);
    for (name, value) in secrets {
        let path = dir.join(name.to_lowercase());
        std::fs::write(&path, value).expect("secret file");
        command
            .env_remove(format!("METRILARK__AUTH__{name}__VALUE"))
            .env(format!("METRILARK__AUTH__{name}__FILE"), &path);
    }
    for (section, name, value) in [
        (
            "LIFECYCLE_COPY",
            "ACCESS_KEY_ID",
            "GKfakefakefakefakefakefake",
        ),
        (
            "LIFECYCLE_COPY",
            "SECRET_ACCESS_KEY",
            "fake-prod-copy-secret",
        ),
        ("EXPORTS", "ACCESS_KEY_ID", "GKfakefakefakefakefakefake"),
        ("EXPORTS", "SECRET_ACCESS_KEY", "fake-prod-exports-secret"),
    ] {
        let path = dir.join(format!("{section}_{name}").to_lowercase());
        std::fs::write(&path, value).expect("secret file");
        command
            .env_remove(format!("METRILARK__{section}__{name}__VALUE"))
            .env(format!("METRILARK__{section}__{name}__FILE"), &path);
    }
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(OPS_ENV.iter().copied())
        .env(
            "METRILARK__LIFECYCLE_COPY__ENDPOINT",
            "https://evidence.example.test",
        )
        .env(
            "METRILARK__EXPORTS__ENDPOINT",
            "https://exports.example.test",
        )
        .env("METRILARK__AUTH__ORIGIN", "https://dashboard.example.test")
        .env("METRILARK__AUTH__SMTP__STARTTLS", "true")
        .env("METRILARK__ENV", "production");
    let mut process = Process::spawn(command);
    process.listener_addr("ops");
    process.terminate();
    let status = process.wait();
    let logs = process.stdout();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "{logs}");
    assert!(
        !logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
        "{logs}"
    );
    assert!(
        !logs.contains(metrilark_testkit::FAKE_PROVIDERS_MARKER),
        "{logs}"
    );
}

#[test]
fn ops_listener_serves_request_durations_by_route_template() {
    let mut command = command(API);
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(OPS_ENV.iter().copied());
    let mut process = Process::spawn(command);
    let public = process.listener_addr("public");
    let ops = process.listener_addr("ops");
    let (status, _) = metrilark_testkit::get(public, "/no/such/route?id=42");
    assert_eq!(status, 404);

    let (status, metrics) = metrilark_testkit::get(ops, "/metrics");
    assert_eq!(status, 200);
    let count = metrics
        .lines()
        .find(|line| line.starts_with("http_server_request_duration_seconds_count{"))
        .unwrap_or_else(|| panic!("no request histogram: {metrics}"));
    for label in [
        r#"route="unmatched""#,
        r#"method="GET""#,
        r#"status_class="4xx""#,
    ] {
        assert!(count.contains(label), "{label} in {count}");
    }
    assert!(count.ends_with(" 1"), "{count}");
    assert!(
        metrics.contains(r#"le="0.2""#) && metrics.contains(r#"le="5""#),
        "SLO bounds are buckets: {metrics}"
    );
    assert!(
        !metrics.contains("/no/such/route"),
        "raw paths never become labels"
    );

    let (status, _) = metrilark_testkit::get(public, "/metrics");
    assert_eq!(status, 404, "metrics stay off the public listener");
    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown");
}

#[test]
fn runtime_panic_is_safe_before_async_main() {
    metrilark_testkit::assert_runtime_panic_is_payload_free(env!("CARGO_BIN_EXE_api"));
}

#[test]
fn direct_auth_errors_correlate_valid_or_generated_ids_without_echoing_invalid_input() {
    use std::io::{Read, Write};
    let mut invocation = command(API);
    invocation
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(OPS_ENV.iter().copied());
    let mut process = Process::spawn(invocation);
    let address = process.listener_addr("public");
    let mut ids = Vec::new();
    for input in [
        None,
        Some("canary-private-invalid-request-id"),
        Some("550e8400-e29b-41d4-a716-446655440000"),
    ] {
        let mut stream = std::net::TcpStream::connect(address).expect("connect");
        let extra = input.map_or(String::new(), |id| format!("X-Request-Id: {id}\r\n"));
        write!(stream,"POST /api/auth/login HTTP/1.1\r\nHost: localhost\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n").expect("request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("response");
        assert!(response.starts_with("HTTP/1.1 403"));
        assert!(!response.contains("canary-private-invalid"));
        let (headers, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        let id = headers
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.eq_ignore_ascii_case("x-request-id"))
                    .map(|(_, value)| value.trim().to_owned())
            })
            .expect("response id");
        assert!(uuid::Uuid::parse_str(&id).is_ok());
        if let Some(expected) = input.filter(|s| s.starts_with("550e")) {
            assert_eq!(id, expected);
        }
        let error: serde_json::Value = serde_json::from_str(body).expect("JSON error");
        assert_eq!(error["request_id"], id);
        ids.push(id);
    }
    // A well-formed opaque cookie forces the real primary lookup. The fixture
    // points at port 1, so this is an auth outage rather than a missing cookie.
    {
        use metrilark_identity::ExposeSecret;
        let token = metrilark_identity::RawToken::generate().expect("fixture token");
        let mut stream = std::net::TcpStream::connect(address).expect("connect");
        write!(stream,"GET /api/session HTTP/1.1\r\nHost: localhost\r\nCookie: __Host-mlk_session={}\r\nConnection: close\r\n\r\n",token.expose().expose_secret()).expect("request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("response");
        assert!(response.starts_with("HTTP/1.1 503"));
        let (headers, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        let headers = headers.to_ascii_lowercase();
        assert!(headers.contains("retry-after: 1\r\n"));
        let id = headers
            .lines()
            .find_map(|line| line.strip_prefix("x-request-id: "))
            .expect("response id")
            .to_owned();
        let error: serde_json::Value = serde_json::from_str(body).expect("JSON error");
        assert_eq!(error["code"], "temporarily_unavailable");
        assert_eq!(error["request_id"], id);
        ids.push(id);
        let ops = process.listener_addr("ops");
        assert_eq!(metrilark_testkit::get(ops, "/healthz").0, 200);
        assert_eq!(metrilark_testkit::get(ops, "/readyz").0, 503);
    }
    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown");
    let logs = process.stdout();
    assert!(!logs.contains("canary-private-invalid"));
    assert!(logs.contains("request_id_generated"));
    for id in ids {
        assert!(
            logs.lines()
                .any(|line| line.contains("request completed") && line.contains(&id)),
            "same id in completion span"
        );
    }
}
