//! Which environment a process runs in, and what a build may do there.

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use thiserror::Error;

/// `METRILARK__ENV`. Unset means development for an ordinary build; a build
/// with test hooks or fake providers requires it explicitly.
///
/// `staging-local` is the local stand (ticket 4-14): everything `staging`
/// requires, plus the `fake` payment provider. Rules ask the predicates below
/// instead of listing variants, so a new variant cannot silently fall out of
/// a deployed-only requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeployEnv {
    Development,
    Test,
    Staging,
    #[serde(rename = "staging-local")]
    StagingLocal,
    Production,
}

impl DeployEnv {
    /// The spelling `METRILARK__ENV` accepts.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Staging => "staging",
            Self::StagingLocal => "staging-local",
            Self::Production => "production",
        }
    }

    /// Nobody keeps its data or its secrets: relaxed rules apply.
    pub const fn is_disposable(self) -> bool {
        match self {
            Self::Development | Self::Test => true,
            Self::Staging | Self::StagingLocal | Self::Production => false,
        }
    }

    /// Runs like a deployment: every staging requirement applies.
    pub const fn is_deployed(self) -> bool {
        match self {
            Self::Staging | Self::StagingLocal | Self::Production => true,
            Self::Development | Self::Test => false,
        }
    }

    /// May run a build with the `fake` payment provider (4-04, D-1).
    pub const fn allows_fake_providers(self) -> bool {
        match self {
            Self::Test | Self::StagingLocal => true,
            Self::Development | Self::Staging | Self::Production => false,
        }
    }

    /// May talk to a peer on this machine without TLS: SMTP without
    /// STARTTLS, `http` object storage (4-14, D-3/D-4). The stand's Mailpit
    /// and Garage have no certificate the rustls trust store accepts, and a
    /// loopback peer never puts a secret on the network. A real deployment
    /// never may, whatever the host.
    pub const fn allows_plain_loopback(self) -> bool {
        match self {
            Self::Development | Self::Test | Self::StagingLocal => true,
            Self::Staging | Self::Production => false,
        }
    }

    /// May run the journal maintenance in `forward_only` (partitions ahead,
    /// no key rounds, key leaves never dropped). `staging-local` is a
    /// temporary allowance: `enabled` needs the readback actor under the PGDATA
    /// owner's uid in the slot containers (4-07 S19b), which the stand's
    /// native services cannot give. Remove it when the stand's worker runs
    /// there (4-14). Staging and production keep refusing: their journal
    /// must rotate keys.
    pub const fn allows_journal_forward_only(self) -> bool {
        match self {
            Self::Development | Self::Test | Self::StagingLocal => true,
            Self::Staging | Self::Production => false,
        }
    }
}

/// `localhost` or a loopback address, as a URL or settings spell the host
/// (`[::1]` with brackets included). A name that merely resolves to
/// loopback does not count: resolution can change after the check.
pub fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// A plain (non-TLS) connection to `host` is acceptable in `env`: the
/// environment allows it and the host is loopback. The loopback exception of
/// `staging-local` (4-14, D-3/D-4); `exports` (4-06) asks the same question.
/// Unset is refused: it fails closed like every other deployed-only rule.
pub fn plain_loopback_allowed(env: Option<DeployEnv>, host: &str) -> bool {
    env.is_some_and(DeployEnv::allows_plain_loopback) && is_loopback_host(host)
}

/// An explicit development or test environment. Unset is not disposable:
/// callers that treat unset as development say so themselves.
pub fn is_disposable(env: Option<DeployEnv>) -> bool {
    env.is_some_and(DeployEnv::is_disposable)
}

/// An explicit staging, staging-local or production environment.
pub fn is_deployed(env: Option<DeployEnv>) -> bool {
    env.is_some_and(DeployEnv::is_deployed)
}

/// Whether this build carries the `test-hooks` feature (ticket 1-11, G-26).
pub const TEST_HOOKS_COMPILED: bool = cfg!(feature = "test-hooks");

