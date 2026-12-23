//! Compiled only with the `test-hooks` feature. Hooks for ingestion (2-02)
//! and reports (3-04) live in their own crates behind the same feature; this
//! module holds what they share.
//!
//! `scripts/ci/release_features.py` looks for [`MARKER`] in binaries: present
//! in a build with the feature, absent from a release build.

/// Searched for verbatim in binaries by CI; keep in sync with the script.
pub const MARKER: &str = "MLK_TEST_HOOKS_BUILD";

/// The marker, kept out of constant folding so it stays in the binary.
pub fn marker() -> &'static str {
    std::hint::black_box(MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_is_the_string_ci_searches_for() {
        assert_eq!(marker(), "MLK_TEST_HOOKS_BUILD");
    }

    #[test]
    fn this_build_refuses_production_and_an_unset_environment() {
        use crate::deploy::{DeployEnv, TestHooksRefused, check_test_hooks};
        assert_eq!(
            check_test_hooks(Some(DeployEnv::Production)),
            Err(TestHooksRefused::Production)
        );
        assert_eq!(check_test_hooks(None), Err(TestHooksRefused::Unset));
        assert_eq!(check_test_hooks(Some(DeployEnv::Test)), Ok(()));
    }
}
