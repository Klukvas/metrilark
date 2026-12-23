//! The `lifecycle/` copy bucket (ADR-0007 п. 11, ADR-0009).

use super::auth::AuthSecret;
use super::{ConfigError, require_non_empty, s3_endpoint_ok};
use crate::deploy::DeployEnv;
use serde::Deserialize;

/// The bucket of the copy, `registry/` and `lifecycle/` (ADR-0007 п. 11,
/// ADR-0009). Keys come from files outside development; an empty value stops
/// the process that needs the copy at start.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LifecycleCopySettings {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: AuthSecret,
    pub secret_access_key: AuthSecret,
}

impl Default for LifecycleCopySettings {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            bucket: String::new(),
            region: String::new(),
            path_style: true,
            access_key_id: AuthSecret::default(),
            secret_access_key: AuthSecret::default(),
        }
    }
}

impl LifecycleCopySettings {
    /// Only the local HTTP Garage stand has no version history. An omitted
    /// environment or a remote endpoint never enables this exception.
    pub fn is_local_garage(&self, env: Option<DeployEnv>) -> bool {
        url::Url::parse(&self.endpoint).ok().is_some_and(|url| {
            url.scheme() == "http"
                && url
                    .host_str()
                    .is_some_and(|host| crate::deploy::plain_loopback_allowed(env, host))
        })
    }

    /// The same rules for every process that touches the copy: the API
    /// (cancel), the worker (the runner's outbox and its read before a fence,
    /// 4-06 S13) and the CLI (`registry reconcile`, 4-07).
    pub fn validate(&self, env: Option<DeployEnv>) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        if !s3_endpoint_ok(&self.endpoint, env) {
            errors.push(
                "lifecycle_copy.endpoint: must be an https URL without credentials \
                 (http: development/test, or staging-local to a loopback host)"
                    .to_owned(),
            );
        }
        require_non_empty(&mut errors, "lifecycle_copy", "bucket", &self.bucket);
        require_non_empty(&mut errors, "lifecycle_copy", "region", &self.region);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}
