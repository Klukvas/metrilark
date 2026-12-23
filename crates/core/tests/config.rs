//! Configuration loading: defaults, environment overrides and validation.

use std::collections::HashMap;

use metrilark_core::config::{ConfigError, EnvSource, Settings};
use metrilark_core::deploy::DeployEnv;
use metrilark_core::telemetry::LogFormat;
use secrecy::ExposeSecret;

fn env(pairs: &[(&str, &str)]) -> EnvSource {
    EnvSource::Map(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<HashMap<_, _>>(),
    )
}

fn invalid(pairs: &[(&str, &str)]) -> Vec<String> {
    match Settings::load_from(env(pairs)) {
        Err(ConfigError::Invalid(errors)) => errors,
        other => panic!("expected validation errors, got {other:?}"),
    }
}

#[test]
fn defaults_load_and_validate() {
    let settings = Settings::load_from(env(&[])).expect("defaults are valid");
    assert_eq!(settings.log.format, LogFormat::Json);
    assert_eq!(settings.control_db.port, 5432);
    assert_eq!(settings.collector_db.user, "cp_collector");
    assert_eq!(settings.collector_db.port, 5432);
    assert_eq!(settings.journal_db.port, 5433);
    // The cluster's superuser is refused over TCP: a process logs in as its role.
    assert_eq!(settings.journal_db.user, "ingest_writer");
    assert_eq!(settings.api.listen_addr.port(), 8080);
    assert_eq!(settings.processing.max_rows, 50_000);
    assert_eq!(settings.processing.max_bytes, 32 << 20);
    assert_eq!(settings.processing.max_in_flight, 2);
    assert_eq!(settings.processing.hard_flush_ms, 5_000);
    assert_eq!(settings.processing.watermark_lag_ms, 31_000);
    assert_eq!(settings.processing.ch_timeout_ms, 60_000);
    assert_eq!(settings.processing.stream, "main");
}

#[test]
fn environment_overrides_nested_keys_and_parses_numbers() {
    let settings = Settings::load_from(env(&[
        ("METRILARK__CONTROL_DB__HOST", "db.internal"),
        ("METRILARK__CONTROL_DB__PORT", "6543"),
        ("METRILARK__ENV", "development"),
        ("METRILARK__LOG__FORMAT", "pretty"),
        ("METRILARK__API__LISTEN_ADDR", "0.0.0.0:3000"),
    ]))
    .expect("overrides are valid");
    assert_eq!(settings.control_db.host, "db.internal");
    assert_eq!(settings.control_db.port, 6543);
    assert_eq!(settings.log.format, LogFormat::Pretty);
    assert_eq!(settings.api.listen_addr.to_string(), "0.0.0.0:3000");
}

#[test]
fn inline_password_is_available_to_the_section() {
    let settings = Settings::load_from(env(&[("METRILARK__JOURNAL_DB__PASSWORD", "dev-only")]))
        .expect("valid");
    let password = settings
        .journal_db
        .password("journal_db")
        .expect("resolves");
    assert_eq!(password.expose_secret(), "dev-only");
}

#[test]
fn missing_password_fails_only_when_the_section_is_used() {
    let settings = Settings::load_from(env(&[])).expect("loading needs no secrets");
    let error = settings.control_db.password("control_db").unwrap_err();
    assert!(error.to_string().contains("control_db.password_file"));
}

#[test]
fn unknown_key_is_rejected() {
    let error = Settings::load_from(env(&[("METRILARK__CONTROL_DB__HOTS", "typo")])).unwrap_err();
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
    assert!(error.to_string().contains("hots"), "{error}");
}

#[test]
fn unknown_section_is_rejected() {
    let error = Settings::load_from(env(&[("METRILARK__CONTROLDB__HOST", "typo")])).unwrap_err();
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
}

#[test]
fn malformed_value_is_rejected() {
    let error =
        Settings::load_from(env(&[("METRILARK__API__LISTEN_ADDR", "not-an-address")])).unwrap_err();
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
}

