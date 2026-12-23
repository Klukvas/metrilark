//! How `restore verify` check 1 reads history (4-07 S23a decision (a)).
//! Every read goes by version, except on the local stand whose single-node
//! Garage keeps no versions: there, and only when the operator says so
//! explicitly, the current manifest and objects stand for the first version.
//! The exception needs all three: an environment that allows plain loopback
//! (development, test, staging-local), an http loopback endpoint, and
//! [`SINGLE_VERSION_STAND_KEY`] set to `true`. Staging and production refuse
//! the key as a configuration error instead of ignoring it.
use super::S3Bucket;
use metrilark_core::config::LifecycleCopySettings;
use metrilark_core::deploy::DeployEnv;

/// `true` enables the exception; unset or any other value reads by version.
pub const SINGLE_VERSION_STAND_KEY: &str = "METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND";
pub const HISTORY_CONFIGURATION_INVALID: &str = "restore_verify_configuration_invalid";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyHistory {
    Versioned,
    /// Asked for; still applies only to an http loopback endpoint.
    SingleVersionStand,
}

impl VerifyHistory {
    /// `value` is the raw [`SINGLE_VERSION_STAND_KEY`]. An unset environment
    /// stays strict without an error, as before the key existed.
    pub fn from_setting(value: Option<&str>, env: Option<DeployEnv>) -> Result<Self, &'static str> {
        match (value, env) {
            (Some(_), Some(env)) if !env.allows_plain_loopback() => {
                Err(HISTORY_CONFIGURATION_INVALID)
            }
            (Some("true"), _) => Ok(Self::SingleVersionStand),
            _ => Ok(Self::Versioned),
        }
    }

    fn single_version(self, settings: &LifecycleCopySettings, env: Option<DeployEnv>) -> bool {
        self == Self::SingleVersionStand && settings.is_local_garage(env)
    }
}

impl S3Bucket {
    /// The evidence bucket of check 1: the first version of each manifest.
    pub fn verify_evidence(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
        history: VerifyHistory,
    ) -> Result<Self, &'static str> {
        if !history.single_version(settings, env) {
            return Self::versioned_evidence(settings, env);
        }
        let mut bucket = Self::evidence(settings, env)?;
        bucket.require_history = false;
        Ok(bucket)
    }

    /// The copy's bucket of check 1: an entry without a version id is
    /// refused unless the stand exception is in force.
    pub fn verify_source(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
        history: VerifyHistory,
    ) -> Result<Self, &'static str> {
        let mut bucket = Self::source(settings, env)?;
        bucket.require_history = !history.single_version(settings, env);
        Ok(bucket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup_store::{ManifestHistory, VersionedSource};
    use metrilark_core::config::AuthSecret;

    /// A key file: deployed environments (staging-local) refuse inline keys.
    struct KeyFile(std::path::PathBuf);

    impl KeyFile {
        fn new(tag: &str) -> Self {
            let name = format!("mlk-s4-check1-{}-{tag}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, "fixture").expect("key file");
            Self(path)
        }
    }

    impl Drop for KeyFile {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).expect("remove key file");
        }
    }

    fn settings(endpoint: &str, key: &KeyFile) -> LifecycleCopySettings {
        let secret = || AuthSecret {
            value: None,
            file: Some(key.0.clone()),
        };
        LifecycleCopySettings {
            endpoint: endpoint.to_owned(),
            bucket: "copies".to_owned(),
            region: "test".to_owned(),
            access_key_id: secret(),
            secret_access_key: secret(),
            ..Default::default()
        }
    }

    fn single_version(endpoint: &str, env: DeployEnv, history: VerifyHistory) -> bool {
        let key = KeyFile::new(&format!("{env:?}-{history:?}-{}", endpoint.len()));
        let settings = settings(endpoint, &key);
        let evidence = S3Bucket::verify_evidence(&settings, Some(env), history).expect("evidence");
        let source = S3Bucket::verify_source(&settings, Some(env), history).expect("source");
        assert_eq!(
            ManifestHistory::reads_single_version(&evidence),
            VersionedSource::reads_single_version(&source)
        );
        ManifestHistory::reads_single_version(&evidence)
    }

    #[test]
    fn the_key_is_refused_where_plain_loopback_is_not_allowed() {
        for env in [DeployEnv::Staging, DeployEnv::Production] {
            for value in ["true", "false", ""] {
                assert_eq!(
                    VerifyHistory::from_setting(Some(value), Some(env)),
                    Err(HISTORY_CONFIGURATION_INVALID)
                );
            }
            assert_eq!(
                VerifyHistory::from_setting(None, Some(env)),
                Ok(VerifyHistory::Versioned)
            );
        }
    }

    #[test]
    fn only_an_explicit_true_asks_for_the_exception() {
        let local = Some(DeployEnv::StagingLocal);
        assert_eq!(
            VerifyHistory::from_setting(Some("true"), local),
            Ok(VerifyHistory::SingleVersionStand)
        );
        for value in [None, Some("false"), Some("TRUE"), Some("1"), Some("")] {
            assert_eq!(
                VerifyHistory::from_setting(value, local),
                Ok(VerifyHistory::Versioned)
            );
        }
        assert_eq!(
            VerifyHistory::from_setting(Some("true"), None),
            Ok(VerifyHistory::SingleVersionStand)
        );
    }

    #[test]
    fn the_exception_needs_a_loopback_http_endpoint_and_the_key() {
        let loopback = "http://127.0.0.1:3900";
        for env in [
            DeployEnv::Development,
            DeployEnv::Test,
            DeployEnv::StagingLocal,
        ] {
            assert!(single_version(
                loopback,
                env,
                VerifyHistory::SingleVersionStand
            ));
            assert!(!single_version(loopback, env, VerifyHistory::Versioned));
            assert!(!single_version(
                "https://s3.example.org",
                env,
                VerifyHistory::SingleVersionStand
            ));
        }
    }

    #[test]
    fn an_unset_environment_reads_by_version() {
        let key = KeyFile::new("unset");
        let settings = settings("https://s3.example.org", &key);
        let history = VerifyHistory::from_setting(Some("true"), None).expect("history");
        let evidence = S3Bucket::verify_evidence(&settings, None, history).expect("evidence");
        let source = S3Bucket::verify_source(&settings, None, history).expect("source");
        assert!(!ManifestHistory::reads_single_version(&evidence));
        assert!(!VersionedSource::reads_single_version(&source));
    }
}
