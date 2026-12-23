//! List the archive or evidence namespace completely or return nothing.
//! Never turn a broken token chain into a valid, shorter catalog.
use super::{StoreError, classify};
use aws_sdk_s3::operation::list_objects_v2::ListObjectsV2Output;
use std::{collections::BTreeSet, time::Duration};

const CLOSED: StoreError = StoreError::Rejected;
const PAGE_SIZE: i32 = 1000;
// At one start/done pair per hour, 400 days of ledger manifests take
// 20 full pages. Allow smaller pages while limiting both calls and RAM.
const PAGE_LIMIT: usize = 256;
const KEY_BYTES: usize = 16 * 1024 * 1024;
const TOKEN_BYTES: usize = 4096;

#[derive(Default)]
struct Listing {
    keys: Vec<String>,
    bytes: usize,
    tokens: BTreeSet<String>,
    next: Option<String>,
}

impl Listing {
    fn append(
        &mut self,
        bucket: &str,
        prefix: &str,
        page: &ListObjectsV2Output,
    ) -> Result<bool, StoreError> {
        let n = i32::try_from(page.contents().len()).map_err(|_| CLOSED)?;
        if page.name() != Some(bucket)
            || page.prefix() != Some(prefix)
            || page.continuation_token() != self.next.as_deref()
            || page.delimiter().is_some()
            || !page.common_prefixes().is_empty()
            || page.start_after().is_some()
            || page.encoding_type().is_some()
            || n > PAGE_SIZE
            || page
                .max_keys()
                .is_some_and(|max| max < n || max > PAGE_SIZE)
            || page.key_count().is_some_and(|count| count != n)
            || (self.next.is_some() && n == 0)
        {
            return Err(CLOSED);
        }
        for item in page.contents() {
            let key = item.key().ok_or(CLOSED)?;
            self.bytes = self.bytes.checked_add(key.len()).ok_or(CLOSED)?;
            if self.bytes > KEY_BYTES
                || key.len() > 1024
                || !key.starts_with(prefix)
                || key.len() == prefix.len()
                || self.keys.last().is_some_and(|last| last.as_str() >= key)
            {
                return Err(CLOSED);
            }
            self.keys.push(key.to_owned());
        }
        match (page.is_truncated(), page.next_continuation_token()) {
            (Some(false), None) => Ok(false),
            (Some(true), Some(t))
                if n > 0
                    && !t.is_empty()
                    && t.len() <= TOKEN_BYTES
                    && t.trim() == t
                    && self.tokens.len() + 1 < PAGE_LIMIT
                    && self.tokens.insert(t.to_owned()) =>
            {
                self.next = Some(t.to_owned());
                Ok(true)
            }
            _ => Err(CLOSED),
        }
    }
}

pub(crate) async fn keys(
    client: &aws_sdk_s3::Client,
    bucket: &str,
    prefix: &str,
    budget: Duration,
) -> Result<Vec<String>, StoreError> {
    tokio::time::timeout(budget, async {
        let mut listing = Listing::default();
        loop {
            let page = client
                .list_objects_v2()
                .bucket(bucket)
                .prefix(prefix)
                .max_keys(PAGE_SIZE)
                .set_continuation_token(listing.next.clone())
                .send()
                .await
                .map_err(|error| classify(&error))?;
            if !listing.append(bucket, prefix, &page)? {
                return Ok(listing.keys);
            }
        }
    })
    .await
    .map_err(|_| StoreError::Unreachable)?
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
