//! The daily `ledger/` archive in the evidence bucket (ADR-0008 п. 7,
//! metering.md «Архив `ledger/`», 4-07 S9).

use super::auth::AuthSecret;
use super::{ConfigError, require_non_empty, s3_endpoint_ok};
use crate::deploy::DeployEnv;
use serde::Deserialize;

/// How the archive objects are locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerArchiveLockMode {
    /// S3 Object Lock in COMPLIANCE mode: the production evidence bucket.
    Compliance,
    /// A store without Object Lock (Garage on the stand): no lock is sent and
    /// the lock metric shows `substitute_lock_seconds`. Never in production.
    Substitute,
}

/// Off by default: the worker runs the archive only when it is configured.
/// Keys come from files outside development, like the lifecycle copy.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LedgerArchiveSettings {
    pub enabled: bool,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: AuthSecret,
    pub secret_access_key: AuthSecret,
    pub lock_mode: LedgerArchiveLockMode,
    /// Retention of a new object and of every extension (ADR-0008: 400 days).
    pub lock_days: u32,
    /// The monthly job extends objects whose lock ends sooner than this.
    pub extend_below_days: u32,
    pub substitute_lock_seconds: u64,
}

const LOCK_DAYS: u32 = 400;
const EXTEND_BELOW_DAYS: u32 = 60;

impl Default for LedgerArchiveSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            bucket: String::new(),
            region: String::new(),
            path_style: true,
            access_key_id: AuthSecret::default(),
            secret_access_key: AuthSecret::default(),
            lock_mode: LedgerArchiveLockMode::Compliance,
            lock_days: LOCK_DAYS,
            extend_below_days: EXTEND_BELOW_DAYS,
            substitute_lock_seconds: u64::from(LOCK_DAYS) * 86_400,
        }
    }
}

impl LedgerArchiveSettings {
    /// Checked only when the archive is enabled.
    pub fn validate(&self, env: Option<DeployEnv>) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        if !s3_endpoint_ok(&self.endpoint, env) {
            errors.push(
                "ledger_archive.endpoint: must be an https URL without credentials \
                 (http: development/test, or staging-local to a loopback host)"
                    .to_owned(),
            );
        }
        require_non_empty(&mut errors, "ledger_archive", "bucket", &self.bucket);
        require_non_empty(&mut errors, "ledger_archive", "region", &self.region);
        if self.lock_mode == LedgerArchiveLockMode::Substitute && env == Some(DeployEnv::Production)
        {
            errors.push(
                "ledger_archive.lock_mode: substitute is not allowed in production".to_owned(),
            );
        }
        if self.extend_below_days == 0 || self.extend_below_days >= self.lock_days {
            errors.push("ledger_archive.extend_below_days: must be in 1..lock_days".to_owned());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(mode: LedgerArchiveLockMode) -> LedgerArchiveSettings {
        LedgerArchiveSettings {
            enabled: true,
            endpoint: "https://evidence.example".to_owned(),
            bucket: "evidence".to_owned(),
            region: "garage".to_owned(),
            lock_mode: mode,
            ..LedgerArchiveSettings::default()
        }
    }

    #[test]
    fn substitute_lock_is_refused_in_production_only() {
        let substitute = configured(LedgerArchiveLockMode::Substitute);
        assert!(substitute.validate(Some(DeployEnv::Production)).is_err());
        assert!(substitute.validate(Some(DeployEnv::Staging)).is_ok());
        let compliance = configured(LedgerArchiveLockMode::Compliance);
        assert!(compliance.validate(Some(DeployEnv::Production)).is_ok());
    }

    #[test]
    fn extension_threshold_stays_below_the_lock() {
        let mut settings = configured(LedgerArchiveLockMode::Compliance);
        settings.extend_below_days = settings.lock_days;
        assert!(settings.validate(Some(DeployEnv::Production)).is_err());
    }
}