/// Whether this build carries the `fake-providers` feature (4-04).
pub const FAKE_PROVIDERS_COMPILED: bool = cfg!(feature = "fake-providers");

/// The shortest fake signing key accepted, in bytes (OpenAPI `receiveBillingWebhook`).
pub const FAKE_SIGNING_KEY_MIN_BYTES: usize = 32;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TestHooksRefused {
    #[error(
        "this build has the `test-hooks` feature and refuses to start with env = production; \
         deploy a release build"
    )]
    Production,
    #[error(
        "this build has the `test-hooks` feature and refuses to start with env = staging-local: \
         the stand runs a release build (D-2)"
    )]
    StagingLocal,
    #[error(
        "this build has the `test-hooks` feature and needs METRILARK__ENV set explicitly \
         (development, test or staging)"
    )]
    Unset,
}

impl TestHooksRefused {
    /// Static diagnostic code, the same in every binary.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Production => "production_refused",
            Self::StagingLocal => "staging_local_refused",
            Self::Unset => "environment_required",
        }
    }
}

/// A build with test hooks starts only where someone said it may: an
/// explicit environment other than production and the stand. Fails closed
/// when unset.
pub fn check_test_hooks(env: Option<DeployEnv>) -> Result<(), TestHooksRefused> {
    hooks_allowed(env, TEST_HOOKS_COMPILED)
}

fn hooks_allowed(env: Option<DeployEnv>, compiled: bool) -> Result<(), TestHooksRefused> {
    match (compiled, env) {
        (false, _) => Ok(()),
        (true, None) => Err(TestHooksRefused::Unset),
        (true, Some(DeployEnv::Production)) => Err(TestHooksRefused::Production),
        (true, Some(DeployEnv::StagingLocal)) => Err(TestHooksRefused::StagingLocal),
        (true, Some(DeployEnv::Development | DeployEnv::Test | DeployEnv::Staging)) => Ok(()),
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FakeProvidersRefused {
    #[error(
        "this build has the `fake-providers` feature and needs METRILARK__ENV set explicitly \
         (test or staging-local)"
    )]
    Unset,
    #[error(
        "this build has the `fake-providers` feature and starts only with env = test or \
         staging-local; deploy a release build"
    )]
    Environment,
    #[error("this build has the `fake-providers` feature and needs billing.fake.signing_key")]
    SigningKeyMissing,
    #[error("billing.fake.signing_key: must be at least {FAKE_SIGNING_KEY_MIN_BYTES} bytes")]
    SigningKeyTooShort,
}

impl FakeProvidersRefused {
    /// Static diagnostic code; never carries the key.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unset => "environment_required",
            Self::Environment => "environment_refused",
            Self::SigningKeyMissing => "signing_key_missing",
            Self::SigningKeyTooShort => "signing_key_too_short",
        }
    }
}

/// A build with the fake payment provider starts only in `test` or
/// `staging-local`, and only with a signing key of at least 32 bytes: the
/// fake has no default key (4-04, D-1). `signing_key` is `None` when it is
/// absent or could not be read.
pub fn check_fake_providers(
    env: Option<DeployEnv>,
    signing_key: Option<&SecretString>,
) -> Result<(), FakeProvidersRefused> {
    fakes_allowed(
        env,
        signing_key.map(|key| key.expose_secret().len()),
        FAKE_PROVIDERS_COMPILED,
    )
}

/// The environment half of [`check_fake_providers`], for a process that
/// carries the feature but no fake adapter and so no signing key (the
/// journal guard of `metrilark`).
pub fn check_fake_providers_environment(
    env: Option<DeployEnv>,
) -> Result<(), FakeProvidersRefused> {
    fakes_environment_allowed(env, FAKE_PROVIDERS_COMPILED)
}

fn fakes_environment_allowed(
    env: Option<DeployEnv>,
    compiled: bool,
) -> Result<(), FakeProvidersRefused> {
    match (compiled, env) {
        (false, _) => Ok(()),
        (true, None) => Err(FakeProvidersRefused::Unset),
        (true, Some(env)) if env.allows_fake_providers() => Ok(()),
        (true, Some(_)) => Err(FakeProvidersRefused::Environment),
    }
}