#[test]
fn unknown_log_format_is_rejected() {
    let error = Settings::load_from(env(&[("METRILARK__LOG__FORMAT", "xml")])).unwrap_err();
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
}

#[test]
fn all_validation_errors_are_reported_together() {
    let errors = invalid(&[
        ("METRILARK__CONTROL_DB__HOST", " "),
        ("METRILARK__CONTROL_DB__MAX_CONNECTIONS", "0"),
        ("METRILARK__JOURNAL_DB__ACQUIRE_TIMEOUT_MS", "5"),
        ("METRILARK__CLICKHOUSE__URL", "ftp://clickhouse"),
        ("METRILARK__READINESS__PROBE_TIMEOUT_MS", "999999"),
    ]);
    let joined = errors.join("\n");
    for key in [
        "control_db.host",
        "control_db.max_connections",
        "journal_db.acquire_timeout_ms",
        "clickhouse.url",
        "readiness.probe_timeout_ms",
    ] {
        assert!(joined.contains(key), "missing {key} in:\n{joined}");
    }
}

#[test]
fn the_maint_section_takes_only_the_maint_login() {
    // A worker login here would run mutations with raw-write rights.
    let errors = invalid(&[("METRILARK__CLICKHOUSE_MAINT__USER", "worker")]);
    assert!(
        errors
            .iter()
            .any(|error| error.starts_with("clickhouse_maint.user"))
    );
}

#[test]
fn both_password_sources_are_rejected_at_load() {
    for section in [
        "CONTROL_DB",
        "COLLECTOR_DB",
        "JOURNAL_DB",
        "JOURNAL_SAMPLER_DB",
        "JOURNAL_MAINT_DB",
        "JOURNAL_MAINT_STANDBY_DB",
        "JOURNAL_WORKER_DB",
        "CLICKHOUSE",
        "CLICKHOUSE_BUILDER",
        "CLICKHOUSE_QUERY",
        "CLICKHOUSE_MAINT",
    ] {
        let inline = format!("METRILARK__{section}__PASSWORD");
        let file = format!("METRILARK__{section}__PASSWORD_FILE");
        let errors = invalid(&[(&inline, "inline"), (&file, "/run/secrets/synthetic")]);
        assert!(
            errors
                .iter()
                .any(|error| error.contains(&format!("{}.password", section.to_ascii_lowercase())))
        );
    }
}

#[test]
fn same_main_and_ops_address_is_rejected() {
    let errors = invalid(&[("METRILARK__INGEST__OPS_LISTEN_ADDR", "127.0.0.1:8081")]);
    assert!(errors.iter().any(|e| e.contains("ingest.ops_listen_addr")));
}

#[test]
fn clickhouse_url_needs_a_host() {
    let errors = invalid(&[("METRILARK__CLICKHOUSE__URL", "http://")]);
    assert!(errors.iter().any(|e| e.contains("clickhouse.url")));
}

#[test]
fn secret_values_do_not_appear_in_debug_output() {
    let settings =
        Settings::load_from(env(&[("METRILARK__CONTROL_DB__PASSWORD", "hunter2")])).expect("valid");
    assert!(!format!("{settings:?}").contains("hunter2"));
}

