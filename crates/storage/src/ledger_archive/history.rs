//! Read only the first retained version of a given UTC day's completion
//! record. Object Lock and retention of history are provider prerequisites:
//! a permanently purged version cannot be detected by an S3 listing.
use super::{OPERATION_BUDGET, S3DateTime, S3LedgerArchive, StoreError, classify};
use aws_sdk_s3::operation::{
    get_object::GetObjectOutput, list_object_versions::ListObjectVersionsOutput,
};
use chrono::NaiveDate;
use metrilark_metering::archive::{done_key, object_key};
use std::collections::BTreeSet;

// The v1 manifest has a fixed number of small fields, regardless of row count.
const DONE_LIMIT: i64 = 64 * 1024;

/// Bytes and version identity obtained together from the same response.
/// The caller never supplies a key or version id.
pub struct OriginalObject {
    pub version: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for OriginalObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginalObject")
            .field("size", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct OriginalDay {
    pub done: OriginalObject,
    pub object: OriginalObject,
}

impl S3LedgerArchive {
    /// For a new backup both keys must still expose the initial version.
    /// A later copy of identical content does not qualify.
    pub async fn original_day(&self, day: NaiveDate) -> Result<OriginalDay, StoreError> {
        let done = self.original(&done_key(day), DONE_LIMIT).await?;
        let limit = i64::try_from(super::OBJECT_LIMIT).map_err(|_| StoreError::Rejected)?;
        let object = self.original(&object_key(day), limit).await?;
        Ok(OriginalDay { done, object })
    }

    async fn original(&self, key: &str, limit: i64) -> Result<OriginalObject, StoreError> {
        tokio::time::timeout(OPERATION_BUDGET, async {
            let first = initial(&self.client, &self.bucket, key, limit)
                .await?
                .ok_or(StoreError::Rejected)?;
            let bytes = first.fetch(&self.client, &self.bucket, key).await?;
            let mut current = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(key)
                .send()
                .await
                .map_err(|error| classify(&error))?;
            first.check(&current)?;
            let mut left = bytes.as_slice();
            while let Some(chunk) = current
                .body
                .try_next()
                .await
                .map_err(|_| StoreError::OutcomeUnknown)?
            {
                left = left
                    .strip_prefix(chunk.as_ref())
                    .ok_or(StoreError::Rejected)?;
            }
            if !left.is_empty() {
                return Err(StoreError::Rejected);
            }
            Ok(OriginalObject {
                version: first.id,
                bytes,
            })
        })
        .await
        .map_err(|_| StoreError::OutcomeUnknown)?
    }

    /// A missing, ambiguous or unversioned history has no trusted fallback.
    /// No arbitrary bucket keys or version identifiers come from the caller.
    pub async fn first_done(&self, day: NaiveDate) -> Result<Vec<u8>, StoreError> {
        let key = done_key(day);
        first_retained(
            &self.client,
            &self.bucket,
            &key,
            DONE_LIMIT,
            OPERATION_BUDGET,
        )
        .await?
        .ok_or(StoreError::Rejected)
    }
}

/// Both kinds of completion manifest require the same version identity,
/// pagination checks and bounded reads. Callers authorize the key first.
pub(crate) async fn first_retained(
    client: &aws_sdk_s3::Client,
    bucket: &str,
    key: &str,
    limit: i64,
    budget: std::time::Duration,
) -> Result<Option<Vec<u8>>, StoreError> {
    tokio::time::timeout(budget, async {
        let Some(first) = initial(client, bucket, key, limit).await? else {
            return Ok(None);
        };
        first.fetch(client, bucket, key).await.map(Some)
    })
    .await
    .map_err(|_| StoreError::OutcomeUnknown)?
}

async fn initial(
    client: &aws_sdk_s3::Client,
    bucket: &str,
    key: &str,
    limit: i64,
) -> Result<Option<Version>, StoreError> {
    let mut history = History::default();
    loop {
        let mut request = client.list_object_versions().bucket(bucket).prefix(key);
        if let Some(last) = &history.oldest {
            request = request.key_marker(key).version_id_marker(&last.id);
        }
        let page = request.send().await.map_err(|error| classify(&error))?;
        if !history.more(key, &page, limit)? {
            break;
        }
    }
    Ok(history.oldest)
}

struct Version {
    id: String,
    modified: S3DateTime,
    size: i64,
}

impl Version {
    async fn fetch(
        &self,
        client: &aws_sdk_s3::Client,
        bucket: &str,
        key: &str,
    ) -> Result<Vec<u8>, StoreError> {
        let output = client
            .get_object()
            .bucket(bucket)
            .key(key)
            .version_id(&self.id)
            .send()
            .await
            .map_err(|error| classify(&error))?;
        self.read(output).await
    }

    fn check(&self, output: &GetObjectOutput) -> Result<(), StoreError> {
        // HTTP Last-Modified is precise only to a second.
        if output.version_id() != Some(self.id.as_str())
            || output.delete_marker() == Some(true)
            || output.last_modified().map(S3DateTime::secs) != Some(self.modified.secs())
            || output.content_length() != Some(self.size)
        {
            return Err(StoreError::Rejected);
        }
        Ok(())
    }

    async fn read(&self, mut output: GetObjectOutput) -> Result<Vec<u8>, StoreError> {
        self.check(&output)?;
        let size = usize::try_from(self.size).map_err(|_| StoreError::Rejected)?;
        let mut bytes = Vec::with_capacity(size);
        while let Some(chunk) = output
            .body
            .try_next()
            .await
            .map_err(|_| StoreError::OutcomeUnknown)?
        {
            if chunk.len() > size - bytes.len() {
                return Err(StoreError::Rejected);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() != size {
            return Err(StoreError::Rejected);
        }
        Ok(bytes)
    }
}

#[derive(Default)]
struct History {
    seen: BTreeSet<String>,
    oldest: Option<Version>,
}

impl History {
    /// S3 lists newest first. Require one exact key throughout, both markers
    /// on continuation, and strictly older versions across the page boundary.
    fn more(
        &mut self,
        key: &str,
        page: &ListObjectVersionsOutput,
        limit: i64,
    ) -> Result<bool, StoreError> {
        let expected_key = self.oldest.as_ref().map(|_| key);
        let expected_id = self.oldest.as_ref().map(|v| v.id.as_str());
        if page.prefix() != Some(key)
            || page.key_marker().unwrap_or_default() != expected_key.unwrap_or_default()
            || page.version_id_marker().unwrap_or_default() != expected_id.unwrap_or_default()
            || !page.delete_markers().is_empty()
            || !page.common_prefixes().is_empty()
        {
            return Err(StoreError::Rejected);
        }
        if page.versions().is_empty() {
            return if self.oldest.is_none()
                && page.is_truncated() == Some(false)
                && page.next_key_marker().unwrap_or_default().is_empty()
                && page.next_version_id_marker().unwrap_or_default().is_empty()
            {
                Ok(false)
            } else {
                Err(StoreError::Rejected)
            };
        }
        for item in page.versions() {
            let id = item.version_id().ok_or(StoreError::Rejected)?;
            let modified = *item.last_modified().ok_or(StoreError::Rejected)?;
            let size = item.size().ok_or(StoreError::Rejected)?;
            if item.key() != Some(key)
                || id.is_empty()
                || id.trim() != id
                || id.eq_ignore_ascii_case("null")
                || item.is_latest() != Some(self.oldest.is_none())
                || !(1..=limit).contains(&size)
                || self.oldest.as_ref().is_some_and(|v| modified >= v.modified)
                || !self.seen.insert(id.to_owned())
            {
                return Err(StoreError::Rejected);
            }
            self.oldest = Some(Version {
                id: id.to_owned(),
                modified,
                size,
            });
        }
        let last = self.oldest.as_ref().ok_or(StoreError::Rejected)?;
        match page.is_truncated() {
            Some(true)
                if page.next_key_marker() == Some(key)
                    && page.next_version_id_marker() == Some(last.id.as_str()) =>
            {
                Ok(true)
            }
            Some(false)
                if page.next_key_marker().unwrap_or_default().is_empty()
                    && page.next_version_id_marker().unwrap_or_default().is_empty() =>
            {
                Ok(false)
            }
            _ => Err(StoreError::Rejected),
        }
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
