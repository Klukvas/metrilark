//! Encrypted export files in the `exports` bucket (ADR-0007 п. 9, 4-06 S8).
//!
//! An object is `exports/{organization}/{project}/{export}.age` (D-13), so a
//! purge deletes an entity's exports by prefix. The file is age-encrypted to
//! one `age::pq` (ML-KEM-768 + X25519) key per export, and the key lives only in the `export` row: a
//! download decrypts in the API, never through a link to the object. Ranges
//! read only the STREAM chunks they need (D-10, [`read_range`]).
//!
//! The bucket is a trait so the download and job code can be tested against a
//! fake; the real client (aws-sdk-s3, ADR-0009) stays behind this crate. Errors
//! carry stable codes only: keys, settings and an error's source are never
//! logged or formatted.
mod crypto;
mod keys;
mod s3;

pub use crypto::{CHUNK_SIZE, ENCRYPTED_CHUNK_SIZE, ExportKey, ExportWriter, HEADER_PROBE};
pub use keys::{ExportObjectKey, ExportPrefix};
pub use s3::{PUT_BUDGET, REQUEST_BUDGET, S3ExportSettings, S3ExportStore};

use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::pin::Pin;

/// Why a store operation failed; each kind maps to one stable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExportStoreError {
    /// 404: no object under the key.
    #[error("export_store_not_found")]
    NotFound,
    /// 401 or 403: the key or its rights are wrong.
    #[error("export_store_auth")]
    Auth,
    /// The budget ran out or the connection broke after the request left: a
    /// PUT may or may not have landed.
    #[error("export_store_timeout")]
    Timeout,
    /// The request never reached the server (refused, unresolvable).
    #[error("export_store_unreachable")]
    Unreachable,
    /// 5xx after the last allowed attempt.
    #[error("export_store_service")]
    Service,
    /// Any other refusal, an unexpected answer, or a request that could not be built.
    #[error("export_store_rejected")]
    Rejected,
    /// The bucket keeps object versions: deleted exports would stay readable
    /// from older versions (ADR-0007 п. 9).
    #[error("export_store_bucket_versioned")]
    BucketVersioned,
    /// The range is empty, longer than [`MAX_RANGE_BYTES`] or ends past the
    /// plaintext.
    #[error("export_store_range")]
    Range,
    /// The object fails authentication: changed, truncated, not an export, or
    /// not openable with the key of its own row.
    #[error("export_store_tampered")]
    Tampered,
    /// The stored key bytes are not an `age::pq` identity.
    #[error("export_store_key")]
    Key,
    /// A local read or write (the file being uploaded, the encrypting writer).
    #[error("export_store_local")]
    Local,
}

impl ExportStoreError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => "export_store_not_found",
            Self::Auth => "export_store_auth",
            Self::Timeout => "export_store_timeout",
            Self::Unreachable => "export_store_unreachable",
            Self::Service => "export_store_service",
            Self::Rejected => "export_store_rejected",
            Self::BucketVersioned => "export_store_bucket_versioned",
            Self::Range => "export_store_range",
            Self::Tampered => "export_store_tampered",
            Self::Key => "export_store_key",
            Self::Local => "export_store_local",
        }
    }
}

pub type StoreFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ExportStoreError>> + Send + 'a>>;

/// What a PUT uploads: the encrypted file in memory or on local disk.
pub enum ExportBody {
    Bytes(Vec<u8>),
    File(PathBuf),
}

impl std::fmt::Debug for ExportBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "ExportBody::Bytes({} bytes)", bytes.len()),
            Self::File(_) => f.write_str("ExportBody::File(..)"),
        }
    }
}

/// One listed object: its key and its stored (encrypted) size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub key: String,
    pub size: u64,
}

/// The `exports` bucket.
pub trait ExportObjects: std::fmt::Debug + Send + Sync {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, body: ExportBody) -> StoreFuture<'a, ()>;
    /// Exactly the bytes of `range` (end exclusive), shorter only at the end
    /// of the object.
    fn get_range<'a>(
        &'a self,
        key: &'a ExportObjectKey,
        range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>>;
    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>>;
    /// Deleting a missing object succeeds.
    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()>;
    /// Deletes every object under the prefix; returns how many were listed.
    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize>;
}

/// The longest plaintext range one [`read_range`] decrypts: the whole range is
/// held in memory, so a longer request is refused as `Range` instead of
/// allocating what the client asked for. The HTTP layer (4-06 S11) answers a
/// longer `Range` with a truncated 206 or loops over parts of this size.
pub const MAX_RANGE_BYTES: u64 = 8 * 1024 * 1024;

/// Decrypts plaintext bytes `range` of the export stored under `key`.
///
/// `object_size` is the encrypted size (`export.size_bytes`) and
/// `plaintext_size` the decrypted one (`export.plaintext_size`), both written
/// by the job with `ready`. Two GETs: the first [`HEADER_PROBE`] bytes for the
/// age header, then the span of whole chunks that hold the range. Nothing else
/// of the object is read; each chunk is authenticated before any of its bytes
/// are returned.
///
/// The two sizes must agree with the header: whole authentic chunks added to or
/// cut from the end leave every other chunk readable, so without this a changed
/// object would only be caught by a range that ends the file.
pub async fn read_range(
    objects: &dyn ExportObjects,
    key: &ExportObjectKey,
    object_size: u64,
    plaintext_size: u64,
    export_key: &ExportKey,
    range: Range<u64>,
) -> Result<Vec<u8>, ExportStoreError> {
    if range.is_empty() || range.end - range.start > MAX_RANGE_BYTES {
        return Err(ExportStoreError::Range);
    }
    if object_size == 0 {
        return Err(ExportStoreError::Tampered);
    }
    let probe = fetch(objects, key, 0..object_size.min(HEADER_PROBE)).await?;
    let layout = crypto::Layout::read(&probe, object_size)?;
    let plaintext_len = layout.plaintext_len()?;
    if plaintext_len != plaintext_size {
        return Err(ExportStoreError::Tampered);
    }
    if range.end > plaintext_len {
        return Err(ExportStoreError::Range);
    }
    let span = layout.ciphertext_span(&range);
    let chunks = fetch(objects, key, span.clone()).await?;
    let object = crypto::SparseObject::new(object_size)
        .with_part(0, probe)
        .with_part(span.start, chunks);
    let ends_file = range.end == plaintext_len;
    crypto::decrypt_range(export_key, object, range, ends_file)
}

/// A GET inside the object must return every byte asked for; fewer means
/// the object is shorter than its row says.
async fn fetch(
    objects: &dyn ExportObjects,
    key: &ExportObjectKey,
    range: Range<u64>,
) -> Result<Vec<u8>, ExportStoreError> {
    let expected = range.end - range.start;
    let bytes = objects.get_range(key, range).await?;
    if u64::try_from(bytes.len()).ok() == Some(expected) {
        Ok(bytes)
    } else {
        Err(ExportStoreError::Tampered)
    }
}

#[cfg(test)]
mod tests;