#[test]
fn settings_debug_hides_clickhouse_url_query_and_all_database_passwords() {
    let settings = Settings::load_from(env(&[
        (
            "METRILARK__CLICKHOUSE__URL",
            "http://clickhouse.internal:8123/?password=canary_ch_url_query_value",
        ),
        ("METRILARK__CONTROL_DB__PASSWORD", "canary_control_password"),
        (
            "METRILARK__COLLECTOR_DB__PASSWORD",
            "canary_collector_password",
        ),
        ("METRILARK__JOURNAL_DB__PASSWORD", "canary_journal_password"),
        (
            "METRILARK__JOURNAL_SAMPLER_DB__PASSWORD",
            "canary_sampler_password",
        ),
        (
            "METRILARK__JOURNAL_MAINT_DB__PASSWORD",
            "canary_maint_password",
        ),
        (
            "METRILARK__JOURNAL_MAINT_STANDBY_DB__PASSWORD",
            "canary_standby_password",
        ),
        (
            "METRILARK__JOURNAL_WORKER_DB__PASSWORD",
            "canary_worker_password",
        ),
        (
            "METRILARK__JOURNAL_LEDGER_DB__PASSWORD",
            "canary_ledger_journal_password",
        ),
        (
            "METRILARK__LEDGER_DB__PASSWORD",
            "canary_ledger_writer_password",
        ),
        (
            "METRILARK__DELETION_RUNNER_DB__PASSWORD",
            "canary_deletion_runner_password",
        ),
        ("METRILARK__CLICKHOUSE__PASSWORD", "canary_ch_password"),
        (
            "METRILARK__CLICKHOUSE_BUILDER__PASSWORD",
            "canary_builder_password",
        ),
        (
            "METRILARK__CLICKHOUSE_QUERY__PASSWORD",
            "canary_query_password",
        ),
        (
            "METRILARK__CLICKHOUSE_MAINT__PASSWORD",
            "canary_maint_ch_password",
        ),
    ]))
    .expect("valid configuration with a query-bearing ClickHouse URL");
    assert_eq!(
        settings.clickhouse.url.expose_secret(),
        "http://clickhouse.internal:8123/?password=canary_ch_url_query_value"
    );
    assert_eq!(settings.clickhouse_builder.user, "builder");
    assert_eq!(settings.clickhouse_query.user, "query_ro");
    assert_eq!(settings.clickhouse_maint.user, "maint");
    let debug = format!("{settings:?}");
    for (password, canary) in [
        (&settings.control_db.password, "canary_control_password"),
        (&settings.collector_db.password, "canary_collector_password"),
        (&settings.journal_db.password, "canary_journal_password"),
        (
            &settings.journal_sampler_db.password,
            "canary_sampler_password",
        ),
        (&settings.journal_maint_db.password, "canary_maint_password"),
        (
            &settings.journal_maint_standby_db.password,
            "canary_standby_password",
        ),
        (
            &settings.journal_worker_db.password,
            "canary_worker_password",
        ),
        (
            &settings.journal_ledger_db.password,
            "canary_ledger_journal_password",
        ),
        (
            &settings.ledger_db.password,
            "canary_ledger_writer_password",
        ),
        (
            &settings.deletion_runner_db.password,
            "canary_deletion_runner_password",
        ),
        (&settings.clickhouse.password, "canary_ch_password"),
        (
            &settings.clickhouse_builder.password,
            "canary_builder_password",
        ),
        (&settings.clickhouse_query.password, "canary_query_password"),
        (
            &settings.clickhouse_maint.password,
            "canary_maint_ch_password",
        ),
    ] {
        assert_eq!(
            password.as_ref().expect("configured").expose_secret(),
            canary
        );
        assert!(
            !debug.contains(canary),
            "database password reached Debug: {debug}"
        );
    }
    assert!(
        !debug.contains("canary_ch_url_query_value"),
        "ClickHouse URL query credential reached Settings Debug: {debug}"
    );
}

#[test]
fn numeric_and_boolean_looking_passwords_stay_strings() {
    // Regression: parsing env values eagerly turned "0012345" into 12345.
    let settings = Settings::load_from(env(&[
        ("METRILARK__CONTROL_DB__PASSWORD", "0012345"),
        ("METRILARK__JOURNAL_DB__PASSWORD", "true"),
    ]))
    .expect("valid");
    let control = settings
        .control_db
        .password("control_db")
        .expect("resolves");
    let journal = settings
        .journal_db
        .password("journal_db")
        .expect("resolves");
    assert_eq!(control.expose_secret(), "0012345");
    assert_eq!(journal.expose_secret(), "true");
}

#[test]
fn password_file_is_read_through_settings() {
    let path = std::env::temp_dir().join(format!("metrilark-config-test-{}", std::process::id()));
    std::fs::write(&path, "from-file\n").expect("write secret file");
    let settings = Settings::load_from(env(&[(
        "METRILARK__CLICKHOUSE__PASSWORD_FILE",
        path.to_str().expect("utf-8 path"),
    )]))
    .expect("valid");
    let password = settings.clickhouse.password().expect("resolves");
    std::fs::remove_file(&path).expect("remove secret file");
    assert_eq!(password.expose_secret(), "from-file");
}

