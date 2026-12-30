//! Startup diagnostics identify auth schema fields without echoing input.
use metrilark_testkit::{EXIT_CONFIG, Process, UNREACHABLE_DEPENDENCIES, command};

/// A `fake-providers` build refuses to start without its signing key before
/// it reads any auth setting (4-04, D-1), so it gets one here: the auth check
/// is what must fail. A synthetic test key of exactly 32 bytes.
#[cfg(feature = "fake-providers")]
const BUILD_ENV: &[(&str, &str)] = &[(
    "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE",
    "fake-test-signing-key-32-bytes!!",
)];
#[cfg(not(feature = "fake-providers"))]
const BUILD_ENV: &[(&str, &str)] = &[];

#[test]
fn invalid_auth_configuration_names_the_field_without_its_value() {
    for (key, value, field) in [
        (
            "ORIGIN",
            "https://opaque-origin.example.test/private-canary",
            "auth.origin",
        ),
        ("MASTER_KID", "0", "auth.master_kid"),
        ("PEPPER_KID", "0", "auth.pepper_kid"),
        ("MASTER__VALUE", "opaque-master-canary", "auth.master"),
        ("PEPPER__VALUE", "opaque-pepper-canary", "auth.pepper"),
        (
            "SUPPRESSION_KEY__VALUE",
            "opaque-suppression-canary",
            "auth.suppression_key",
        ),
        ("SMTP__PORT", "0", "auth.smtp"),
        (
            "GOOGLE__CLIENT_ID",
            "opaque-client-canary",
            "auth.google.client_id",
        ),
        (
            "GOOGLE__CLIENT_ID",
            "123-opaquecanary.apps.googleusercontent.com",
            "auth.google.client_secret",
        ),
    ] {
        let mut invocation = command(env!("CARGO_BIN_EXE_api"));
        invocation
            .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
            .envs(BUILD_ENV.iter().copied())
            .env(format!("METRILARK__AUTH__{key}"), value);
        let mut process = Process::spawn(invocation);
        assert_eq!(process.wait().code(), Some(EXIT_CONFIG), "{key}");
        let stdout = process.stdout();
        let stderr = process.stderr();
        assert!(
            stdout.lines().any(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .is_ok_and(|event| event["error"] == field)
            }),
            "{key}: {stdout} {stderr}"
        );
        if value != "0" {
            assert!(
                !stdout.contains(value) && !stderr.contains(value),
                "value leaked for {key}"
            );
        }
        assert!(!stdout.contains("\"listening\""), "{key}: {stdout}");
    }
}
