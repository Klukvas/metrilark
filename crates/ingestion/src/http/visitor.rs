//! Proxy trust is explicit; untrusted clients cannot supply their own address.
use super::{
    outcome::OutcomeCounters,
    sdk_seen::{SdkReleaseAllowlist, SdkSeenSet},
};
use crate::{
    journal::VisitorInput,
    retry::{RetryJitter, SystemJitter},
    ua::UaParser,
    visitor::truncate_utf8,
};
use axum::{
    extract::{ConnectInfo, Request},
    http::HeaderMap,
};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct HttpConfig {
    #[cfg(test)]
    pub(crate) test_body_budget: Option<Arc<super::body_budget::BodyBudget>>,
    /// Deployment must enumerate the actual Caddy/internal proxy addresses.
    /// An empty list uses the TCP peer and ignores X-Forwarded-For.
    pub trusted_proxies: Vec<IpAddr>,
    /// Server-side `Retry-After` jitter for 503 (ADR-0002 §10). Tests inject a
    /// deterministic source; the default is process-random.
    pub retry_jitter: Arc<dyn RetryJitter>,
    /// Ingest outcome counters (decision 0-27). `None` counts nothing: 3-06
    /// supplies them together with the flush task that reports them.
    pub outcomes: Option<Arc<OutcomeCounters>>,
    /// Bounded SDK version set flushed hourly / on SIGTERM (3-06 S6).
    pub sdk_seen: Option<Arc<SdkSeenSet>>,
    /// Shipped SDK versions from configuration; empty means collect nothing.
    pub sdk_releases: Arc<SdkReleaseAllowlist>,
    /// Requests served at once by the whole router; one more is shed with 503
    /// `load_shed` at once, without a queue (ADR-0009 «HTTP»).
    pub max_in_flight: usize,
    /// Safety net of the whole request, not a phase deadline (ADR-0009 «HTTP»).
    pub request_timeout: Duration,
}
/// 128 requests in the body phase already exhaust the 64 MiB in-flight body
/// budget (`INFLIGHT_BODY_BYTES` / 512 KiB, the permit lives until the response);
/// another 128 cover the phase before the body and cheap refusals. At 128 or
/// fewer the body budget could never trigger and would be dead code.
const DEFAULT_MAX_IN_FLIGHT: usize = 256;
/// Strictly above the sum of the phase deadlines: 0.5 s key lookup + 8 s body +
/// 0.5 s lookup after the body + 25 s ACK = 34 s. The safety net must never be
/// what cuts a request that is waiting for its COMMIT (ADR-0001 §7).
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(36);
impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            test_body_budget: None,
            trusted_proxies: Vec::new(),
            retry_jitter: Arc::new(SystemJitter),
            outcomes: None,
            sdk_seen: None,
            sdk_releases: Arc::new(SdkReleaseAllowlist::empty()),
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}
pub(super) struct Metadata {
    pub(super) ip: Option<IpAddr>,
    ua: Option<String>,
    pub origin: Option<String>,
}
impl std::fmt::Debug for Metadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Metadata([redacted])")
    }
}
impl Metadata {
    pub fn capture(request: &Request, config: &HttpConfig) -> Self {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|peer| peer.0.ip());
        Self {
            ip: client_ip(peer, request.headers(), &config.trusted_proxies),
            ua: one_header(request.headers(), "user-agent")
                .map(|ua| truncate_utf8(ua, 512).to_owned()),
            origin: one_header(request.headers(), "origin").map(str::to_owned),
        }
    }
    pub fn prepare(&self, parser: &UaParser) -> VisitorInput {
        if self.ip.is_none() {
            metrics::counter!("ingest_visitor_missing_ip_total").increment(1);
        }
        VisitorInput::new(
            self.ip,
            self.ua.as_deref(),
            parser.parse(self.ua.as_deref()),
        )
    }
    /// Device class without the missing-IP metric side effect of [`Self::prepare`].
    pub(super) fn device_type(&self, parser: &UaParser) -> crate::ua::DeviceType {
        parser.parse(self.ua.as_deref()).device_type
    }
}
fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}
fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &[IpAddr]) -> Option<IpAddr> {
    let peer = peer?;
    if !trusted.contains(&peer) {
        return Some(peer);
    }
    let forwarded = one_header(headers, "x-forwarded-for")?;
    if forwarded.len() > 4096 {
        return None;
    }
    let addresses = forwarded
        .split(',')
        .map(|value| value.trim().parse::<IpAddr>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    addresses
        .into_iter()
        .rev()
        .find(|address| !trusted.contains(address))
}
