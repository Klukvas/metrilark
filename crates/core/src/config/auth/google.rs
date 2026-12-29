//! `[auth.google]`: sign-in with Google (ADR-0014). Off by default.

use super::AuthSecret;
use crate::deploy::DeployEnv;
use crate::secret;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

/// The literal that switches the sign-in off, and the default.
const OFF: &str = "off";
const CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";
/// Google issues longer secrets; a shorter one is a cut or a placeholder.
const SECRET_MIN_BYTES: usize = 16;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoogleSettings {
    /// `off` or the public identifier of the web client.
    pub client_id: String,
    pub client_secret: AuthSecret,
    /// Loopback stand-in for Google, tests and the local stand only.
    #[cfg(feature = "fake-providers")]
    pub fake_url: Option<String>,
}

impl Default for GoogleSettings {
    fn default() -> Self {
        Self {
            client_id: OFF.to_owned(),
            client_secret: AuthSecret::default(),
            #[cfg(feature = "fake-providers")]
            fake_url: None,
        }
    }
}

impl GoogleSettings {
    pub fn is_enabled(&self) -> bool {
        self.client_id != OFF
    }

    /// The error names the field and never quotes a value.
    pub fn resolve_secret(&self, env: Option<DeployEnv>) -> Result<SecretString, &'static str> {
        const FIELD: &str = "auth.google.client_secret";
        let secret = self.client_secret.resolve(FIELD, env).map_err(|_| FIELD)?;
        let value = secret.expose_secret();
        let shaped = value.len() >= SECRET_MIN_BYTES && value.bytes().all(|b| b.is_ascii_graphic());
        if shaped { Ok(secret) } else { Err(FIELD) }
    }

    /// A secret beside `off` is fine: it waits for the client to be switched on.
    pub(super) fn validate(&self, errors: &mut Vec<String>) {
        if !self.is_enabled() {
            return;
        }
        if !is_client_id(&self.client_id) {
            errors.push(format!(
                "auth.google.client_id: must be `off` or <number>-<id>{CLIENT_ID_SUFFIX}"
            ));
        }
        let given = secret::given_secret(self.client_secret.value.as_ref()).is_some()
            || secret::given_path(self.client_secret.file.as_deref()).is_some();
        if !given {
            errors.push("auth.google.client_secret: required with a client_id".to_owned());
        }
        #[cfg(feature = "fake-providers")]
        if self
            .fake_url
            .as_deref()
            .is_some_and(|url| !is_loopback(url))
        {
            errors.push("auth.google.fake_url: must be http://127.0.0.1:<port>".to_owned());
        }
    }
}

fn is_client_id(value: &str) -> bool {
    value
        .strip_suffix(CLIENT_ID_SUFFIX)
        .and_then(|prefix| prefix.split_once('-'))
        .is_some_and(|(number, id)| {
            !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[cfg(feature = "fake-providers")]
fn is_loopback(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port > 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "123-abc9.apps.googleusercontent.com";
    const SECRET: &str = "fixture-secret-0123";

    fn settings(client_id: &str, secret: Option<&str>) -> GoogleSettings {
        let mut settings = GoogleSettings::default();
        client_id.clone_into(&mut settings.client_id);
        settings.client_secret.value = secret.map(SecretString::from);
        settings
    }
    fn errors(settings: &GoogleSettings) -> Vec<String> {
        let mut errors = Vec::new();
        settings.validate(&mut errors);
        errors
    }

    #[test]
    fn it_is_off_by_default_and_a_waiting_secret_changes_nothing() {
        for settings in [GoogleSettings::default(), settings(OFF, Some(SECRET))] {
            assert!(!settings.is_enabled());
            assert!(errors(&settings).is_empty());
        }
    }

    #[test]
    fn a_client_needs_its_secret() {
        assert!(errors(&settings(ID, Some(SECRET))).is_empty());
        let missing = errors(&settings(ID, None));
        assert_eq!(missing.len(), 1);
        assert!(missing[0].starts_with("auth.google.client_secret:"));
    }

    #[test]
    fn a_wrong_identifier_is_refused_without_quoting_it() {
        for id in [
            "",
            "OFF",
            "-abc.apps.googleusercontent.com",
            "123-.apps.googleusercontent.com",
            "123-ABC.apps.googleusercontent.com",
            "123-abc.apps.googleusercontent.com.evil.test",
            "123-abc.evil.test",
            " 123-abc.apps.googleusercontent.com",
        ] {
            let errors = errors(&settings(id, Some(SECRET)));
            assert_eq!(errors.len(), 1, "{id}");
            assert!(errors[0].starts_with("auth.google.client_id:"));
            assert!(id.is_empty() || id == "OFF" || !errors[0].contains(id));
        }
    }

    #[test]
    fn an_unfit_secret_is_refused_by_name_only() {
        for secret in ["short", "with a space inside it"] {
            let error = settings(ID, Some(secret)).resolve_secret(Some(DeployEnv::Test));
            assert_eq!(error.err(), Some("auth.google.client_secret"));
        }
        let inline = settings(ID, Some(SECRET));
        assert!(inline.resolve_secret(Some(DeployEnv::Test)).is_ok());
        assert!(
            inline.resolve_secret(Some(DeployEnv::Production)).is_err(),
            "deployed environments take the secret from a file"
        );
        assert!(!format!("{inline:?}").contains(SECRET));
    }
}
