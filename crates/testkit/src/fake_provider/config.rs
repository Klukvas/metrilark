//! Process configuration from the environment; nothing has a default that
//! could make the fake reachable from outside or sign with a known key.
//!
//! - `METRILARK__BILLING__FAKE__SIGNING_KEY__FILE` or `__VALUE` — the same
//!   key and the same rules as the API (`AuthSecret`): exactly one source,
//!   at least 32 bytes, no default;
//! - `METRILARK__FAKE_PROVIDER__WEBHOOK_URL` — where signed webhooks go:
//!   `http://` on a loopback host, the API's `/api/v1/billing/webhooks/fake`;
//! - `METRILARK__FAKE_PROVIDER__LISTEN` — a loopback `ip:port`,
//!   `127.0.0.1:0` (any free port) when unset.
//!
//! The `FAKE_PROVIDER` names are for this process only: the API reads
//! `METRILARK__*` with unknown keys refused, so a stand passes them to the
//! fake alone.

use hyper::Uri;
use metrilark_core::deploy::FAKE_SIGNING_KEY_MIN_BYTES;
use metrilark_core::secret;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

pub const SIGNING_KEY_VALUE: &str = "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE";
pub const SIGNING_KEY_FILE: &str = "METRILARK__BILLING__FAKE__SIGNING_KEY__FILE";
pub const WEBHOOK_URL: &str = "METRILARK__FAKE_PROVIDER__WEBHOOK_URL";
pub const LISTEN: &str = "METRILARK__FAKE_PROVIDER__LISTEN";
const KEY_FIELD: &str = "billing.fake.signing_key";

#[derive(Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub webhook_url: Uri,
    pub signing_key: SecretSlice<u8>,
}

/// A configuration error: a static text naming the variable, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl Config {
    /// Reads the configuration through `lookup` (the process environment in
    /// the binary, a table in tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Ok(Self {
            listen: listen(lookup(LISTEN))?,
            webhook_url: webhook_url(lookup(WEBHOOK_URL))?,
            signing_key: signing_key(
                lookup(SIGNING_KEY_VALUE).map(SecretString::from),
                lookup(SIGNING_KEY_FILE).map(PathBuf::from),
            )?,
        })
    }
}

fn listen(raw: Option<String>) -> Result<SocketAddr, ConfigError> {
    let Some(raw) = raw else {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    };
    match raw.parse::<SocketAddr>() {
        Ok(addr) if addr.ip().is_loopback() => Ok(addr),
        _ => Err(ConfigError(format!("{LISTEN}: must be a loopback ip:port"))),
    }
}

fn webhook_url(raw: Option<String>) -> Result<Uri, ConfigError> {
    let refused = || {
        ConfigError(format!(
            "{WEBHOOK_URL}: required, an http:// URL on a loopback host"
        ))
    };
    let uri: Uri = raw.ok_or_else(refused)?.parse().map_err(|_| refused())?;
    let loopback = uri.host().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    let plain = uri.scheme_str() == Some("http");
    let no_userinfo = uri.authority().is_some_and(|a| !a.as_str().contains('@'));
    if plain && loopback && no_userinfo {
        Ok(uri)
    } else {
        Err(refused())
    }
}

fn signing_key(
    value: Option<SecretString>,
    file: Option<PathBuf>,
) -> Result<SecretSlice<u8>, ConfigError> {
    let key = secret::resolve(KEY_FIELD, value.as_ref(), file.as_deref()).map_err(|_| {
        ConfigError(format!(
            "{KEY_FIELD}: set exactly one of {SIGNING_KEY_FILE} and {SIGNING_KEY_VALUE}, \
             readable and not empty"
        ))
    })?;
    let bytes = key.expose_secret().as_bytes();
    if bytes.len() < FAKE_SIGNING_KEY_MIN_BYTES {
        return Err(ConfigError(format!(
            "{KEY_FIELD}: must be at least {FAKE_SIGNING_KEY_MIN_BYTES} bytes"
        )));
    }
    Ok(SecretSlice::from(bytes.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const KEY: &str = "fake-config-test-signing-key-32-bytes-min";

    fn load(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let table: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|name| table.get(name).cloned())
    }

    fn base() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                WEBHOOK_URL,
                "http://127.0.0.1:9100/api/v1/billing/webhooks/fake",
            ),
            (SIGNING_KEY_VALUE, KEY),
        ]
    }

    #[test]
    fn defaults_to_any_loopback_port() {
        let config = load(&base()).expect("valid config");
        assert_eq!(config.listen, "127.0.0.1:0".parse().expect("addr"));
        assert_eq!(config.signing_key.expose_secret(), KEY.as_bytes());
    }

    #[test]
    fn listens_on_loopback_only() {
        for (listen, accepted) in [
            ("127.0.0.1:9300", true),
            ("[::1]:9300", true),
            ("0.0.0.0:9300", false),
            ("192.168.1.10:9300", false),
            ("localhost:9300", false),
        ] {
            let mut pairs = base();
            pairs.push((LISTEN, listen));
            assert_eq!(load(&pairs).is_ok(), accepted, "{listen}");
        }
    }

    #[test]
    fn webhook_url_is_plain_http_on_loopback() {
        for (url, accepted) in [
            ("http://localhost:9100/x", true),
            ("http://[::1]:9100/x", true),
            ("https://127.0.0.1:9100/x", false),
            ("http://example.test/x", false),
            ("http://user@127.0.0.1/x", false),
            ("/relative", false),
        ] {
            let mut pairs = vec![(SIGNING_KEY_VALUE, KEY)];
            pairs.push((WEBHOOK_URL, url));
            assert_eq!(load(&pairs).is_ok(), accepted, "{url}");
        }
        assert!(load(&[(SIGNING_KEY_VALUE, KEY)]).is_err());
    }

    #[test]
    fn signing_key_has_no_default_and_needs_32_bytes() {
        let url = (WEBHOOK_URL, "http://127.0.0.1:9100/x");
        let missing = load(&[url]).map(drop).expect_err("no key");
        assert!(missing.0.contains(SIGNING_KEY_FILE), "{missing:?}");
        let short = load(&[url, (SIGNING_KEY_VALUE, &KEY[..31])])
            .map(drop)
            .expect_err("31 bytes");
        assert!(short.0.contains("32 bytes"), "{short:?}");
        assert!(!short.0.contains(&KEY[..31]), "the key never shows");
        let both = load(&[
            url,
            (SIGNING_KEY_VALUE, KEY),
            (SIGNING_KEY_FILE, "/nonexistent"),
        ]);
        assert!(both.is_err());
    }
}
