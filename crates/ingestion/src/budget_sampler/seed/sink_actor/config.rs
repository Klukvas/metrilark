//! The actor's fixed configuration: a file owned by the actor's own UID with
//! no group/other bits, never from the caller's arguments. A `test-hooks`
//! build may name another file, as the native readback actor does.
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// Compile-time constant: the only production location.
pub const CONFIG_PATH: &str = "/etc/metrilark/seed-sink.conf";
/// Read only by a `test-hooks` build, never in production.
#[cfg(feature = "test-hooks")]
pub const TEST_CONFIG_ENV: &str = "METRILARK_TEST_SEED_SINK_CONFIG";
/// The emergency free space a seed write never consumes (ADR-0001 §4а).
pub const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_CONFIG_BYTES: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkConfig {
    /// The seed artifact namespace, owned by the actor UID, mode 0700.
    pub root: PathBuf,
    /// The ingestion service UID the producer runs under.
    pub producer_uid: u32,
    /// Free space kept on the volume; never below [`MIN_FREE_BYTES`].
    pub min_free_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub &'static str);

/// Closed `key=value` lines, each key at most once; `#` comments allowed.
/// `min_free_bytes` may only raise the 2 GiB floor.
pub fn parse(text: &str) -> Result<SinkConfig, ConfigError> {
    let (mut root, mut producer, mut free) = (None, None, None);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(ConfigError("config_syntax"))?;
        let slot = match key.trim() {
            "root" => &mut root,
            "producer_uid" => &mut producer,
            "min_free_bytes" => &mut free,
            _ => return Err(ConfigError("config_unknown_key")),
        };
        if slot.replace(value.trim()).is_some() {
            return Err(ConfigError("config_duplicate_key"));
        }
    }
    let root = root
        .and_then(crate::journal_readback::checked_path)
        .ok_or(ConfigError("config_root"))?;
    let producer_uid = producer
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or(ConfigError("config_producer_uid"))?;
    let min_free_bytes = match free {
        None => MIN_FREE_BYTES,
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|bytes| *bytes >= MIN_FREE_BYTES)
            .ok_or(ConfigError("config_min_free_bytes"))?,
    };
    Ok(SinkConfig {
        root,
        producer_uid,
        min_free_bytes,
    })
}

/// The configuration file this build reads.
pub fn config_path() -> PathBuf {
    #[cfg(feature = "test-hooks")]
    if let Some(path) = std::env::var_os(TEST_CONFIG_ENV) {
        return PathBuf::from(path);
    }
    PathBuf::from(CONFIG_PATH)
}

/// The file must be a regular file of `euid` without group/other bits.
pub fn load(path: &Path, euid: u32) -> Result<SinkConfig, ConfigError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| ConfigError("config_missing"))?;
    if !metadata.is_file()
        || metadata.uid() != euid
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_CONFIG_BYTES
    {
        return Err(ConfigError("config_permissions"));
    }
    let text = std::fs::read_to_string(path).map_err(|_| ConfigError("config_unreadable"))?;
    parse(&text)
}
