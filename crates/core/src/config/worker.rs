//! Settings of the worker process: its ops listener, the processing
//! cycle and the salt rotator.

use super::require_non_empty;
use serde::Deserialize;
use std::net::SocketAddr;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerSettings {
    pub ops_listen_addr: SocketAddr,
}

/// ADR-0006 §3 packet / backpressure / watermark / CH timeout profile.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessingSettings {
    #[serde(default = "default_processing_max_rows")]
    pub max_rows: u32,
    #[serde(default = "default_processing_max_bytes")]
    pub max_bytes: u64,
    #[serde(default = "default_processing_soft_flush_ms")]
    pub soft_flush_ms: u64,
    #[serde(default = "default_processing_hard_flush_ms")]
    pub hard_flush_ms: u64,
    #[serde(default = "default_processing_max_in_flight")]
    pub max_in_flight: usize,
    #[serde(default = "default_processing_empty_checkpoint_ms")]
    pub empty_checkpoint_ms: u64,
    #[serde(default = "default_processing_watermark_lag_ms")]
    pub watermark_lag_ms: u64,
    #[serde(default = "default_processing_ch_timeout_ms")]
    pub ch_timeout_ms: u64,
    #[serde(default = "default_processing_stream")]
    pub stream: String,
}

impl Default for ProcessingSettings {
    fn default() -> Self {
        Self {
            max_rows: default_processing_max_rows(),
            max_bytes: default_processing_max_bytes(),
            soft_flush_ms: default_processing_soft_flush_ms(),
            hard_flush_ms: default_processing_hard_flush_ms(),
            max_in_flight: default_processing_max_in_flight(),
            empty_checkpoint_ms: default_processing_empty_checkpoint_ms(),
            watermark_lag_ms: default_processing_watermark_lag_ms(),
            ch_timeout_ms: default_processing_ch_timeout_ms(),
            stream: default_processing_stream(),
        }
    }
}

fn default_processing_max_rows() -> u32 {
    50_000
}

fn default_processing_max_bytes() -> u64 {
    32 << 20
}

fn default_processing_soft_flush_ms() -> u64 {
    2_000
}

fn default_processing_hard_flush_ms() -> u64 {
    5_000
}

fn default_processing_max_in_flight() -> usize {
    2
}

fn default_processing_empty_checkpoint_ms() -> u64 {
    5_000
}

fn default_processing_watermark_lag_ms() -> u64 {
    31_000
}

fn default_processing_ch_timeout_ms() -> u64 {
    60_000
}

fn default_processing_stream() -> String {
    "main".to_owned()
}

impl ProcessingSettings {
    pub(super) fn validate(&self, errors: &mut Vec<String>) {
        if !(1..=50_000).contains(&self.max_rows) {
            errors.push("processing.max_rows: must be 1..=50000".to_owned());
        }
        if !(1..=(32 << 20)).contains(&self.max_bytes) {
            errors.push("processing.max_bytes: must be 1..=33554432".to_owned());
        }
        if !(1..=2_000).contains(&self.soft_flush_ms) {
            errors.push("processing.soft_flush_ms: must be 1..=2000".to_owned());
        }
        if !(1..=5_000).contains(&self.hard_flush_ms) {
            errors.push("processing.hard_flush_ms: must be 1..=5000".to_owned());
        }
        if self.soft_flush_ms > self.hard_flush_ms {
            errors.push("processing.soft_flush_ms: must not exceed hard_flush_ms".to_owned());
        }
        if !(1..=2).contains(&self.max_in_flight) {
            errors.push("processing.max_in_flight: must be 1..=2".to_owned());
        }
        if !(1..=5_000).contains(&self.empty_checkpoint_ms) {
            errors.push("processing.empty_checkpoint_ms: must be 1..=5000".to_owned());
        }
        if self.watermark_lag_ms != 31_000 {
            errors.push("processing.watermark_lag_ms: must be 31000".to_owned());
        }
        if self.ch_timeout_ms != 60_000 {
            errors.push("processing.ch_timeout_ms: must be 60000".to_owned());
        }
        require_non_empty(errors, "processing", "stream", &self.stream);
    }
}

/// The salt rotator is a service of its own in the worker binary and runs
/// beside the worker on the same node (ADR-0005 §3).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaltRotatorSettings {
    pub ops_listen_addr: SocketAddr,
}