#[test]
fn empty_password_counts_as_missing() {
    let settings = Settings::load_from(env(&[("METRILARK__CONTROL_DB__PASSWORD", "")]))
        .expect("loading needs no secrets");
    let error = settings.control_db.password("control_db").unwrap_err();
    assert!(error.to_string().contains("missing"), "{error}");
}

#[test]
fn empty_inline_password_next_to_a_file_is_not_ambiguous() {
    let settings = Settings::load_from(env(&[
        ("METRILARK__CONTROL_DB__PASSWORD", ""),
        (
            "METRILARK__CONTROL_DB__PASSWORD_FILE",
            "/run/secrets/control_db",
        ),
    ]));
    assert!(settings.is_ok(), "{settings:?}");
}

#[test]
fn api_listener_collision_is_rejected_but_two_zero_ports_are_not() {
    let errors = invalid(&[("METRILARK__API__OPS_LISTEN_ADDR", "127.0.0.1:8080")]);
    assert!(errors.iter().any(|e| e.contains("api.ops_listen_addr")));
    Settings::load_from(env(&[
        ("METRILARK__API__LISTEN_ADDR", "127.0.0.1:0"),
        ("METRILARK__API__OPS_LISTEN_ADDR", "127.0.0.1:0"),
    ]))
    .expect("port 0 asks the OS for distinct ports");
}

#[test]
fn salt_rotator_has_its_own_ops_port_beside_the_worker() {
    let settings = Settings::load_from(env(&[])).expect("defaults");
    assert_ne!(
        settings.salt_rotator.ops_listen_addr,
        settings.worker.ops_listen_addr
    );
    let errors = invalid(&[("METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR", "127.0.0.1:9182")]);
    assert!(
        errors.iter().any(|e| {
            e.contains("salt_rotator.ops_listen_addr") && e.contains("worker.ops_listen_addr")
        }),
        "{errors:?}"
    );
    Settings::load_from(env(&[
        ("METRILARK__WORKER__OPS_LISTEN_ADDR", "127.0.0.1:0"),
        ("METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR", "127.0.0.1:0"),
    ]))
    .expect("port 0 asks the OS for distinct ports");
    // Every address includes loopback: the second bind would fail.
    let errors = invalid(&[("METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR", "0.0.0.0:9182")]);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("salt_rotator.ops_listen_addr")),
        "{errors:?}"
    );
    Settings::load_from(env(&[(
        "METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR",
        "127.0.0.2:9182",
    )]))
    .expect("another address may reuse the port");
    Settings::load_from(env(&[(
        "METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR",
        "[::1]:9182",
    )]))
    .expect("an IPv4 address does not take an IPv6 port");
}

#[test]
fn probe_timeout_must_exceed_pool_acquire_timeout() {
    let errors = invalid(&[("METRILARK__JOURNAL_DB__ACQUIRE_TIMEOUT_MS", "2000")]);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("readiness.probe_timeout_ms") && e.contains("journal_db"))
    );
}

#[test]
fn clickhouse_url_with_credentials_is_rejected_without_echoing_them() {
    let errors = invalid(&[(
        "METRILARK__CLICKHOUSE__URL",
        "http://user:hunter2@clickhouse:8123",
    )]);
    let joined = errors.join("\n");
    assert!(joined.contains("clickhouse.url"), "{joined}");
    assert!(!joined.contains("hunter2"), "{joined}");
}

#[test]
fn clickhouse_url_with_whitespace_or_query_only_is_rejected() {
    for url in ["http:// ", "http://?x", "https://#frag"] {
        let errors = invalid(&[("METRILARK__CLICKHOUSE__URL", url)]);
        assert!(errors.iter().any(|e| e.contains("clickhouse.url")), "{url}");
    }
}

