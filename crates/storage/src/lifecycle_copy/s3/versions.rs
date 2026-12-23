//! First, immutable version of each registry, lifecycle or void object.
//! Only the explicitly local Garage client can use the single-version path.
use super::{
    CopyError, FirstObject, HistoryPrefix, OBJECT_LIMIT, PUT_BUDGET, S3Copy, classify, read_at_most,
};
use aws_sdk_s3::operation::list_object_versions::ListObjectVersionsOutput;
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};

struct Version {
    id: String,
    at: DateTime<Utc>,
    size: i64,
}

#[derive(Default)]
struct Listing {
    first: BTreeMap<String, Version>,
    seen: BTreeSet<(String, String)>,
}

impl Listing {
    // S3 orders keys lexically and versions of a key newest first. Check
    // both boundaries even when the version list crosses a page.
    fn page(
        &mut self,
        prefix: HistoryPrefix,
        page: &ListObjectVersionsOutput,
    ) -> Result<bool, CopyError> {
        if !page.delete_markers().is_empty()
            || !page.common_prefixes().is_empty()
            || page.prefix() != Some(prefix.as_str())
            || (page.versions().is_empty() && !self.first.is_empty())
        {
            return Err(CopyError::Rejected);
        }
        for item in page.versions() {
            let key = item
                .key()
                .filter(|key| prefix.holds(key))
                .ok_or(CopyError::Rejected)?;
            let id = item
                .version_id()
                .filter(|id| !id.is_empty() && id.trim() == *id && !id.eq_ignore_ascii_case("null"))
                .ok_or(CopyError::Rejected)?;
            let at = item
                .last_modified()
                .and_then(|v| DateTime::from_timestamp(v.secs(), v.subsec_nanos()))
                .ok_or(CopyError::Rejected)?;
            let size = item
                .size()
                .filter(|v| *v > 0 && *v as u64 <= OBJECT_LIMIT)
                .ok_or(CopyError::Rejected)?;
            let prior = self.first.get(key);
            if self
                .first
                .last_key_value()
                .is_some_and(|(last, _)| key < last.as_str())
                || item.is_latest() != Some(prior.is_none())
                || prior.is_some_and(|v| at > v.at)
                || !self.seen.insert((key.to_owned(), id.to_owned()))
            {
                return Err(CopyError::Rejected);
            }
            // Match first_versions on providers with coarse timestamps.
            if prior.is_none_or(|v| (at, id) < (v.at, v.id.as_str())) {
                self.first.insert(
                    key.to_owned(),
                    Version {
                        id: id.to_owned(),
                        at,
                        size,
                    },
                );
            }
        }
        match page.is_truncated() {
            Some(false)
                if page.next_key_marker().unwrap_or_default().is_empty()
                    && page.next_version_id_marker().unwrap_or_default().is_empty() =>
            {
                Ok(false)
            }
            Some(true)
                if page.versions().last().is_some_and(|last| {
                    page.next_key_marker() == last.key()
                        && page.next_version_id_marker() == last.version_id()
                }) =>
            {
                Ok(true)
            }
            _ => Err(CopyError::Rejected),
        }
    }
}

impl S3Copy {
    pub(super) async fn retained(
        &self,
        prefix: HistoryPrefix,
    ) -> Result<Vec<FirstObject>, CopyError> {
        let mut history = Listing::default();
        let mut cursor = None;
        loop {
            let mut query = self
                .client
                .list_object_versions()
                .bucket(&self.bucket)
                .prefix(prefix.as_str());
            if let Some((key, id)) = cursor {
                query = query.key_marker(key).version_id_marker(id);
            }
            let page = tokio::time::timeout(PUT_BUDGET, query.send())
                .await
                .map_err(|_| CopyError::OutcomeUnknown)?
                .map_err(|error| classify(&error))?;
            if !history.page(prefix, &page)? {
                break;
            }
            cursor = page
                .next_key_marker()
                .zip(page.next_version_id_marker())
                .map(|(key, id)| (key.to_owned(), id.to_owned()));
        }
        let mut objects = Vec::with_capacity(history.first.len());
        for (key, version) in history.first {
            let fetch = async {
                let output = self
                    .client
                    .get_object()
                    .bucket(&self.bucket)
                    .key(&key)
                    .version_id(&version.id)
                    .send()
                    .await
                    .map_err(|error| classify(&error))?;
                if output.version_id() != Some(version.id.as_str())
                    || output.delete_marker() == Some(true)
                    || output.last_modified().map(|t| t.secs()) != Some(version.at.timestamp())
                    || output.content_length() != Some(version.size)
                {
                    return Err(CopyError::Rejected);
                }
                let body = read_at_most(output.body).await?;
                if body.len() as i64 != version.size {
                    return Err(CopyError::Rejected);
                }
                Ok(body)
            };
            let body = tokio::time::timeout(PUT_BUDGET, fetch)
                .await
                .map_err(|_| CopyError::OutcomeUnknown)??;
            objects.push(FirstObject {
                key,
                last_modified: version.at,
                body,
            });
        }
        Ok(objects)
    }
}
