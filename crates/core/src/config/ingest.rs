//! Settings of the `ingest` process.

use super::json_list;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestSettings {
    pub listen_addr: SocketAddr,
    pub ops_listen_addr: SocketAddr,
    /// Expected active journal epoch; deployed ingest requires it.
    #[serde(default)]
    pub journal_epoch: Option<i32>,
    #[serde(default = "default_max_in_flight")]
    pub max_in_flight: usize,
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// Kid stamped on new events. Must be one of the live keys.
    #[serde(default = "default_fingerprint_kid")]
    pub fingerprint_current_kid: u8,
    /// 32 raw bytes of the single current key, used when `fingerprint_keys_dir`
    /// is absent. Ingest refuses to start without one of the two.
    #[serde(default)]
    pub fingerprint_key_file: Option<PathBuf>,
    /// Live keys named `{kid}.bin`, each 32 bytes. The current kid must be present.
    #[serde(default)]
    pub fingerprint_keys_dir: Option<PathBuf>,
    /// Addresses of the reverse proxies in front of ingest (Caddy). Only a
    /// request from one of them may name the client in `X-Forwarded-For`
    /// (ADR-0005 п. 2). Empty: the TCP peer is the client, so behind a proxy
    /// every visitor would share the proxy's address.
    #[serde(default, deserialize_with = "json_list")]
    pub trusted_proxies: Vec<std::net::IpAddr>,
    /// Shipped SDK versions ingestion may collect into `sdk_version_seen`
    /// (`browser/x.y.z` / `node/x.y.z`). Empty: collect nothing. Invalid
    /// entries refuse startup.
    #[serde(default, deserialize_with = "json_list")]
    pub sdk_releases: Vec<String>,
}

fn default_max_in_flight() -> usize {
    256
}

fn default_request_timeout_secs() -> u64 {
    36
}

fn default_fingerprint_kid() -> u8 {
    1
}
