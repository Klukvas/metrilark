//! `.env.example` is sourced as-is by developers (`set -a; source .env`) and
//! feeds both compose and the Rust binaries, so every `METRILARK__*` line in it
//! must load: an empty value is not "unset", it replaces the default with "".

use std::collections::HashMap;
use std::path::Path;

use metrilark_core::config::{ConfigError, EnvSource, RoundsMode, Settings};
use metrilark_core::deploy::DeployEnv;

fn example_environment() -> HashMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env.example");
    let text = std::fs::read_to_string(&path).expect(".env.example is readable");
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| key.starts_with("METRILARK__"))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn the_example_environment_loads_as_written() {
    let environment = example_environment();
    assert!(
        environment.len() >= 10,
        "the example lost its settings: {}",
        environment.len()
    );
    let settings =
        Settings::load_from(EnvSource::Map(environment)).expect("the example environment loads");
    assert_eq!(settings.env, Some(DeployEnv::Development));
    assert_eq!(
        settings.journal_maint.rounds(settings.env).ok(),
        Some(RoundsMode::ForwardOnly)
    );
    assert_eq!(
        settings.journal_sampler.volume_bytes.as_deref(),
        Some("42949672960")
    );
}

#[test]
fn a_compose_only_variable_must_not_look_like_a_setting() {
    // The standby port of dev compose was once named METRILARK__JOURNAL_STANDBY_PORT:
    // every binary that inherited it refused to start on the unknown section.
    let environment = HashMap::from([(
        "METRILARK__JOURNAL_STANDBY_PORT".to_owned(),
        "25434".to_owned(),
    )]);
    let error = Settings::load_from(EnvSource::Map(environment)).expect_err("unknown section");
    assert!(matches!(error, ConfigError::Load(_)), "{error}");
}
