//! Payment providers the API serves (4-04). The list is closed: only `fake`
//! exists, and only a build with the `fake-providers` feature accepts it.

use super::auth::AuthSecret;
use super::json_list;
use crate::deploy::{self, DeployEnv, FakeProvidersRefused};
use serde::Deserialize;

/// A provider name in `billing.providers`; an unknown name fails loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BillingProvider {
    Fake,
}

impl BillingProvider {
    /// The `{provider}` path segment of `receiveBillingWebhook`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fake => "fake",
        }
    }
}

/// `METRILARK__BILLING__PROVIDERS` (JSON list) and the provider sections.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BillingSettings {
    #[serde(deserialize_with = "json_list")]
    pub providers: Vec<BillingProvider>,
    pub fake: FakeProviderSettings,
}

/// The `fake-provider` process of a test stand. The signing key has no
/// default: `METRILARK__BILLING__FAKE__SIGNING_KEY__FILE` (or `__VALUE` in
/// development and test).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FakeProviderSettings {
    /// Origin of the `fake-provider` process the API calls.
    pub url: String,
    /// Origin the payer's browser opens the checkout page at; `Checkout.url`
    /// starts with it. Empty: `url`. A stand serves the page through its
    /// Caddy over https while the API calls the process on loopback.
    pub page_url: String,
    pub signing_key: AuthSecret,
}

impl BillingSettings {
    pub fn lists(&self, provider: BillingProvider) -> bool {
        self.providers.contains(&provider)
    }

    pub(super) fn validate(&self, errors: &mut Vec<String>) {
        let mut seen = Vec::with_capacity(self.providers.len());
        for provider in &self.providers {
            if seen.contains(provider) {
                errors.push(format!(
                    "billing.providers: `{}` is listed twice",
                    provider.as_str()
                ));
            }
            seen.push(*provider);
        }
        if !self.lists(BillingProvider::Fake) {
            return;
        }
        if !deploy::FAKE_PROVIDERS_COMPILED {
            errors.push(
                "billing.providers: `fake` needs a build with the `fake-providers` feature"
                    .to_owned(),
            );
        }
        if !is_origin(&self.fake.url) {
            errors.push("billing.fake.url: must be an exact http(s) origin".to_owned());
        }
        if !self.fake.page_url.is_empty() && !is_origin(&self.fake.page_url) {
            errors.push("billing.fake.page_url: must be an exact http(s) origin".to_owned());
        }
    }

    /// The start-up gate of a build with fake providers: environment first,
    /// then the signing key. A release build never reads the key.
    pub fn check_fake_build(&self, env: Option<DeployEnv>) -> Result<(), FakeProvidersRefused> {
        if !deploy::FAKE_PROVIDERS_COMPILED {
            return Ok(());
        }
        // Absent, unreadable or inline outside development/test: no usable key.
        let key = self
            .fake
            .signing_key
            .resolve("billing.fake.signing_key", env)
            .ok();
        deploy::check_fake_providers(env, key.as_ref())
    }
}

fn is_origin(raw: &str) -> bool {
    url::Url::parse(raw).ok().is_some_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.origin().ascii_serialization() == raw
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(providers: Vec<BillingProvider>, url: &str) -> BillingSettings {
        BillingSettings {
            providers,
            fake: FakeProviderSettings {
                url: url.to_owned(),
                page_url: String::new(),
                signing_key: AuthSecret::default(),
            },
        }
    }

    fn errors(settings: &BillingSettings) -> Vec<String> {
        let mut errors = Vec::new();
        settings.validate(&mut errors);
        errors
    }

    #[test]
    fn an_empty_list_needs_nothing() {
        assert!(errors(&BillingSettings::default()).is_empty());
    }

    #[test]
    fn fake_in_the_list_follows_the_build() {
        let found = errors(&with(vec![BillingProvider::Fake], "http://127.0.0.1:9300"));
        let refused = found.iter().any(|e| e.contains("fake-providers"));
        assert_eq!(refused, !deploy::FAKE_PROVIDERS_COMPILED, "{found:?}");
    }

    #[test]
    fn fake_url_must_be_an_origin() {
        for url in [
            "",
            "127.0.0.1:9300",
            "ftp://127.0.0.1",
            "http://user@127.0.0.1",
            "http://127.0.0.1/checkout",
            "http://127.0.0.1?x=1",
        ] {
            let found = errors(&with(vec![BillingProvider::Fake], url));
            assert!(
                found.iter().any(|e| e.starts_with("billing.fake.url")),
                "{url}"
            );
        }
    }

    #[test]
    fn page_url_is_optional_but_must_be_an_origin() {
        let mut settings = with(vec![BillingProvider::Fake], "http://127.0.0.1:9300");
        settings.fake.page_url = "https://fake-provider.metrilark.localhost:8443".to_owned();
        assert!(
            !errors(&settings)
                .iter()
                .any(|e| e.starts_with("billing.fake.page_url")),
            "{settings:?}"
        );
        for page in ["https://fake-provider.test/checkout", "fake-provider.test"] {
            settings.fake.page_url = page.to_owned();
            assert!(
                errors(&settings)
                    .iter()
                    .any(|e| e.starts_with("billing.fake.page_url")),
                "{page}"
            );
        }
    }

    #[test]
    fn a_provider_listed_twice_is_rejected() {
        let found = errors(&with(
            vec![BillingProvider::Fake, BillingProvider::Fake],
            "http://127.0.0.1:9300",
        ));
        assert!(
            found.iter().any(|e| e.contains("listed twice")),
            "{found:?}"
        );
    }
}
