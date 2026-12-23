//! The payment providers this API accepts webhooks from and calls: the
//! closed list `billing.providers` of the configuration (4-04 D-4). A
//! release build compiles no fake adapter, so its list stays empty.
use metrilark_billing::adapter::ProviderAdapter;
use metrilark_core::config::BillingSettings;
use metrilark_core::deploy::DeployEnv;
use metrilark_storage::billing::ProviderHandle;
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct Providers(Arc<Vec<(&'static str, Arc<dyn ProviderAdapter>)>>);

impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

impl Providers {
    /// The adapter of a `{provider}` path segment, if configured.
    pub fn get(&self, name: &str) -> Option<&Arc<dyn ProviderAdapter>> {
        self.0
            .iter()
            .find(|(listed, _)| *listed == name)
            .map(|(_, adapter)| adapter)
    }

    /// The provider new checkouts go to: the first configured one. None in
    /// a release build, whose payment mutations answer 503 (D-11).
    pub fn primary(&self) -> Option<(&'static str, &Arc<dyn ProviderAdapter>)> {
        self.0.first().map(|(name, adapter)| (*name, adapter))
    }

    /// Every configured provider: the outbox sends each queued call to the
    /// provider its row names.
    pub fn handles(&self) -> Vec<ProviderHandle<'_>> {
        self.0
            .iter()
            .map(|(name, adapter)| ProviderHandle {
                name,
                adapter: adapter.as_ref(),
            })
            .collect()
    }

    #[cfg(any(all(test, feature = "test-hooks"), feature = "fake-providers"))]
    pub fn with(entries: Vec<(&'static str, Arc<dyn ProviderAdapter>)>) -> Self {
        Self(Arc::new(entries))
    }

    /// Builds the configured adapters; the error names the failing field.
    #[cfg_attr(not(feature = "fake-providers"), allow(unused_variables))]
    pub fn from_settings(
        settings: &BillingSettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        #[cfg(feature = "fake-providers")]
        if settings.lists(metrilark_core::config::BillingProvider::Fake) {
            let key = settings
                .fake
                .signing_key
                .resolve("billing.fake.signing_key", env)
                .map_err(|_| "billing.fake.signing_key")?;
            let mut adapter = metrilark_billing::fake::FakeAdapter::new(&settings.fake.url, &key)
                .map_err(|_| "billing.fake")?;
            if !settings.fake.page_url.is_empty() {
                adapter = adapter
                    .with_page_origin(&settings.fake.page_url)
                    .map_err(|_| "billing.fake.page_url")?;
            }
            let fake = metrilark_core::config::BillingProvider::Fake.as_str();
            return Ok(Self::with(vec![(fake, Arc::new(adapter))]));
        }
        Ok(Self::default())
    }
}
