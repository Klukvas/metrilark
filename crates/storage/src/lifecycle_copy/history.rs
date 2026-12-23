//! The copy as `registry reconcile` reads it (ADR-0008 п. 7, 4-07 S11): the
//! **first** version of every key under `registry/`, `lifecycle/` and
//! `registry_void/`, with the server's `LastModified` of that version. A later
//! version can only be a substitution made with the node key, so it is
//! ignored; fields inside the JSON are never trusted for age. Read-only:
//! nothing here writes or deletes.
use super::CopyError;
use chrono::{DateTime, Utc};
use std::future::Future;
use std::pin::Pin;

/// The prefixes reconcile reads; `registry_void/` is read here only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPrefix {
    Registry,
    Lifecycle,
    RegistryVoid,
}

impl HistoryPrefix {
    pub fn as_str(self) -> &'static str {
        match self {
            HistoryPrefix::Registry => "registry/",
            HistoryPrefix::Lifecycle => "lifecycle/",
            HistoryPrefix::RegistryVoid => "registry_void/",
        }
    }

    /// Whether a listed key belongs to this prefix and names an object.
    pub fn holds(self, key: &str) -> bool {
        key.len() > self.as_str().len() && key.starts_with(self.as_str())
    }
}

/// One stored version as a listing reports it. Garage keeps no versions:
/// there every key has one, without an id (the real versioned path is 6-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectVersion {
    pub key: String,
    pub version_id: Option<String>,
    pub last_modified: DateTime<Utc>,
}

/// A first version read back: its key, server time and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstObject {
    pub key: String,
    pub last_modified: DateTime<Utc>,
    pub body: Vec<u8>,
}

/// The earliest version of every key, ordered by key. Equal times are
/// broken by the version id so the choice never depends on listing order.
pub fn first_versions(versions: Vec<ObjectVersion>) -> Vec<ObjectVersion> {
    let mut first: std::collections::BTreeMap<String, ObjectVersion> = Default::default();
    for version in versions {
        let earlier = first.get(&version.key).is_none_or(|kept| {
            (version.last_modified, &version.version_id) < (kept.last_modified, &kept.version_id)
        });
        if earlier {
            first.insert(version.key.clone(), version);
        }
    }
    first.into_values().collect()
}

pub type HistoryFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<FirstObject>, CopyError>> + Send + 'a>>;

/// The copy's history for reconcile.
pub trait CopyHistory: std::fmt::Debug + Send + Sync {
    /// The first version of every key under the prefix, ordered by key.
    fn read_first(&self, prefix: HistoryPrefix) -> HistoryFuture<'_>;
}

#[cfg(test)]
mod tests {
    use super::{HistoryPrefix, ObjectVersion, first_versions};
    use chrono::{TimeZone, Utc};

    fn version(key: &str, id: &str, day: u32) -> ObjectVersion {
        ObjectVersion {
            key: key.to_owned(),
            version_id: Some(id.to_owned()),
            last_modified: Utc.with_ymd_and_hms(2026, 12, day, 3, 0, 0).unwrap(),
        }
    }

    #[test]
    fn reconcile_reads_the_first_version_of_each_key() {
        // A substitution is a later version of the same key: it never wins,
        // whatever order the listing returns.
        let picked = first_versions(vec![
            version("registry/2-project-b.json", "v9", 14),
            version("registry/1-project-a.json", "v2", 12),
            version("registry/1-project-a.json", "v1", 10),
            version("registry/2-project-b.json", "v8", 11),
            version("registry/1-project-a.json", "v0", 10),
        ]);
        let ids: Vec<_> = picked
            .iter()
            .map(|v| (v.key.as_str(), v.version_id.as_deref()))
            .collect();
        assert_eq!(
            ids,
            [
                ("registry/1-project-a.json", Some("v0")),
                ("registry/2-project-b.json", Some("v8"))
            ]
        );
        // Garage: one version per key, no id.
        let single = ObjectVersion {
            version_id: None,
            ..version("lifecycle/1.json", "x", 1)
        };
        assert_eq!(first_versions(vec![single.clone()]), [single]);
    }

    #[test]
    fn prefixes_hold_only_their_own_keys() {
        assert!(HistoryPrefix::RegistryVoid.holds("registry_void/3.json"));
        assert!(!HistoryPrefix::Registry.holds("registry_void/3.json"));
        assert!(!HistoryPrefix::Registry.holds("registry/"));
        assert!(HistoryPrefix::Lifecycle.holds("lifecycle/1-x-scheduled.json"));
    }
}
