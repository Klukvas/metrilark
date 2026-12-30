//! API authentication settings: master keys, peppers, the suppression
//! key and SMTP, each secret from a value or a file.

mod google;

use super::{ConfigError, json_list};
use crate::deploy::DeployEnv;
use crate::secret::{self, SecretError};
use secrecy::SecretString;
use serde::Deserialize;
use std::path::PathBuf;

pub use google::GoogleSettings;

/// Secret sources stay redacted even when a complete settings value is debugged.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSecret {
    pub value: Option<SecretString>,
    pub file: Option<PathBuf>,
}

impl AuthSecret {
    pub fn resolve(
        &self,
        field: &str,
        env: Option<DeployEnv>,
    ) -> Result<SecretString, SecretError> {
        if crate::deploy::is_deployed(env) && secret::given_secret(self.value.as_ref()).is_some() {
            return Err(SecretError::Ambiguous {
                field: field.to_owned(),
            });
        }
        secret::resolve(field, self.value.as_ref(), self.file.as_deref())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthSettings {
    pub origin: String,
    #[serde(deserialize_with = "json_list")]
    pub trusted_proxies: Vec<std::net::IpAddr>,
    pub master_kid: u32,
    pub master: AuthSecret,
    pub previous_master_kid: Option<u32>,
    pub previous_master: AuthSecret,
    pub master_rotated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub pepper_kid: u32,
    pub pepper: AuthSecret,
    #[serde(deserialize_with = "json_list")]
    pub previous_peppers: Vec<PreviousPepperSettings>,
    pub suppression_key: AuthSecret,
    pub smtp: SmtpSettings,
    pub google: GoogleSettings,
    /// O-3 owns the production provider. An absent provider leaves the poll stale.
    pub bounce_provider: Option<String>,
    pub bounce_read_key: AuthSecret,
    #[cfg(feature = "fake-providers")]
    pub bounce_fixture: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviousPepperSettings {
    pub kid: u32,
    pub secret: AuthSecret,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub from: String,
    pub username: AuthSecret,
    pub password: AuthSecret,
    pub starttls: bool,
}

impl AuthSettings {
    /// Called only by the API: janitor workers never resolve master keys or peppers.
    pub fn validate_api(&self, env: Option<DeployEnv>) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        let valid_origin = url::Url::parse(&self.origin).ok().is_some_and(|url| {
            let secure = url.scheme() == "https"
                || (crate::deploy::is_disposable(env) && url.scheme() == "http");
            secure
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                // No query and no fragment. Slicing instead of `url.query()`: the
                // ClickHouse lint treats any `.query(` call in this file as a query.
                && url[url::Position::AfterPath..].is_empty()
                && url.origin().ascii_serialization() == self.origin
        });
        if !valid_origin {
            errors.push("auth.origin: must be an exact origin".to_owned());
        }
        if self.master_kid == 0 || self.pepper_kid == 0 {
            errors.push("auth: current key versions must be positive".to_owned());
        }
        let previous = self.previous_master_kid.is_some();
        if previous != self.master_rotated_at.is_some()
            || previous
                != (secret::given_secret(self.previous_master.value.as_ref()).is_some()
                    || secret::given_path(self.previous_master.file.as_deref()).is_some())
            || self.previous_master_kid == Some(self.master_kid)
            || self.previous_master_kid == Some(0)
            || self
                .master_rotated_at
                .is_some_and(|at| at > chrono::Utc::now())
        {
            errors
                .push("auth.previous_master: version, key and rotation time must agree".to_owned());
        }
        let mut kids = std::collections::BTreeSet::from([self.pepper_kid]);
        if self
            .previous_peppers
            .iter()
            .any(|p| p.kid == 0 || !kids.insert(p.kid))
        {
            errors.push("auth.previous_peppers: versions must be positive and unique".to_owned());
        }
        if self.smtp.host.trim().is_empty()
            || self.smtp.port == 0
            || self.smtp.from.trim().is_empty()
        {
            errors.push("auth.smtp: host, port and sender are required".to_owned());
        }
        // D-3 (4-14): staging-local talks to the stand's Mailpit on loopback
        // in plain text; AUTH below stays required there.
        let plain_allowed = crate::deploy::is_disposable(env)
            || crate::deploy::plain_loopback_allowed(env, self.smtp.host.trim());
        if !plain_allowed && !self.smtp.starttls {
            errors.push(
                "auth.smtp.starttls: required outside explicit development/test, \
                 except staging-local to a loopback host"
                    .to_owned(),
            );
        }
        let has_user = secret::given_secret(self.smtp.username.value.as_ref()).is_some()
            || secret::given_path(self.smtp.username.file.as_deref()).is_some();
        let has_password = secret::given_secret(self.smtp.password.value.as_ref()).is_some()
            || secret::given_path(self.smtp.password.file.as_deref()).is_some();
        if !crate::deploy::is_disposable(env) && !has_user {
            errors
                .push("auth.smtp: authenticated SMTP required outside development/test".to_owned());
        }
        if has_user != has_password {
            errors.push("auth.smtp: username and password must be paired".to_owned());
        }
        self.google.validate(&mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}
