//! Private service entry point for the root launcher's foreground children.
//! Never read an operator profile, accept connection arguments or start a
//! long-running worker. Only the authenticated service resolves its password.
use metrilark_core::deploy::{self, DeployEnv};
use metrilark_ingestion::budget_sampler::seed::sink_actor::launch::{Channel, Program};
use metrilark_ops::restore::services::profile;

const REFUSED: &str = "recovery_service_refused";
const INVALID: &str = "recovery_service_configuration_invalid";

fn environment(value: Option<&str>) -> Result<DeployEnv, &'static str> {
    let env: DeployEnv =
        serde_json::from_value(serde_json::Value::String(value.ok_or(INVALID)?.to_owned()))
            .map_err(|_| INVALID)?;
    deploy::check_test_hooks(Some(env)).map_err(|e| e.code())?;
    deploy::check_fake_providers_environment(Some(env)).map_err(|e| e.code())?;
    Ok(env)
}

pub(super) fn command(mode: &str) -> Result<(), &'static str> {
    let program = profile::program(mode).ok_or("invalid_arguments")?;
    environment(std::env::var("METRILARK__ENV").ok().as_deref())?;
    crate::failover::block_on(direct(program))
}

pub(super) fn compare() -> Result<(), &'static str> {
    if environment(std::env::var("METRILARK__ENV").ok().as_deref())? != DeployEnv::Test
        || std::env::vars_os().any(|(key, _)| key != "METRILARK__ENV")
    {
        return Err(REFUSED);
    }
    crate::failover::block_on(async {
        metrilark_ops::host::recovery::compare_worker()
            .await
            .map_err(|_| REFUSED)
    })
}

pub(super) fn retained() -> Result<(), &'static str> {
    if environment(std::env::var("METRILARK__ENV").ok().as_deref())? != DeployEnv::Test
        || std::env::vars_os().any(|(key, _)| key != "METRILARK__ENV")
    {
        return Err(REFUSED);
    }
    crate::failover::block_on(async {
        metrilark_ops::host::recovery::retained_reader()
            .await
            .map_err(|_| REFUSED)
    })
}

pub(super) fn actor() -> Result<(), &'static str> {
    environment(std::env::var("METRILARK__ENV").ok().as_deref())?;
    if std::env::vars_os().any(|(key, _)| key != "METRILARK__ENV") {
        return Err(REFUSED);
    }
    crate::failover::block_on(async {
        metrilark_ops::host::recovery::actor()
            .await
            .map_err(|_| REFUSED)
    })
}

fn database(profile: profile::Profile) -> metrilark_core::config::PostgresSettings {
    metrilark_core::config::PostgresSettings {
        host: profile.host,
        port: profile.port,
        user: profile.login.user().to_owned(),
        database: profile.database,
        max_connections: 1,
        acquire_timeout_ms: 5000,
        password: None,
        password_file: Some(profile.login.password_file().into()),
    }
}

fn service_profile(program: Program) -> Result<profile::Profile, &'static str> {
    let mut fields = Vec::new();
    for (name, value) in std::env::vars_os() {
        if name == "METRILARK__ENV" {
            continue;
        }
        fields.push((
            name.into_string().map_err(|_| INVALID)?,
            value.into_string().map_err(|_| INVALID)?,
        ));
    }
    profile::Profile::parse(program, fields).ok_or(INVALID)
}

pub(super) fn probe() -> Result<(), &'static str> {
    let name = std::env::var("METRILARK__ENV").map_err(|_| INVALID)?;
    environment(Some(&name))?;
    if name != "test" {
        return Err(REFUSED);
    }
    crate::failover::block_on(async {
        let worker = metrilark_ops::host::recovery::ProbeWorker::accept()
            .await
            .map_err(|_| REFUSED)?;
        let profile = service_profile(Program::WorkerSeal)?;
        let section = profile.login.section();
        let pool = metrilark_storage::postgres::lazy_pool(&database(profile), section)
            .map_err(|_| REFUSED)?;
        worker.reply(&pool).await.map_err(|_| REFUSED)
    })
}

