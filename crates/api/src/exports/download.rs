//! `downloadExport` (4-06 S12): the caller's own ready export, decrypted in
//! this process and streamed; there are no links to the object (ADR-0007
//! п. 9). Rights, state and expiry come first (storage `open_export`), then
//! `Range`, then the user's stream count, then the first part and the
//! `export.downloaded` audit entry of every 200 and 206 (a resumed `Range`
//! writes its own; ADR-0003 п. 1 allows this one GET write): an error
//! before the first byte is a 500 and an alert, one after it cuts the
//! connection (ADR-0008 п. 7).
use super::file_stream::{ExportFile, FileStream, StreamCounts};
use super::ranges::{Ask, Conditions};
use super::read::Call;
use crate::{dto, error::ApiError};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use metrilark_storage::export::{ExportError, OpenedExport};
use metrilark_storage::export_store::{ExportObjects, ExportStoreError};
use sha2::{Digest, Sha256};
use std::ops::Range;
use std::sync::Arc;
use uuid::Uuid;

pub(super) const OPERATION: &str = "downloadExport";
/// `Retry-After` of a third stream: when one of the two ends is unknown.
const STREAMS_RETRY_SECS: u64 = 60;
const LOG_TARGET: &str = "metrilark_api::exports";

/// The `exports` bucket the files are read from and the streams in flight.
#[derive(Clone)]
pub struct Downloads {
    objects: Arc<dyn ExportObjects>,
    streams: Arc<StreamCounts>,
}

impl std::fmt::Debug for Downloads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Downloads").finish_non_exhaustive()
    }
}

impl Downloads {
    pub fn new(objects: Arc<dyn ExportObjects>) -> Self {
        Self {
            objects,
            streams: Arc::new(StreamCounts::default()),
        }
    }
}

/// A malformed id cannot name a job: the same 404 as someone else's.
pub(super) async fn download(
    call: &Call<'_>,
    path: &str,
    conditions: &Conditions,
) -> Result<Response, ApiError> {
    let id = path
        .strip_suffix("/file")
        .and_then(|rest| rest.rsplit('/').next())
        .and_then(|raw| dto::parse_id("exp", raw))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    let opened = open(call, id).await?;
    let etag = etag(&opened);
    let downloads = &call.app.downloads;
    let file = Arc::new(ExportFile {
        objects: downloads.objects.clone(),
        object: opened.object,
        object_size: opened.object_size,
        plaintext_size: opened.plaintext_size,
        key: opened.key,
    });
    let size = file.plaintext_size;
    let (status, range) = match conditions.ask(size, &etag) {
        Ask::Whole => (StatusCode::OK, 0..size),
        Ask::Part(range) => (StatusCode::PARTIAL_CONTENT, range),
        Ask::Unsatisfiable => return Ok(unsatisfiable(size)),
    };
    let slot = downloads
        .streams
        .take(call.session.view.user.id)
        .ok_or_else(too_many_streams)?;
    let first = file
        .read(ExportFile::first_part(&range))
        .await
        .map_err(before_first_byte)?;
    // Before the headers: a file that leaves without its audit entry is worse
    // than a download to retry.
    call.app
        .auth
        .exports()
        .record_download(call.organization, call.session.view.user.id, id)
        .await?;
    let body = Body::new(FileStream::new(file, first, range.clone(), slot));
    Ok(file_response(body, status, &range, size, &etag, id))
}

async fn open(call: &Call<'_>, id: Uuid) -> Result<OpenedExport, ApiError> {
    call.app
        .auth
        .exports()
        .open_export(&call.session.digest, call.rule, call.organization, id)
        .await
        .map_err(|error| {
            if matches!(error, ExportError::Damaged) {
                alert("export_row_damaged");
            }
            ApiError::from(error)
        })
}

/// The headers of a 200 or 206: the length is known before any byte is sent.
fn file_response(
    body: Body,
    status: StatusCode,
    range: &Range<u64>,
    size: u64,
    etag: &str,
    id: Uuid,
) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from(range.end - range.start),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::ETAG, value(etag));
    headers.insert(header::CONTENT_DISPOSITION, disposition(id));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if status == StatusCode::PARTIAL_CONTENT {
        let last = range.end - 1;
        headers.insert(
            header::CONTENT_RANGE,
            value(&format!("bytes {}-{last}/{size}", range.start)),
        );
    }
    response
}

/// Strong: a ready export's file is written once and never changes, so its
/// row's id, object, sizes and `finished_at` name exactly one byte sequence.
fn etag(opened: &OpenedExport) -> String {
    let mut hash = Sha256::new();
    hash.update(opened.id.as_bytes());
    hash.update(opened.object.as_str().as_bytes());
    hash.update(opened.object_size.to_be_bytes());
    hash.update(opened.plaintext_size.to_be_bytes());
    hash.update(opened.finished_at.timestamp_micros().to_be_bytes());
    let digest = hash.finalize();
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("\"{hex}\"")
}

fn unsatisfiable(size: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    response
        .headers_mut()
        .insert(header::CONTENT_RANGE, value(&format!("bytes */{size}")));
    response
}

fn too_many_streams() -> ApiError {
    ApiError {
        retry: Some(STREAMS_RETRY_SECS),
        scope: Some("user"),
        ..ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    }
}

/// A store that cannot be reached is a 503 to retry; a file that does not
/// open with its own key, or a missing object, is a 500 and an alert.
fn before_first_byte(error: ExportStoreError) -> ApiError {
    match error {
        ExportStoreError::Timeout | ExportStoreError::Unreachable | ExportStoreError::Service => {
            tracing::warn!(target: LOG_TARGET, code = "export_download_unavailable", error = error.code(), "export download failed");
            ApiError::unavailable()
        }
        _ => {
            alert(error.code());
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    }
}

fn alert(error: &'static str) {
    tracing::error!(target: LOG_TARGET, code = "export_download_failed", error, "export download failed");
}

fn disposition(id: Uuid) -> HeaderValue {
    value(&format!(
        "attachment; filename=\"metrilark-export-{}.zip\"",
        dto::typeid("exp", id)
    ))
}

/// Every value here is ASCII the server built itself.
fn value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or_else(|_| HeaderValue::from_static(""))
}

#[cfg(test)]
mod unused {
    use super::Downloads;
    use metrilark_storage::export_store::{
        ExportBody, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError, StoreFuture,
        StoredObject,
    };
    use std::ops::Range;
    use std::sync::Arc;

    /// The bucket of fixtures that never download: every call is refused.
    #[derive(Debug)]
    struct Unused;

    impl ExportObjects for Unused {
        fn put<'a>(&'a self, _: &'a ExportObjectKey, _: ExportBody) -> StoreFuture<'a, ()> {
            Box::pin(async { Err(ExportStoreError::Unreachable) })
        }
        fn get_range<'a>(
            &'a self,
            _: &'a ExportObjectKey,
            _: Range<u64>,
        ) -> StoreFuture<'a, Vec<u8>> {
            Box::pin(async { Err(ExportStoreError::Unreachable) })
        }
        fn list<'a>(&'a self, _: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
            Box::pin(async { Err(ExportStoreError::Unreachable) })
        }
        fn delete<'a>(&'a self, _: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
            Box::pin(async { Err(ExportStoreError::Unreachable) })
        }
        fn delete_prefix<'a>(&'a self, _: &'a ExportPrefix) -> StoreFuture<'a, usize> {
            Box::pin(async { Err(ExportStoreError::Unreachable) })
        }
    }

    impl Downloads {
        pub(crate) fn unused() -> Self {
            Self::new(Arc::new(Unused))
        }
    }
}