fn fakes_allowed(
    env: Option<DeployEnv>,
    key_bytes: Option<usize>,
    compiled: bool,
) -> Result<(), FakeProvidersRefused> {
    if !compiled {
        return Ok(());
    }
    fakes_environment_allowed(env, compiled)?;
    match key_bytes {
        None => Err(FakeProvidersRefused::SigningKeyMissing),
        Some(bytes) if bytes < FAKE_SIGNING_KEY_MIN_BYTES => {
            Err(FakeProvidersRefused::SigningKeyTooShort)
        }
        Some(_) => Ok(()),
    }
}

/// Logs a warning with the build marker when test hooks or fake providers
/// are compiled in, so such a process is visible in any log it writes.
/// No-op for a release build.
pub fn announce_build() {
    #[cfg(feature = "test-hooks")]
    tracing::warn!(
        build = crate::test_hooks::marker(),
        "test hooks are compiled in: never deploy this build"
    );
    #[cfg(feature = "fake-providers")]
    tracing::warn!(
        build = crate::fake_providers::marker(),
        "fake payment providers are compiled in: never deploy this build"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [DeployEnv; 5] = [
        DeployEnv::Development,
        DeployEnv::Test,
        DeployEnv::Staging,
        DeployEnv::StagingLocal,
        DeployEnv::Production,
    ];

    #[test]
    fn hooks_need_an_explicit_environment_other_than_production() {
        assert_eq!(
            hooks_allowed(Some(DeployEnv::Production), true),
            Err(TestHooksRefused::Production)
        );
        assert_eq!(hooks_allowed(None, true), Err(TestHooksRefused::Unset));
        for env in [DeployEnv::Development, DeployEnv::Test, DeployEnv::Staging] {
            assert_eq!(hooks_allowed(Some(env), true), Ok(()));
        }
    }

    #[test]
    fn test_hooks_refuses_staging_local() {
        assert_eq!(
            hooks_allowed(Some(DeployEnv::StagingLocal), true),
            Err(TestHooksRefused::StagingLocal)
        );
    }

    #[test]
    fn release_builds_start_everywhere() {
        for env in ALL.map(Some).into_iter().chain([None]) {
            assert_eq!(hooks_allowed(env, false), Ok(()));
            assert_eq!(fakes_allowed(env, None, false), Ok(()));
        }
    }

    #[test]
    fn fake_providers_refuse_outside_test_and_staging_local() {
        let key = Some(FAKE_SIGNING_KEY_MIN_BYTES);
        assert_eq!(
            fakes_allowed(None, key, true),
            Err(FakeProvidersRefused::Unset)
        );
        for env in [
            DeployEnv::Development,
            DeployEnv::Staging,
            DeployEnv::Production,
        ] {
            assert_eq!(
                fakes_allowed(Some(env), key, true),
                Err(FakeProvidersRefused::Environment),
                "{env:?}"
            );
        }
        for env in [DeployEnv::Test, DeployEnv::StagingLocal] {
            assert_eq!(fakes_allowed(Some(env), key, true), Ok(()), "{env:?}");
        }
    }

    #[test]
    fn the_environment_half_follows_the_same_predicate() {
        assert_eq!(
            fakes_environment_allowed(None, true),
            Err(FakeProvidersRefused::Unset)
        );
        for env in ALL {
            let expected = if env.allows_fake_providers() {
                Ok(())
            } else {
                Err(FakeProvidersRefused::Environment)
            };
            assert_eq!(
                fakes_environment_allowed(Some(env), true),
                expected,
                "{env:?}"
            );
            assert_eq!(fakes_environment_allowed(Some(env), false), Ok(()));
        }
    }

    #[test]
    fn fake_providers_need_a_signing_key_of_32_bytes() {
        let env = Some(DeployEnv::Test);
        assert_eq!(
            fakes_allowed(env, None, true),
            Err(FakeProvidersRefused::SigningKeyMissing)
        );
        assert_eq!(
            fakes_allowed(env, Some(31), true),
            Err(FakeProvidersRefused::SigningKeyTooShort)
        );
        assert_eq!(fakes_allowed(env, Some(32), true), Ok(()));
    }

    /// One row per variant: a new variant has to be placed by hand.
    #[test]
    fn predicates_table() {
        let table = [
            (DeployEnv::Development, true, false, false, true, true),
            (DeployEnv::Test, true, false, true, true, true),
            (DeployEnv::Staging, false, true, false, false, false),
            (DeployEnv::StagingLocal, false, true, true, true, true),
            (DeployEnv::Production, false, true, false, false, false),
        ];
        assert_eq!(table.map(|row| row.0), ALL);
        for (env, disposable, deployed, fakes, plain_loopback, forward_only) in table {
            assert_eq!(env.is_disposable(), disposable, "{env:?}");
            assert_eq!(env.is_deployed(), deployed, "{env:?}");
            assert_eq!(env.allows_fake_providers(), fakes, "{env:?}");
            assert_eq!(env.allows_plain_loopback(), plain_loopback, "{env:?}");
            assert_eq!(env.allows_journal_forward_only(), forward_only, "{env:?}");
            assert_eq!(
                plain_loopback_allowed(Some(env), "127.0.0.1"),
                plain_loopback,
                "{env:?}"
            );
            assert!(
                !plain_loopback_allowed(Some(env), "smtp.example.test"),
                "{env:?}: never off loopback"
            );
        }
        assert!(!is_disposable(None));
        assert!(!is_deployed(None));
        assert!(!plain_loopback_allowed(None, "127.0.0.1"));
    }

    #[test]
    fn loopback_hosts_are_literal() {
        for host in [
            "127.0.0.1",
            "127.0.0.2",
            "::1",
            "[::1]",
            "localhost",
            "LOCALHOST",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "",
            "10.0.0.1",
            "0.0.0.0",
            "::",
            "[::]",
            "localhost.example.test",
            "app.metrilark.localhost",
            "127.0.0.1.example.test",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    /// 4-14 S4: the only deployed environment with `forward_only` is the
    /// stand, and only until the standby adapter (4-07, 4-09).
    #[test]
    fn journal_forward_only_among_deployed_is_staging_local_only() {
        let deployed: Vec<_> = ALL
            .into_iter()
            .filter(|env| env.is_deployed() && env.allows_journal_forward_only())
            .collect();
        assert_eq!(deployed, [DeployEnv::StagingLocal]);
        assert!(!DeployEnv::Staging.allows_journal_forward_only());
        assert!(!DeployEnv::Production.allows_journal_forward_only());
    }

    /// D-3/D-4: staging-local gets the plain loopback transport; staging and
    /// production never do, and staging-local never off loopback.
    #[test]
    fn plain_loopback_is_staging_local_on_loopback_only_among_deployed() {
        let local = Some(DeployEnv::StagingLocal);
        assert!(plain_loopback_allowed(local, "127.0.0.1"));
        assert!(plain_loopback_allowed(local, "[::1]"));
        assert!(plain_loopback_allowed(local, "localhost"));
        assert!(!plain_loopback_allowed(local, "10.0.0.1"));
        assert!(!plain_loopback_allowed(local, "mail.example.test"));
        for env in [DeployEnv::Staging, DeployEnv::Production] {
            assert!(!plain_loopback_allowed(Some(env), "127.0.0.1"), "{env:?}");
            assert!(!plain_loopback_allowed(Some(env), "localhost"), "{env:?}");
        }
    }

    #[test]
    fn staging_local_is_spelled_with_a_hyphen() {
        #[derive(Deserialize)]
        struct Holder {
            env: DeployEnv,
        }
        let parsed: Holder =
            serde_json::from_str(r#"{"env":"staging-local"}"#).expect("staging-local parses");
        assert_eq!(parsed.env, DeployEnv::StagingLocal);
        assert!(serde_json::from_str::<Holder>(r#"{"env":"staginglocal"}"#).is_err());
    }
}
