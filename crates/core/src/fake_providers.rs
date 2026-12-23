//! Compiled only with the `fake-providers` feature (4-04): the `fake`
//! payment adapter and the `fake-provider` process live behind the same
//! feature in their own crates; this module holds what they share.
//!
//! `scripts/ci/release_features.py` looks for [`MARKER`] in binaries: present
//! in a build with the feature, absent from a release build.

/// Searched for verbatim in binaries by CI; keep in sync with the script.
pub const MARKER: &str = "MLK_FAKE_PROVIDERS_BUILD";

/// The marker, kept out of constant folding so it stays in the binary.
pub fn marker() -> &'static str {
    std::hint::black_box(MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{DeployEnv, FakeProvidersRefused, check_fake_providers};
    use secrecy::SecretString;

    #[test]
    fn marker_is_the_string_ci_searches_for() {
        assert_eq!(marker(), "MLK_FAKE_PROVIDERS_BUILD");
    }

    #[test]
    fn this_build_refuses_production_and_a_short_key() {
        let key = SecretString::from("k".repeat(32));
        assert_eq!(
            check_fake_providers(Some(DeployEnv::Production), Some(&key)),
            Err(FakeProvidersRefused::Environment)
        );
        assert_eq!(
            check_fake_providers(None, Some(&key)),
            Err(FakeProvidersRefused::Unset)
        );
        let short = SecretString::from("k".repeat(31));
        assert_eq!(
            check_fake_providers(Some(DeployEnv::Test), Some(&short)),
            Err(FakeProvidersRefused::SigningKeyTooShort)
        );
        assert_eq!(
            check_fake_providers(Some(DeployEnv::StagingLocal), Some(&key)),
            Ok(())
        );
    }
}