async fn direct(program: Program) -> Result<(), &'static str> {
    use metrilark_ops::restore::services;
    use metrilark_storage::postgres;

    let channel = Channel::direct(program).await.map_err(|_| REFUSED)?;
    let profile = service_profile(program)?;
    let section = profile.login.section();
    let settings = database(profile);
    let pool = postgres::lazy_pool(&settings, section).map_err(|_| REFUSED)?;
    match program {
        Program::WorkerSeal | Program::WorkerActuals | Program::WorkerHours => {
            services::worker(channel, program, &pool).await
        }
        Program::JournalHold => services::journal_source(channel, &pool).await,
        Program::JournalConfirm => services::journal_confirmation(channel, &pool).await,
        Program::JournalHours => services::journal_live_hours(channel, &pool).await,
    }
    .map_err(|_| REFUSED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_storage::postgres;
    use profile::Profile;
    fn fields(section: &str) -> Vec<(String, String)> {
        [
            ("HOST", "127.0.0.1"),
            ("PORT", "5432"),
            ("DATABASE", "restore-fixture"),
        ]
        .map(|(k, v)| (format!("METRILARK__{section}__{k}"), v.to_owned()))
        .to_vec()
    }

    #[tokio::test]
    async fn one_known_login_per_service_including_live_hours() {
        for (mode, program, section, user, path) in [
            (
                "worker-seal",
                Program::WorkerSeal,
                "LEDGER_DB",
                "ledger_writer",
                "control-pg-ledger-writer",
            ),
            (
                "worker-actuals",
                Program::WorkerActuals,
                "LEDGER_DB",
                "ledger_writer",
                "control-pg-ledger-writer",
            ),
            (
                "worker-hours",
                Program::WorkerHours,
                "LEDGER_DB",
                "ledger_writer",
                "control-pg-ledger-writer",
            ),
            (
                "journal-hold",
                Program::JournalHold,
                "JOURNAL_SAMPLER_DB",
                "budget_sampler",
                "journal-budget-sampler",
            ),
            (
                "journal-confirm",
                Program::JournalConfirm,
                "JOURNAL_SAMPLER_DB",
                "budget_sampler",
                "journal-budget-sampler",
            ),
            (
                "journal-hours",
                Program::JournalHours,
                "JOURNAL_SAMPLER_DB",
                "budget_sampler",
                "journal-budget-sampler",
            ),
        ] {
            assert_eq!(profile::program(mode), Some(program));
            let parsed = Profile::parse(program, fields(section)).expect("profile");
            assert!(!format!("{parsed:?}").contains("restore-fixture"));
            let mut cfg = database(parsed);
            assert_eq!(cfg.user, user);
            assert_eq!(cfg.max_connections, 1);
            assert!(cfg.password.is_none());
            assert_eq!(
                cfg.password_file.take().expect("fixed file"),
                std::path::Path::new("/run/secrets").join(path)
            );
            cfg.password = Some("test-only".to_owned().into());
            let opts = postgres::connect_options(&cfg, "fixture").expect("synthetic settings");
            assert_eq!(opts.get_username(), user);
            assert_eq!(opts.get_database(), Some("restore-fixture"));
            let pool = postgres::lazy_pool(&cfg, "fixture").expect("lazy");
            assert_eq!(pool.connect_options().get_username(), user);
            assert_eq!(pool.size(), 0);
            for other in [
                "CONTROL_DB",
                "FAILOVER_DB",
                "RESTORE_DB",
                "JOURNAL_SAMPLER_DB",
                "LEDGER_DB",
            ] {
                if other != section {
                    assert!(Profile::parse(program, fields(other)).is_none());
                }
            }
        }
        assert!(Profile::parse(Program::JournalHours, []).is_none());
    }

    #[test]
    fn rejects_ambient_or_ambiguous_connections_and_credential_overrides() {
        for key in [
            "PGOPTIONS",
            "PGSERVICE",
            "PGPASSFILE",
            "METRILARK__CONTROL_DB__HOST",
            "METRILARK__LEDGER_DB__PASSWORD",
            "METRILARK__LEDGER_DB__PASSWORD_FILE",
            "METRILARK__LEDGER_DB__USER",
            "METRILARK__LEDGER_DB__HOST",
            "METRILARK__LEDGER_DB__PORT",
            "METRILARK__LEDGER_DB__DATABASE",
            "METRILARK__JOURNAL_SAMPLER_DB__PASSWORD",
            "METRILARK__JOURNAL_SAMPLER_DB__PASSWORD_FILE",
            "METRILARK__JOURNAL_SAMPLER_DB__USER",
            "METRILARK__JOURNAL_SAMPLER_DB__HOST",
            "METRILARK__JOURNAL_SAMPLER_DB__PORT",
            "METRILARK__JOURNAL_SAMPLER_DB__DATABASE",
        ] {
            for (program, section) in [
                (Program::WorkerSeal, "LEDGER_DB"),
                (Program::WorkerHours, "LEDGER_DB"),
                (Program::JournalHours, "JOURNAL_SAMPLER_DB"),
            ] {
                let mut pairs = fields(section);
                pairs.push((key.to_owned(), "unexpected".into()));
                assert!(Profile::parse(program, pairs).is_none());
            }
        }
        for (idx, bad) in [
            (0, ""),
            (0, "localhost,other"),
            (0, "/tmp"),
            (0, "host:5432"),
            (0, "a..b"),
            (1, "0"),
            (1, "65536"),
            (1, "-42"),
            (2, ""),
            (2, "foo?options=x"),
        ] {
            for (program, section) in [
                (Program::WorkerActuals, "LEDGER_DB"),
                (Program::WorkerHours, "LEDGER_DB"),
                (Program::JournalHours, "JOURNAL_SAMPLER_DB"),
            ] {
                let mut pairs = fields(section);
                pairs[idx].1 = bad.into();
                assert!(Profile::parse(program, pairs).is_none());
            }
        }
        for name in [
            "",
            "worker",
            "worker-seal ",
            "--config",
            "../../worker",
            "journal-hold --uid 0",
        ] {
            assert!(profile::program(name).is_none());
        }
        assert!(environment(None).is_err());
        assert!(environment(Some("unknown")).is_err());
        assert_eq!(environment(Some("test")), Ok(DeployEnv::Test));
        if deploy::TEST_HOOKS_COMPILED || deploy::FAKE_PROVIDERS_COMPILED {
            assert!(environment(Some("production")).is_err());
        }
    }
}
