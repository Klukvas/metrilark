//! `metrilark usage credit` and `usage correction` at the process boundary,
//! like `owner assign`: every flag in its place, static codes, nothing
//! reflected, and only the operator identity is ever loaded.
use std::process::{Command, Output};

const ORG: &str = "018f0000-0000-7000-8000-000000000001";
const ENV: &str = "018f0000-0000-7000-8000-000000000003";
const NIL: &str = "00000000-0000-0000-0000-000000000000";
const WINDOW: &str = "2026-12-01T00:00:00Z";

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

fn credit(organization: &str, window: &str, units: &str) -> Vec<String> {
    [
        "usage",
        "credit",
        "--organization",
        organization,
        "--window",
        window,
        "--units",
        units,
        "--reason",
        "goodwill",
    ]
    .map(String::from)
    .to_vec()
}

fn correction(environment: &str, class: &str, hour: &str, units: &str) -> Vec<String> {
    [
        "usage",
        "correction",
        "--organization",
        ORG,
        "--environment",
        environment,
        "--source-class",
        class,
        "--bill-class",
        "billable",
        "--hour",
        hour,
        "--units",
        units,
        "--reason",
        "duplicate import",
    ]
    .map(String::from)
    .to_vec()
}

#[test]
fn usage_commands_require_every_flag_in_order_with_valid_values() {
    let mut cases: Vec<Vec<String>> = [
        vec!["usage"],
        vec!["usage", "credit"],
        vec!["usage", "correction"],
        vec!["usage", "credit", "--organization", ORG],
        vec!["usage", "refund"],
    ]
    .into_iter()
    .map(|args| args.into_iter().map(String::from).collect())
    .collect();
    let mut reordered = credit(ORG, WINDOW, "5");
    reordered.swap(2, 4);
    reordered.swap(3, 5);
    let mut extra = credit(ORG, WINDOW, "5");
    extra.push("--force".into());
    cases.extend([
        reordered,
        extra,
        credit("private-canary", WINDOW, "5"),
        credit(NIL, WINDOW, "5"),
        credit(ORG, "private-canary", "5"),
        credit(ORG, "2026-12-01T00:30:00Z", "5"),
        credit(ORG, WINDOW, "0"),
        credit(ORG, WINDOW, "-5"),
        credit(ORG, WINDOW, "private-canary"),
        correction(NIL, "public_browser", WINDOW, "-3"),
        correction(ENV, "private-canary", WINDOW, "-3"),
        correction(ENV, "public_browser", "2026-12-01T00:00:01Z", "-3"),
        correction(ENV, "public_browser", WINDOW, "0"),
    ]);
    let mut blank = credit(ORG, WINDOW, "5");
    blank[9] = " ".into();
    cases.push(blank);
    for args in cases {
        let result = cli(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
}

#[test]
fn usage_commands_use_only_the_operator_identity_and_hide_its_dsn() {
    let env = [
        ("METRILARK__MIGRATION_DB__PORT", "private-canary"),
        ("METRILARK__OPERATOR_DB__HOST", "127.0.0.1"),
        ("METRILARK__OPERATOR_DB__PORT", "1"),
        ("METRILARK__OPERATOR_DB__PASSWORD", "fake-password-canary"),
        ("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100"),
    ];
    for (args, code) in [
        (credit(ORG, WINDOW, "5"), "usage_credit_failed\n"),
        (
            correction(ENV, "trusted_server", WINDOW, "-3"),
            "usage_correction_failed\n",
        ),
    ] {
        let result = cli(&args.iter().map(String::as_str).collect::<Vec<_>>(), &env);
        assert!(!result.status.success(), "{args:?}");
        // The JSON log keeps the cause as a stable code, never the DSN or password.
        let log = String::from_utf8_lossy(&result.stdout);
        assert!(log.contains("\"code\":\"auth_db_pool_timeout\""), "{log}");
        assert!(!log.contains("canary"), "{log}");
        assert_eq!(result.stderr, code.as_bytes(), "{args:?}");
    }
}
