//! ADR-0003: one poll per quarter hour, independent of the SMTP loop.
use metrilark_core::{config::AuthSettings, deploy::DeployEnv};
use metrilark_server::service::Job;
use metrilark_storage::mail::bounce::{Worker, unavailable};
use std::time::Duration;

const PERIOD: Duration = Duration::from_secs(15 * 60);

/// The explicit "no provider yet" value of `auth.bounce_provider`: the
/// templates of staging and production declare it until O-3 supplies the
/// adapter. The reader stays unavailable (the stale alert fires) and the key
/// file that is already mounted is not read.
const DISABLED: &str = "disabled";

fn disabled_job() -> Job {
    // Until O-3 there is no production adapter. Never claim a successful
    // empty poll, use SMTP credentials or implicitly select the fake.
    Box::new(|shutdown| {
        Box::pin(async move {
            super::every_until_shutdown(shutdown, PERIOD, || async { unavailable() }).await;
            Ok(())
        })
    })
}

/// A fixture is a stand-only setting of the fake provider.
#[cfg(feature = "fake-providers")]
fn fixture_given(config: &AuthSettings) -> bool {
    config.bounce_fixture.is_some()
}

#[cfg(not(feature = "fake-providers"))]
fn fixture_given(_: &AuthSettings) -> bool {
    false
}

/// True when the poll stays unavailable: no provider, or the explicit `disabled`.
fn is_disabled(config: &AuthSettings) -> Result<bool, &'static str> {
    match config.bounce_provider.as_deref() {
        None => {
            if config.bounce_read_key.value.is_some()
                || config.bounce_read_key.file.is_some()
                || fixture_given(config)
            {
                return Err("auth.bounce_provider");
            }
            Ok(true)
        }
        Some(DISABLED) if fixture_given(config) => Err("auth.bounce_provider"),
        Some(DISABLED) => Ok(true),
        Some(_) => Ok(false),
    }
}

pub(super) fn job(
    config: &AuthSettings,
    env: Option<DeployEnv>,
    worker: Worker,
) -> Result<Job, &'static str> {
    if is_disabled(config)? {
        return Ok(disabled_job());
    }
    let provider = config.bounce_provider.as_deref().unwrap_or_default();
    let key = config
        .bounce_read_key
        .resolve("auth.bounce_read_key", env)
        .map_err(|_| "auth.bounce_read_key")?;
    if metrilark_core::secret::given_secret(Some(&key)).is_none() {
        return Err("auth.bounce_read_key");
    }
    #[cfg(feature = "fake-providers")]
    if provider == "fake" && env.is_some_and(DeployEnv::allows_fake_providers) {
        let fixture = metrilark_core::secret::given_path(config.bounce_fixture.as_deref())
            .ok_or("auth.bounce_fixture")?;
        let feed = metrilark_storage::mail::bounce::fake::Fake::new(fixture.to_owned());
        return Ok(Box::new(move |shutdown| {
            Box::pin(async move {
                unavailable();
                super::every_until_shutdown(shutdown, PERIOD, || async {
                    // A blocked database must not freeze the last good sample.
                    if tokio::time::timeout(Duration::from_secs(120), worker.poll(&feed, &key))
                        .await
                        .is_err()
                    {
                        unavailable();
                    }
                })
                .await;
                Ok(())
            })
        }));
    }
    #[cfg(not(feature = "fake-providers"))]
    let _ = (provider, key, worker);
    Err("auth.bounce_provider")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(provider: Option<&str>, key_file: Option<&str>) -> AuthSettings {
        AuthSettings {
            bounce_provider: provider.map(str::to_owned),
            bounce_read_key: metrilark_core::config::AuthSecret {
                file: key_file.map(Into::into),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn no_provider_and_no_key_is_disabled() {
        assert_eq!(is_disabled(&settings(None, None)), Ok(true));
    }

    #[test]
    fn a_key_without_a_provider_is_refused() {
        assert_eq!(
            is_disabled(&settings(None, Some("/run/secrets/bounce-read-key"))),
            Err("auth.bounce_provider")
        );
    }

    #[test]
    fn disabled_ignores_the_mounted_key() {
        let config = settings(Some("disabled"), Some("/run/secrets/bounce-read-key"));
        assert_eq!(is_disabled(&config), Ok(true));
    }

    #[cfg(feature = "fake-providers")]
    #[test]
    fn disabled_with_a_fixture_is_refused() {
        let config = AuthSettings {
            bounce_fixture: Some("/var/empty/bounces.jsonl".into()),
            ..settings(Some("disabled"), None)
        };
        assert_eq!(is_disabled(&config), Err("auth.bounce_provider"));
    }

    #[test]
    fn any_other_provider_is_not_disabled() {
        assert_eq!(is_disabled(&settings(Some("fake"), None)), Ok(false));
        assert_eq!(is_disabled(&settings(Some("pending-o3"), None)), Ok(false));
    }

    /// The api of each environment loads from exactly the bounce keys the
    /// deploy template declares, with the provider from the values file, and
    /// its reader stays disabled in a build with or without `fake-providers`.
    #[test]
    fn deployed_templates_load_and_stay_disabled() {
        use metrilark_core::config::{EnvSource, Settings};
        let template = include_str!("../../../deploy/main.yml");
        assert!(template.contains(
            "METRILARK__AUTH__BOUNCE_PROVIDER: '${METRILARK_APP_BOUNCE_PROVIDER:?values}'"
        ));
        assert!(
            template
                .contains("METRILARK__AUTH__BOUNCE_READ_KEY__FILE: '/run/secrets/bounce-read-key'")
        );
        assert!(!template.contains("BOUNCE_FIXTURE"));
        let key_file = std::env::temp_dir().join(format!("bounce-read-key-{}", std::process::id()));
        std::fs::write(&key_file, "placeholder\n").expect("write key file");
        let environments = [
            (
                "staging",
                include_str!("../../../infra/envs/staging/values.toml"),
            ),
            (
                "production",
                include_str!("../../../infra/envs/production/values.toml"),
            ),
        ];
        for (name, values) in environments {
            let provider = values
                .lines()
                .find_map(|line| line.strip_prefix("bounce_provider = "))
                .map(|raw| raw.trim_matches('"'))
                .expect("values declare bounce_provider");
            let settings = Settings::load_from(EnvSource::Map(
                [
                    ("METRILARK__ENV", name),
                    ("METRILARK__AUTH__BOUNCE_PROVIDER", provider),
                    (
                        "METRILARK__AUTH__BOUNCE_READ_KEY__FILE",
                        key_file.to_str().expect("utf-8 path"),
                    ),
                ]
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            ))
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(is_disabled(&settings.auth), Ok(true), "{name}");
        }
        std::fs::remove_file(&key_file).expect("remove key file");
    }
}