#[test]
fn environment_is_unset_by_default_and_parsed_when_given() {
    assert_eq!(Settings::load_from(env(&[])).expect("defaults").env, None);
    let settings = Settings::load_from(env(&[("METRILARK__ENV", "staging")])).expect("valid");
    assert_eq!(settings.env, Some(DeployEnv::Staging));
    let error = Settings::load_from(env(&[("METRILARK__ENV", "prod")])).unwrap_err();
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
}

#[test]
fn pretty_logs_need_an_explicit_development_or_test_environment() {
    for deployed in ["staging", "production"] {
        let errors = invalid(&[
            ("METRILARK__ENV", deployed),
            ("METRILARK__LOG__FORMAT", "pretty"),
        ]);
        assert!(
            errors.iter().any(|error| error.starts_with("log.format")),
            "{errors:?}"
        );
    }
    let unset = invalid(&[("METRILARK__LOG__FORMAT", "pretty")]);
    assert!(
        unset.iter().any(|error| error.starts_with("log.format")),
        "{unset:?}"
    );
    let settings = Settings::load_from(env(&[
        ("METRILARK__ENV", "development"),
        ("METRILARK__LOG__FORMAT", "pretty"),
    ]))
    .expect("pretty is fine for development");
    assert_eq!(settings.log.format, LogFormat::Pretty);
}

#[test]
fn auth_configuration_is_api_scoped_and_has_no_production_fallbacks() {
    use metrilark_core::config::{AuthSecret, AuthSettings};
    use metrilark_core::deploy::DeployEnv;
    use secrecy::SecretString;
    assert!(
        AuthSettings::default()
            .validate_api(Some(DeployEnv::Production))
            .is_err()
    );
    let inline = AuthSecret {
        value: Some(SecretString::from("fake-secret-32-characters-minimum")),
        file: None,
    };
    assert!(
        inline
            .resolve("auth.master", Some(DeployEnv::Production))
            .is_err()
    );
    assert!(inline.resolve("auth.master", Some(DeployEnv::Test)).is_ok());
}

#[test]
fn ingest_trusted_proxies_default_to_none_and_accept_environment_json() {
    let defaults = Settings::load_from(env(&[])).expect("defaults");
    assert!(defaults.ingest.trusted_proxies.is_empty());
    let settings = Settings::load_from(env(&[(
        "METRILARK__INGEST__TRUSTED_PROXIES",
        "[\"127.0.0.1\",\"fd00::1\"]",
    )]))
    .expect("typed list");
    assert_eq!(settings.ingest.trusted_proxies.len(), 2);
    assert!(
        Settings::load_from(env(&[(
            "METRILARK__INGEST__TRUSTED_PROXIES",
            "[\"caddy\"]"
        )]))
        .is_err(),
        "a host name is not an address"
    );
}

#[test]
fn auth_proxy_and_previous_pepper_lists_accept_typed_environment_json() {
    let settings = Settings::load_from(env(&[
        ("METRILARK__AUTH__TRUSTED_PROXIES", "[\"127.0.0.1\"]"),
        (
            "METRILARK__AUTH__PREVIOUS_PEPPERS",
            "[{\"kid\":1,\"secret\":{\"file\":\"/run/secrets/old-pepper\"}}]",
        ),
    ]))
    .expect("typed lists");
    assert_eq!(settings.auth.trusted_proxies.len(), 1);
    assert_eq!(settings.auth.previous_peppers[0].kid, 1);
}

