//! The registered node configuration of the actor: a fixed file owned by the
//! PGDATA owner (the actor's euid), mode without group/other bits. Never from
//! the caller's arguments; a `test-hooks` build may name another file only
//! outside production (G-26).
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// Compile-time constant: the only production location.
pub const CONFIG_PATH: &str = "/etc/metrilark/journal-readback.conf";
/// Read only by a `test-hooks` build, never in production.
#[cfg(feature = "test-hooks")]
pub const TEST_CONFIG_ENV: &str = "METRILARK_TEST_READBACK_CONFIG";
const MAX_CONFIG_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeSlot {
    A,
    B,
}

impl NodeSlot {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "slot_a" => Some(Self::A),
            "slot_b" => Some(Self::B),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "slot_a",
            Self::B => "slot_b",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorConfig {
    pub pgdata: PathBuf,
    pub node_slot: NodeSlot,
    pub node_incarnation: Uuid,
    pub receipts_dir: PathBuf,
    pub socket_dir: PathBuf,
    pub database: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub &'static str);

const KEYS: [&str; 6] = [
    "pgdata",
    "node_slot",
    "node_incarnation",
    "receipts_dir",
    "socket_dir",
    "database",
];

/// Absolute, normal components only: no `.`, `..`, empty or trailing parts.
pub fn checked_path(text: &str) -> Option<PathBuf> {
    let path = Path::new(text);
    if !path.is_absolute() || text.ends_with('/') || text.contains("//") {
        return None;
    }
    // Path::components() silently drops interior `.`; check the text itself.
    if text
        .split('/')
        .skip(1)
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let normal = components.all(|component| match component {
        Component::Normal(part) => part
            .to_str()
            .is_some_and(|p| !p.is_empty() && p != "." && p != ".."),
        _ => false,
    });
    (normal && path.components().count() > 1).then(|| path.to_path_buf())
}

/// Closed `key=value` lines; each key exactly once; `#` comments allowed.
pub fn parse(text: &str) -> Result<ActorConfig, ConfigError> {
    let mut values: [Option<&str>; 6] = [None; 6];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(ConfigError("config_syntax"))?;
        let index = KEYS
            .iter()
            .position(|known| *known == key.trim())
            .ok_or(ConfigError("config_unknown_key"))?;
        if values[index].replace(value.trim()).is_some() {
            return Err(ConfigError("config_duplicate_key"));
        }
    }
    let [
        Some(pgdata),
        Some(slot),
        Some(incarnation),
        Some(receipts),
        Some(socket),
        Some(database),
    ] = values
    else {
        return Err(ConfigError("config_missing_key"));
    };
    let path = |text: &str| checked_path(text).ok_or(ConfigError("config_path"));
    if database.is_empty()
        || !database
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(ConfigError("config_database"));
    }
    let incarnation =
        Uuid::parse_str(incarnation).map_err(|_| ConfigError("config_incarnation"))?;
    Ok(ActorConfig {
        pgdata: path(pgdata)?,
        node_slot: NodeSlot::parse(slot).ok_or(ConfigError("config_node_slot"))?,
        node_incarnation: incarnation,
        receipts_dir: path(receipts)?,
        socket_dir: path(socket)?,
        database: database.to_owned(),
    })
}

/// Opens without following a symlink and checks owner = `euid`, regular file,
/// no group/other permission bits and the size bound before parsing.
pub fn load(path: &Path, euid: u32) -> Result<ActorConfig, ConfigError> {
    use rustix::fs::{FileType, Mode, OFlags};
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| ConfigError("config_open"))?;
    let stat = rustix::fs::fstat(&fd).map_err(|_| ConfigError("config_open"))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(ConfigError("config_not_regular"));
    }
    if stat.st_uid != euid {
        return Err(ConfigError("config_owner"));
    }
    if u32::from(stat.st_mode) & 0o077 != 0 {
        return Err(ConfigError("config_mode"));
    }
    let bytes =
        super::files::read_all(&fd, MAX_CONFIG_BYTES).map_err(|_| ConfigError("config_size"))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| ConfigError("config_syntax"))?;
    parse(text)
}

/// The fixed path; a `test-hooks` build may redirect it, never in production.
pub fn config_path() -> Result<PathBuf, ConfigError> {
    #[cfg(feature = "test-hooks")]
    {
        if let Ok(path) = std::env::var(TEST_CONFIG_ENV) {
            match std::env::var("METRILARK__ENV").as_deref() {
                Ok("production") | Err(_) => {
                    return Err(ConfigError("config_test_override_refused"));
                }
                Ok(_) => return checked_path(&path).ok_or(ConfigError("config_path")),
            }
        }
    }
    Ok(PathBuf::from(CONFIG_PATH))
}

#[cfg(test)]
mod tests;
