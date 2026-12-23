//! Panic payloads are never inspected, formatted, or forwarded to an old hook.

use std::cell::Cell;
use std::panic::{PanicHookInfo, UnwindSafe};

thread_local! {
    /// Set while the thread runs inside [`catch_unwind_logged`]: the code its
    /// caller handles the panic under.
    static CAUGHT_AS: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub(super) fn install_hook() {
    std::panic::set_hook(Box::new(log_panic));
}

/// `catch_unwind` for a panic the caller handles (e.g. a record quarantined):
/// the hook logs it as a warning with `code` instead of the "panic" alert.
pub fn catch_unwind_logged<R>(
    code: &'static str,
    run: impl FnOnce() -> R + UnwindSafe,
) -> std::thread::Result<R> {
    let outer = CAUGHT_AS.with(|caught| caught.replace(Some(code)));
    let result = std::panic::catch_unwind(run);
    CAUGHT_AS.with(|caught| caught.set(outer));
    result
}

fn log_panic(info: &PanicHookInfo<'_>) {
    let location = info
        .location()
        .and_then(|location| safe_location(location.file(), location.line()));
    if let Some(code) = CAUGHT_AS.with(Cell::get) {
        log_caught(code, location);
        return;
    }
    if tracing::dispatcher::has_been_set() {
        if let Some(location) = location {
            tracing::error!(location = location.as_str(), "panic");
        } else {
            tracing::error!("panic");
        }
    } else if let Some(location) = location {
        eprintln!("panic at {location}");
    } else {
        eprintln!("panic");
    }
}

fn log_caught(code: &'static str, location: Option<String>) {
    if tracing::dispatcher::has_been_set() {
        if let Some(location) = location {
            tracing::warn!(code, location = location.as_str(), "caught panic");
        } else {
            tracing::warn!(code, "caught panic");
        }
    } else if let Some(location) = location {
        eprintln!("caught panic {code} at {location}");
    } else {
        eprintln!("caught panic {code}");
    }
}

fn safe_location(file: &str, line: u32) -> Option<String> {
    let basename = file.rsplit(['/', '\\']).next()?;
    let candidate = format!("{basename}:{line}");
    let safe = super::redact::safe_field(
        "location",
        candidate.clone().into(),
        &super::routes::RouteReader::default(),
    );
    if safe.as_str() == Some(candidate.as_str()) {
        Some(candidate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // These exact entry points must be exercised: replacing them with panic!
    // would stop testing the implicit Debug payload of unwrap/expect.
    #[allow(clippy::unnecessary_literal_unwrap)]
    fn panic_child() {
        let Ok(mode) = std::env::var("METRILARK_PANIC_CANARY") else {
            return;
        };
        install_hook();
        if mode != "preinit" {
            let format = if mode == "pretty" {
                crate::telemetry::LogFormat::Pretty
            } else {
                crate::telemetry::LogFormat::Json
            };
            let subscriber = crate::telemetry::subscriber(format, Some("trace"), std::io::stdout)
                .expect("subscriber");
            tracing::subscriber::set_global_default(subscriber).expect("first subscriber");
        }
        #[derive(Debug)]
        struct Opaque;
        for kind in 0..5 {
            let panicked = std::panic::catch_unwind(|| match kind {
                0 => panic!("canary_opaque_ampersand_payload"),
                1 => std::panic::panic_any(String::from("canary_opaque_string_payload")),
                2 => std::panic::panic_any(Opaque),
                3 => Err::<(), _>("canary_opaque_unwrap_payload").unwrap(),
                _ => Err::<(), _>("canary_opaque_expect_payload")
                    .expect("canary_opaque_expect_context"),
            });
            assert!(panicked.is_err());
        }
    }

    #[test]
    fn caught_panic_child() {
        if std::env::var("METRILARK_CAUGHT_PANIC_CANARY").is_err() {
            return;
        }
        install_hook();
        let subscriber = crate::telemetry::subscriber(
            crate::telemetry::LogFormat::Json,
            Some("trace"),
            std::io::stdout,
        )
        .expect("subscriber");
        tracing::subscriber::set_global_default(subscriber).expect("first subscriber");
        let caught = catch_unwind_logged("mapping_panic_caught", || {
            panic!("canary_opaque_caught_payload")
        });
        assert!(caught.is_err());
        // Outside the scope the hook alerts as before.
        let plain = std::panic::catch_unwind(|| panic!("canary_opaque_plain_payload"));
        assert!(plain.is_err());
    }

    #[test]
    fn caught_panic_logs_a_coded_warning_not_the_panic_alert() {
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "telemetry::panic::tests::caught_panic_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("METRILARK_CAUGHT_PANIC_CANARY", "1")
            .output()
            .expect("isolated child");
        let stdout = String::from_utf8(output.stdout).expect("stdout");
        assert!(output.status.success(), "{stdout}");
        let lines: Vec<_> = stdout.lines().filter(|l| l.contains("panic")).collect();
        let caught: Vec<_> = lines
            .iter()
            .filter(|l| l.contains(r#""message":"caught panic""#))
            .collect();
        assert_eq!(caught.len(), 1, "{stdout}");
        assert!(
            caught[0].contains(r#""code":"mapping_panic_caught""#),
            "{stdout}"
        );
        assert!(caught[0].contains(r#""level":"WARN""#), "{stdout}");
        assert_eq!(
            stdout.matches(r#""message":"panic""#).count(),
            1,
            "{stdout}"
        );
        assert!(!stdout.contains("canary_opaque"), "{stdout}");
        assert_eq!(CAUGHT_AS.with(Cell::get), None);
    }

    #[test]
    fn panic_stdout_and_stderr_never_contain_opaque_payloads() {
        for mode in ["preinit", "json", "pretty"] {
            let output =
                std::process::Command::new(std::env::current_exe().expect("test executable"))
                    .args([
                        "--exact",
                        "telemetry::panic::tests::panic_child",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env("METRILARK_PANIC_CANARY", mode)
                    .output()
                    .expect("isolated child");
            let stdout = String::from_utf8(output.stdout).expect("stdout");
            let stderr = String::from_utf8(output.stderr).expect("stderr");
            assert!(output.status.success(), "{mode}: {stdout}\n{stderr}");
            for text in [&stdout, &stderr] {
                assert!(
                    !text.contains("canary_opaque") && !text.contains("Opaque"),
                    "{mode}: {text}"
                );
            }
            if mode == "preinit" {
                assert_eq!(stderr.matches("panic at panic.rs:").count(), 5, "{stderr}");
                assert!(!stdout.contains("location"));
            } else {
                assert_eq!(stdout.matches("\"location\"").count(), 5, "{stdout}");
                assert!(stderr.is_empty(), "{stderr}");
            }
            eprintln!("log-canary: panic {mode} location-only events=5 stdout/stderr checked");
        }
    }
}

#[cfg(test)]
mod location_tests {
    #[test]
    fn panic_location_cannot_echo_an_ip_or_secret_basename() {
        for file in ["203.0.113.9.rs", "mlk_prod_sk_canary.rs"] {
            assert_eq!(super::safe_location(file, 42), None, "{file}");
        }
        assert_eq!(
            super::safe_location("/private/path/panic.rs", 42).as_deref(),
            Some("panic.rs:42")
        );
    }
}