/// 4-14 S3: `staging-local` keeps every staging requirement core decides,
/// adds the `fake` provider, and has exactly two loopback exceptions
/// (D-3 SMTP without STARTTLS, D-4 `http` lifecycle copy). Ingest's journal
/// epoch, pool size and proxy list ask `is_deployed`, pinned by the
/// predicate table in `deploy.rs` and ingest's process tests.
#[test]
fn config_staging_local_is_staging_plus_fakes() {
    use metrilark_core::config::{AuthSecret, JournalMaintSettings, RoundsMode, RoundsRefused};
    use metrilark_core::deploy::{self, FakeProvidersRefused};
    use secrecy::SecretString;

    let local = Some(DeployEnv::StagingLocal);
    assert!(deploy::is_deployed(local) && !deploy::is_disposable(local));

    // JSON logs, secrets only from files. Rounds: forward_only is the
    // stand's temporary allowance (4-14 S4) until its worker runs in the
    // slot containers (after 4-07 S19b); staging and production refuse it.
    let pretty = invalid(&[
        ("METRILARK__ENV", "staging-local"),
        ("METRILARK__LOG__FORMAT", "pretty"),
    ]);
    assert!(
        pretty.iter().any(|e| e.starts_with("log.format")),
        "{pretty:?}"
    );
    let forward_only = JournalMaintSettings {
        local_slots: None,
        rounds: Some(RoundsMode::ForwardOnly),
    };
    assert_eq!(forward_only.rounds(local), Ok(RoundsMode::ForwardOnly));
    for refused in [DeployEnv::Staging, DeployEnv::Production] {
        assert_eq!(
            forward_only.rounds(Some(refused)),
            Err(RoundsRefused::ForwardOnlyDeployed),
            "{refused:?}"
        );
    }
    let inline = AuthSecret {
        value: Some(SecretString::from("fake-secret-32-characters-minimum")),
        file: None,
    };
    assert!(inline.resolve("auth.master", local).is_err());

    // The fake provider: staging-local and test only, its key from a file.
    let key_file = std::env::temp_dir().join(format!("mlk-s3-fake-key-{}", std::process::id()));
    std::fs::write(&key_file, "fake-test-signing-key-32-bytes!!").expect("key file");
    let key_path = key_file.to_str().expect("utf-8 path");
    let with_fake = |env_name: &str, key: (&str, &str)| {
        Settings::load_from(env(&[
            ("METRILARK__ENV", env_name),
            ("METRILARK__BILLING__PROVIDERS", r#"["fake"]"#),
            ("METRILARK__BILLING__FAKE__URL", "http://127.0.0.1:9300"),
            key,
        ]))
    };
    let file_key = ("METRILARK__BILLING__FAKE__SIGNING_KEY__FILE", key_path);
    let inline_key = (
        "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE",
        "fake-test-signing-key-32-bytes!!",
    );
    if deploy::FAKE_PROVIDERS_COMPILED {
        let settings = with_fake("staging-local", file_key).expect("fake is listed");
        assert_eq!(settings.billing.check_fake_build(settings.env), Ok(()));
        let inline = with_fake("staging-local", inline_key).expect("loads");
        assert_eq!(
            inline.billing.check_fake_build(inline.env),
            Err(FakeProvidersRefused::SigningKeyMissing),
            "an inline key is no key outside development/test"
        );
        for refused in ["staging", "production"] {
            let settings = with_fake(refused, file_key).expect("loads");
            assert_eq!(
                settings.billing.check_fake_build(settings.env),
                Err(FakeProvidersRefused::Environment),
                "{refused}"
            );
        }
    } else {
        for any in ["staging-local", "staging", "production"] {
            let Err(ConfigError::Invalid(errors)) = with_fake(any, file_key) else {
                panic!("{any}: a release build refuses `fake`");
            };
            assert!(
                errors.iter().any(|e| e.contains("fake-providers")),
                "{errors:?}"
            );
        }
    }
    std::fs::remove_file(&key_file).expect("remove key file");

    // D-3: SMTP without STARTTLS to loopback only, and AUTH stays required.
    let smtp = |env_name: &str, host: &str, with_user: bool| {
        let mut pairs = vec![
            ("METRILARK__ENV", env_name),
            ("METRILARK__AUTH__ORIGIN", "https://app.example.test"),
            ("METRILARK__AUTH__MASTER_KID", "1"),
            ("METRILARK__AUTH__PEPPER_KID", "1"),
            ("METRILARK__AUTH__SMTP__HOST", host),
            ("METRILARK__AUTH__SMTP__PORT", "1025"),
            ("METRILARK__AUTH__SMTP__FROM", "robot@example.test"),
            ("METRILARK__AUTH__SMTP__STARTTLS", "false"),
        ];
        if with_user {
            pairs.push((
                "METRILARK__AUTH__SMTP__USERNAME__FILE",
                "/run/secrets/smtp-user",
            ));
            pairs.push((
                "METRILARK__AUTH__SMTP__PASSWORD__FILE",
                "/run/secrets/smtp-pass",
            ));
        }
        let settings = Settings::load_from(env(&pairs)).expect("loads");
        match settings.auth.validate_api(settings.env) {
            Ok(()) => Vec::new(),
            Err(ConfigError::Invalid(errors)) => errors,
            Err(other) => panic!("{other:?}"),
        }
    };
    for host in ["127.0.0.1", "::1", "localhost"] {
        assert_eq!(
            smtp("staging-local", host, true),
            Vec::<String>::new(),
            "{host}"
        );
    }
    let starttls = |errors: Vec<String>| errors.iter().any(|e| e.starts_with("auth.smtp.starttls"));
    assert!(starttls(smtp("staging-local", "smtp.example.test", true)));
    assert!(starttls(smtp("staging", "127.0.0.1", true)));
    assert!(starttls(smtp("production", "127.0.0.1", true)));
    let no_user = smtp("staging-local", "127.0.0.1", false);
    assert!(
        no_user
            .iter()
            .any(|e| e.contains("authenticated SMTP required")),
        "{no_user:?}"
    );

    // D-4: an `http` lifecycle copy endpoint to loopback only.
    let copy = |env_name: &str, endpoint: &str| {
        let settings = Settings::load_from(env(&[
            ("METRILARK__ENV", env_name),
            ("METRILARK__LIFECYCLE_COPY__ENDPOINT", endpoint),
            ("METRILARK__LIFECYCLE_COPY__BUCKET", "evidence"),
            ("METRILARK__LIFECYCLE_COPY__REGION", "garage"),
        ]))
        .expect("loads");
        settings.lifecycle_copy.validate(settings.env).is_ok()
    };
    assert!(copy("staging-local", "http://127.0.0.1:3900"));
    assert!(copy("staging-local", "http://[::1]:3900"));
    assert!(copy("staging-local", "https://s3.example.test"));
    assert!(!copy("staging-local", "http://garage.example.test:3900"));
    assert!(!copy("staging", "http://127.0.0.1:3900"));
    assert!(!copy("production", "http://127.0.0.1:3900"));
}

#[test]
fn exports_bucket_follows_the_s3_endpoint_rule() {
    let exports = |env_name: &str, endpoint: &str, bucket: &str| {
        let settings = Settings::load_from(env(&[
            ("METRILARK__ENV", env_name),
            ("METRILARK__EXPORTS__ENDPOINT", endpoint),
            ("METRILARK__EXPORTS__BUCKET", bucket),
            ("METRILARK__EXPORTS__REGION", "garage"),
        ]))
        .expect("loads");
        match settings.exports.validate(settings.env) {
            Ok(()) => Vec::new(),
            Err(ConfigError::Invalid(errors)) => errors,
            Err(other) => panic!("{other:?}"),
        }
    };
    assert_eq!(
        exports("staging-local", "http://127.0.0.1:3900", "exports"),
        Vec::<String>::new()
    );
    assert_eq!(
        exports("production", "https://s3.example.test", "exports"),
        Vec::<String>::new()
    );
    for (env_name, endpoint) in [
        ("production", "http://127.0.0.1:3900"),
        ("staging-local", "http://garage.example.test:3900"),
        ("production", "https://key:secret@s3.example.test"),
    ] {
        let errors = exports(env_name, endpoint, "exports");
        assert!(
            errors.iter().any(|e| e.starts_with("exports.endpoint")),
            "{env_name} {endpoint}: {errors:?}"
        );
    }
    let errors = exports("production", "https://s3.example.test", " ");
    assert!(
        errors
            .iter()
            .any(|e| e == "exports.bucket: must not be empty")
    );
    let unset = Settings::load_from(env(&[])).expect("loads");
    assert!(
        unset.exports.validate(unset.env).is_err(),
        "empty by default"
    );
}
