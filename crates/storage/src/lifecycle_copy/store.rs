//! The runner's side of the copy (4-06 S13, D-12): immutable writes of
//! `registry/` and `lifecycle/` objects from the outbox, and GET/LIST of both
//! prefixes so the fence can check the copy first (S14). Only these two
//! prefixes are read; nothing here deletes.
use super::{CopyError, LifecycleCopy, PutFuture};
use std::future::Future;
use std::pin::Pin;

/// Copy objects are a few hundred bytes; a larger body is not ours.
pub const OBJECT_LIMIT: u64 = 64 * 1024;

/// The prefixes the runner reads (data-model §lifecycle_event).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyPrefix {
    Registry,
    Lifecycle,
}

impl CopyPrefix {
    pub fn as_str(self) -> &'static str {
        match self {
            CopyPrefix::Registry => "registry/",
            CopyPrefix::Lifecycle => "lifecycle/",
        }
    }

    /// The prefix of a key the runner may touch; anything else is refused.
    pub fn of(key: &str) -> Option<Self> {
        [CopyPrefix::Registry, CopyPrefix::Lifecycle]
            .into_iter()
            .find(|prefix| key.starts_with(prefix.as_str()) && key.len() > prefix.as_str().len())
    }
}

pub type GetFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, CopyError>> + Send + 'a>>;
pub type ListFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, CopyError>> + Send + 'a>>;

/// [`LifecycleCopy`] extended with what the runner needs (D-12).
pub trait CopyStore: LifecycleCopy {
    /// PUT that never replaces an object (`If-None-Match: *`); a taken key
    /// answers [`CopyError::Precondition`] where the store enforces it.
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a>;
    /// The object's bytes, or `None` when the key is free.
    fn get<'a>(&'a self, key: &'a str) -> GetFuture<'a>;
    /// Every key under the prefix, in the store's (lexicographic) order.
    fn list(&self, prefix: CopyPrefix) -> ListFuture<'_>;
}

/// How [`write_once`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    New,
    /// The key already held exactly these bytes: a repeat, not a second object.
    Repeat,
}

/// Writes an immutable object at most once. The key is read first because
/// not every store honours `If-None-Match` (Garage overwrites), and a repeat
/// must not add a version under Object Lock. A taken key with other bytes is
/// [`CopyError::Conflict`].
pub async fn write_once(
    store: &dyn CopyStore,
    key: &str,
    body: Vec<u8>,
) -> Result<Written, CopyError> {
    if CopyPrefix::of(key).is_none() {
        return Err(CopyError::Rejected);
    }
    if let Some(stored) = store.get(key).await? {
        return same(&stored, &body);
    }
    match store.put_new(key, body.clone()).await {
        Ok(()) => Ok(Written::New),
        // A retried PUT can meet its own first attempt; only the bytes decide.
        Err(CopyError::Precondition) => match store.get(key).await? {
            Some(stored) => same(&stored, &body),
            None => Err(CopyError::OutcomeUnknown),
        },
        Err(error) => Err(error),
    }
}

fn same(stored: &[u8], body: &[u8]) -> Result<Written, CopyError> {
    if stored == body {
        Ok(Written::Repeat)
    } else {
        Err(CopyError::Conflict)
    }
}
