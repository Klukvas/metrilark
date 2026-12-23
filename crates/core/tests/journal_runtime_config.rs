use metrilark_core::config::{
    EnvSource, JournalMaintSettings, RoundsMode, RoundsRefused, Settings,
};
use metrilark_core::deploy::{DeployEnv, TEST_HOOKS_COMPILED};
use std::collections::HashMap;

fn settings(pairs: &[(&str, &str)]) -> Result<Settings, metrilark_core::config::ConfigError> {
    Settings::load_from(EnvSource::Map(
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>(),
    ))
}

#[test]
fn missing_runtime_settings_load_without_inventing_values() {
    let settings = settings(&[]).expect("load");
    assert_eq!(settings.journal_sampler.volume_bytes, None);
    assert_eq!(settings.journal_sampler.instance_id, None);
    assert_eq!(settings.journal_maint.rounds, None);
    for (db, port, user, database, maximum) in [
        (
            &settings.journal_sampler_db,
            5433,
            "budget_sampler",
            "metrilark_journal",
            2,
        ),
        (
            &settings.journal_maint_db,
            5433,
            "journal_maint",
            "metrilark_journal",
            1,
        ),
        (
            &settings.journal_maint_standby_db,
            5434,
            "journal_maint",
            "metrilark_journal",
            1,
        ),
        (
            &settings.journal_worker_db,
            5433,
            "worker_reader",
            "metrilark_journal",
            2,
        ),
        (
            &settings.journal_ledger_db,
            5433,
            "ledger_journal",
            "metrilark_journal",
            2,
        ),
        (&settings.ledger_db, 5432, "ledger_writer", "metrilark", 2),
        (
            &settings.deletion_runner_db,
            5432,
            "cp_deletion_runner",
            "metrilark",
            2,
        ),
    ] {
        assert_eq!(
            (
                &*db.host,
                db.port,
                &*db.user,
                &*db.database,
                db.max_connections,
                db.acquire_timeout_ms
            ),
            ("127.0.0.1", port, user, database, maximum, 1000)
        );
    }
}

#[test]
fn numeric_volume_stays_a_string() {
    let settings = settings(&[
        ("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES", "42949672960"),
        ("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID", "dev-journal-1"),
        ("METRILARK__JOURNAL_MAINT__ROUNDS", "forward_only"),
    ])
    .expect("load");
    assert_eq!(
        settings.journal_sampler.volume_bytes.as_deref(),
        Some("42949672960")
    );
    assert_eq!(
        settings.journal_sampler.instance_id.as_deref(),
        Some("dev-journal-1")
    );
    assert_eq!(settings.journal_maint.rounds, Some(RoundsMode::ForwardOnly));
}

/// `forward_only` follows `allows_journal_forward_only`: development, test
/// and, temporarily (4-14 S4, until the stand runs its worker in the slot
/// containers after 4-07 S19b),
/// staging-local. Staging and production refuse it.
#[test]
fn rounds_are_explicit_and_forward_only_is_for_development_test_and_the_stand() {
    for env in [
        None,
        Some(DeployEnv::Development),
        Some(DeployEnv::Test),
        Some(DeployEnv::Staging),
        Some(DeployEnv::StagingLocal),
        Some(DeployEnv::Production),
    ] {
        assert_eq!(
            JournalMaintSettings::default().rounds(env),
            Err(RoundsRefused::Missing)
        );
        assert_eq!(
            JournalMaintSettings {
                local_slots: None,
                rounds: Some(RoundsMode::Enabled)
            }
            .rounds(env),
            Ok(RoundsMode::Enabled)
        );
        let allowed = match env {
            None => !TEST_HOOKS_COMPILED,
            Some(DeployEnv::Development | DeployEnv::Test | DeployEnv::StagingLocal) => true,
            Some(DeployEnv::Staging | DeployEnv::Production) => false,
        };
        assert_eq!(
            JournalMaintSettings {
                local_slots: None,
                rounds: Some(RoundsMode::ForwardOnly),
            }
            .rounds(env),
            if allowed {
                Ok(RoundsMode::ForwardOnly)
            } else {
                Err(RoundsRefused::ForwardOnlyDeployed)
            },
            "{env:?}"
        );
        // Of the accepted modes, only the deployed allowance is announced.
        assert_eq!(
            allowed
                && JournalMaintSettings::forward_only_is_temporary(RoundsMode::ForwardOnly, env),
            env == Some(DeployEnv::StagingLocal),
            "{env:?}"
        );
        assert!(!JournalMaintSettings::forward_only_is_temporary(
            RoundsMode::Enabled,
            env
        ));
    }
    for refused in [DeployEnv::Staging, DeployEnv::Production] {
        assert_eq!(
            JournalMaintSettings {
                local_slots: None,
                rounds: Some(RoundsMode::ForwardOnly),
            }
            .rounds(Some(refused)),
            Err(RoundsRefused::ForwardOnlyDeployed),
            "{refused:?}: no forward_only where keys must rotate"
        );
    }
    // The two refusals are told apart at start: a static code each.
    assert_eq!(
        RoundsRefused::Missing.code(),
        "journal_maint_rounds_missing"
    );
    assert_eq!(
        RoundsRefused::ForwardOnlyDeployed.code(),
        "journal_maint_forward_only_refused"
    );
    for refused in [RoundsRefused::Missing, RoundsRefused::ForwardOnlyDeployed] {
        assert!(refused.to_string().starts_with("journal_maint.rounds: "));
    }
    assert!(settings(&[("METRILARK__JOURNAL_MAINT__ROUNDS", "disabled")]).is_err());
}

#[test]
fn every_runtime_database_section_is_validated() {
    for section in [
        "JOURNAL_SAMPLER_DB",
        "JOURNAL_MAINT_DB",
        "JOURNAL_MAINT_STANDBY_DB",
    ] {
        for (key, value) in [
            ("HOST", ""),
            ("PORT", "0"),
            ("USER", ""),
            ("DATABASE", ""),
            ("MAX_CONNECTIONS", "0"),
            ("ACQUIRE_TIMEOUT_MS", "99"),
            ("ACQUIRE_TIMEOUT_MS", "2000"),
        ] {
            let name = format!("METRILARK__{section}__{key}");
            let error = settings(&[(&name, value)])
                .expect_err("invalid")
                .to_string();
            assert!(error.contains(&section.to_ascii_lowercase()), "{error}");
        }
    }
}
