//! The `exports` bucket (ADR-0007 п. 9, 4-06 S8).

use super::auth::AuthSecret;
use super::{ConfigError, require_non_empty, s3_endpoint_ok};
use crate::deploy::DeployEnv;
use serde::Deserialize;

/// Where encrypted export files live: `METRILARK__EXPORTS__{ENDPOINT,BUCKET,
/// REGION,PATH_STYLE}` and the keys `…__ACCESS_KEY_ID__FILE`,
/// `…__SECRET_ACCESS_KEY__FILE` (`__VALUE` only locally). The bucket keeps no
/// object versions: the store refuses a versioned bucket at start.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportsSettings {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: AuthSecret,
    pub secret_access_key: AuthSecret,
}

impl Default for ExportsSettings {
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

impl ExportsSettings {
    /// Called by the processes that read or write export files.
    pub fn validate(&self, env: Option<DeployEnv>) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        if !s3_endpoint_ok(&self.endpoint, env) {
            errors.push(
                "exports.endpoint: must be an https URL without credentials \
                 (http: development/test, or staging-local to a loopback host)"
                    .to_owned(),
            );
        }
        require_non_empty(&mut errors, "exports", "bucket", &self.bucket);
        require_non_empty(&mut errors, "exports", "region", &self.region);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}
