//! The fence tags of both nodes in the operator's state directory
//! (decision 2026-12-18 (7)): the provider has no field for "fenced by
//! operation X", so the adapter keeps [`FenceTags`] here, one file per
//! slot. There is one operator host: the state directory carries its
//! `host-id`, each tags file names the host that wrote it, and a read
//! refuses a missing marker, a missing file or another host's file — a
//! missing tags file is never "no tags". Shared tags (a second operator
//! host) come with the provider adapter (O-1/O-9).

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::provider::{FenceTags, ProviderError};
use super::snapshot::atomic_write;
use crate::restore::core::host_record::Slot;

/// The operator host's id, one canonical UUID line, written once at setup.
pub const HOST_ID: &str = "host-id";
const TAGS_DIR: &str = "fence-tags";
const MAX_FILE: u64 = 1024;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TagsFile {
    host_id: Uuid,
    operation: Option<Uuid>,
    rebuild: Option<Uuid>,
}

/// The tags of both slots under one state directory.
#[derive(Clone, Debug)]
pub struct TagStore {
    state_dir: PathBuf,
}

impl TagStore {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    /// The tags of `slot`, written by this operator host.
    pub fn read(&self, slot: Slot) -> Result<FenceTags, ProviderError> {
        let host = self.host_id()?;
        let bytes = small(&self.tags_dir().join(slot.as_str()))
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => ProviderError::Refused("fence_tags_missing"),
                _ => ProviderError::Unavailable("fence_tags_unreadable"),
            })?
            .ok_or(ProviderError::Refused("fence_tags_unreadable"))?;
        let file: TagsFile = serde_json::from_slice(&bytes)
            .map_err(|_| ProviderError::Refused("fence_tags_unreadable"))?;
        if file.host_id != host {
            return Err(ProviderError::Refused("operator_host_differs"));
        }
        Ok(FenceTags {
            operation: file.operation,
            rebuild: file.rebuild,
        })
    }

    /// Replaces the tags of `slot`, durably.
    pub fn write(&self, slot: Slot, tags: FenceTags) -> Result<(), ProviderError> {
        let file = TagsFile {
            host_id: self.host_id()?,
            operation: tags.operation,
            rebuild: tags.rebuild,
        };
        self.store(slot, &file)
    }

    /// Setup only: the untagged file of a node nobody fenced yet. Refused
    /// when the slot already has one.
    pub fn initialize(&self, slot: Slot) -> Result<(), ProviderError> {
        let host_id = self.host_id()?;
        if self.tags_dir().join(slot.as_str()).exists() {
            return Err(ProviderError::Refused("fence_tags_exist"));
        }
        self.store(
            slot,
            &TagsFile {
                host_id,
                operation: None,
                rebuild: None,
            },
        )
    }

    fn store(&self, slot: Slot, file: &TagsFile) -> Result<(), ProviderError> {
        let bytes = serde_json::to_vec(file)
            .map_err(|_| ProviderError::Refused("fence_tags_unwritable"))?;
        fs::create_dir_all(self.tags_dir())
            .and_then(|()| atomic_write(&self.tags_dir(), slot.as_str(), &bytes))
            .map_err(|_| ProviderError::Unavailable("fence_tags_unwritable"))
    }

    fn host_id(&self) -> Result<Uuid, ProviderError> {
        let bytes = small(&self.state_dir.join(HOST_ID))
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => ProviderError::Refused("operator_host_id_missing"),
                _ => ProviderError::Unavailable("operator_host_id_unreadable"),
            })?
            .ok_or(ProviderError::Refused("operator_host_id_unreadable"))?;
        let text = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .ok_or(ProviderError::Refused("operator_host_id_unreadable"))?;
        super::node_step::parse_operation(text)
            .map_err(|_| ProviderError::Refused("operator_host_id_unreadable"))
    }

    fn tags_dir(&self) -> PathBuf {
        self.state_dir.join(TAGS_DIR)
    }
}

/// The bytes of a small regular file; `None` when it is not one.
fn small(path: &std::path::Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return Ok(None);
    }
    fs::read(path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::{HOST_ID, TagStore};
    use crate::fencing::fake::{Scratch, id};
    use crate::fencing::provider::{FenceTags, ProviderError};
    use crate::restore::core::host_record::Slot;

    #[test]
    fn missing_tags_or_another_host_are_refused_never_empty() {
        let scratch = Scratch::new("fence-tags");
        let store = TagStore::new(&scratch.0);
        assert_eq!(
            store.read(Slot::A),
            Err(ProviderError::Refused("operator_host_id_missing"))
        );
        std::fs::write(scratch.0.join(HOST_ID), format!("{}\n", id(1))).expect("host id");
        assert_eq!(
            store.read(Slot::A),
            Err(ProviderError::Refused("fence_tags_missing"))
        );
        store.initialize(Slot::A).expect("initialize");
        assert_eq!(store.read(Slot::A), Ok(FenceTags::default()));
        assert_eq!(
            store.initialize(Slot::A),
            Err(ProviderError::Refused("fence_tags_exist"))
        );
        let tags = FenceTags {
            operation: Some(id(7)),
            rebuild: None,
        };
        store.write(Slot::A, tags).expect("write");
        assert_eq!(store.read(Slot::A), Ok(tags));
        std::fs::write(scratch.0.join(HOST_ID), format!("{}\n", id(2))).expect("other host");
        assert_eq!(
            store.read(Slot::A),
            Err(ProviderError::Refused("operator_host_differs"))
        );
        std::fs::write(scratch.0.join(HOST_ID), "not a uuid\n").expect("garbage");
        assert_eq!(
            store.read(Slot::A),
            Err(ProviderError::Refused("operator_host_id_unreadable"))
        );
    }
}
