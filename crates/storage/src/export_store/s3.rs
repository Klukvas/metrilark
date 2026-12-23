//! aws-sdk-s3 behind [`ExportObjects`], built like the `lifecycle/` copy client
//! (ADR-0009, консилиум 1-05): no aws-config, static keys, rustls on ring,
//! path-style addresses, checksums only where S3 requires them, a bounded
//! number of attempts and one budget per operation.
use super::{
    ExportBody, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError, StoreFuture,
    StoredObject,
};
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    retry::RetryConfig, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use metrilark_core::config::ExportsSettings;
use metrilark_core::deploy::DeployEnv;
use secrecy::{ExposeSecret, SecretString};
use std::future::Future;
use std::ops::Range;
use std::time::Duration;

const MAX_ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// No byte for this long ends an attempt, however large the transfer.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// One GET of a download part (8 MiB and a chunk), a LIST page, a DELETE or
/// the bucket check, retries included.
pub const REQUEST_BUDGET: Duration = Duration::from_secs(60);
/// One PUT of a whole export: up to 1 GiB of zip plus its chunk tags.
pub const PUT_BUDGET: Duration = Duration::from_secs(15 * 60);

/// Where the exports live. Built from validated configuration; keys come from files.
pub struct S3ExportSettings {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: SecretString,
    pub secret_access_key: SecretString,
    /// Decides whether plain http is allowed, as for the configuration.
    pub env: Option<DeployEnv>,
}
impl std::fmt::Debug for S3ExportSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3ExportSettings([REDACTED])")
    }
}

#[derive(Clone)]
pub struct S3ExportStore {
    client: aws_sdk_s3::Client,
    bucket: String,
}
impl std::fmt::Debug for S3ExportStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3ExportStore([REDACTED])")
    }
}

impl S3ExportStore {
    /// Refuses what the configuration refuses (`ExportsSettings::validate`:
    /// plain http outside a disposable environment or a staging-local
    /// loopback, credentials in the URL, empty names) and empty keys.
    pub fn new(settings: S3ExportSettings) -> Result<Self, ExportStoreError> {
        let rules = ExportsSettings {
            endpoint: settings.endpoint.clone(),
            bucket: settings.bucket.clone(),
            region: settings.region.clone(),
            path_style: settings.path_style,
            ..ExportsSettings::default()
        };
        let empty = |s: &str| s.trim().is_empty();
        if rules.validate(settings.env).is_err()
            || empty(settings.access_key_id.expose_secret())
            || empty(settings.secret_access_key.expose_secret())
        {
            return Err(ExportStoreError::Rejected);
        }
        let http = crate::s3_http::http_client(&settings.endpoint);
        let credentials = Credentials::new(
            settings.access_key_id.expose_secret(),
            settings.secret_access_key.expose_secret(),
            None,
            None,
            "metrilark-exports",
        );
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::v2026_11_10())
            .http_client(http)
            .credentials_provider(credentials)
            .region(Region::new(settings.region))
            .endpoint_url(settings.endpoint)
            .force_path_style(settings.path_style)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(
                RetryConfig::standard()
                    .with_max_attempts(MAX_ATTEMPTS)
                    .with_initial_backoff(Duration::from_millis(100))
                    .with_max_backoff(Duration::from_millis(500)),
            )
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    .read_timeout(READ_TIMEOUT)
                    .build(),
            )
            .build();
        Ok(Self {
            client: aws_sdk_s3::Client::from_conf(config),
            bucket: settings.bucket,
        })
    }

    /// The start-up and pre-purge check: a bucket that has ever had versioning turned on
    /// keeps noncurrent versions of deleted exports, so it is refused
    /// (ADR-0007 п. 9). Garage has no versioning and answers without a status.
    pub async fn check_bucket(&self) -> Result<(), ExportStoreError> {
        let request = self
            .client
            .get_bucket_versioning()
            .bucket(&self.bucket)
            .send();
        let output = within(REQUEST_BUDGET, async { request.await.map_err(classify) }).await?;
        match output.status() {
            None => Ok(()),
            Some(_) => Err(ExportStoreError::BucketVersioned),
        }
    }

    async fn put_object(
        &self,
        key: &ExportObjectKey,
        body: ExportBody,
    ) -> Result<(), ExportStoreError> {
        within(PUT_BUDGET, async {
            let body = match body {
                ExportBody::Bytes(bytes) => ByteStream::from(bytes),
                ExportBody::File(path) => ByteStream::from_path(path)
                    .await
                    .map_err(|_| ExportStoreError::Local)?,
            };
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(key.as_str())
                .content_type("application/octet-stream")
                .body(body)
                .send()
                .await
                .map(|_| ())
                .map_err(classify)
        })
        .await
    }

    async fn get_object_range(
        &self,
        key: &ExportObjectKey,
        range: Range<u64>,
    ) -> Result<Vec<u8>, ExportStoreError> {
        if range.is_empty() {
            return Err(ExportStoreError::Range);
        }
        let expected = range.end - range.start;
        let header = format!("bytes={}-{}", range.start, range.end - 1);
        within(REQUEST_BUDGET, async {
            let output = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(key.as_str())
                .range(header)
                .send()
                .await
                .map_err(classify)?;
            // A server that ignores Range answers with the whole object: its
            // length is refused before any of the body is read.
            let announced = output.content_length().map(u64::try_from);
            if announced.is_some_and(|length| length.map_or(true, |length| length > expected)) {
                return Err(ExportStoreError::Rejected);
            }
            read_at_most(output.body, expected).await
        })
        .await
    }

    async fn list_prefix(
        &self,
        prefix: &ExportPrefix,
    ) -> Result<Vec<StoredObject>, ExportStoreError> {
        let mut objects = Vec::new();
        let mut token = None;
        let mut cursors = std::collections::BTreeSet::new();
        loop {
            let request = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix.as_str())
                .set_continuation_token(token.take())
                .send();
            let page = within(REQUEST_BUDGET, async { request.await.map_err(classify) }).await?;
            for object in page.contents() {
                let key = object.key().ok_or(ExportStoreError::Rejected)?;
                let size = object
                    .size()
                    .and_then(|size| u64::try_from(size).ok())
                    .ok_or(ExportStoreError::Rejected)?;
                if !prefix.contains(key) {
                    return Err(ExportStoreError::Rejected);
                }
                objects.push(StoredObject {
                    key: key.to_owned(),
                    size,
                });
            }
            match (page.is_truncated(), page.next_continuation_token()) {
                (Some(false), None | Some("")) => return Ok(objects),
                (Some(true), Some(next))
                    if !next.trim().is_empty() && cursors.insert(next.to_owned()) =>
                {
                    token = Some(next.to_owned());
                }
                _ => return Err(ExportStoreError::Rejected),
            }
        }
    }

    async fn delete_key(&self, key: &str) -> Result<(), ExportStoreError> {
        let request = self
            .client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send();
        within(REQUEST_BUDGET, async {
            request.await.map(|_| ()).map_err(classify)
        })
        .await
    }

    /// One DELETE per object: DeleteObjects needs a checksum that S3
    /// providers implement unevenly, and a prefix holds a few dozen objects.
    /// The bucket is checked again first: versioning turned on after start-up
    /// would keep every purged export readable as a noncurrent version.
    async fn delete_all(&self, prefix: &ExportPrefix) -> Result<usize, ExportStoreError> {
        self.check_bucket().await?;
        let objects = self.list_prefix(prefix).await?;
        for object in &objects {
            self.delete_key(&object.key).await?;
        }
        Ok(objects.len())
    }
}

impl ExportObjects for S3ExportStore {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, body: ExportBody) -> StoreFuture<'a, ()> {
        Box::pin(self.put_object(key, body))
    }

    fn get_range<'a>(
        &'a self,
        key: &'a ExportObjectKey,
        range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        Box::pin(self.get_object_range(key, range))
    }

    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        Box::pin(async move {
            // Verification may run hours after the purge. A current-key
            // listing alone is not proof on a versioned or suspended bucket.
            self.check_bucket().await?;
            self.list_prefix(prefix).await
        })
    }

    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        Box::pin(self.delete_key(key.as_str()))
    }

    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        Box::pin(self.delete_all(prefix))
    }
}

/// Reads a body of at most `limit` bytes; one byte more refuses it without
/// reading the rest, whatever length the server announced or left out.
async fn read_at_most(mut body: ByteStream, limit: u64) -> Result<Vec<u8>, ExportStoreError> {
    let mut bytes = Vec::new();
    while let Some(part) = body
        .try_next()
        .await
        .map_err(|_| ExportStoreError::Timeout)?
    {
        let length =
            u64::try_from(bytes.len() + part.len()).map_err(|_| ExportStoreError::Rejected)?;
        if length > limit {
            return Err(ExportStoreError::Rejected);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// The budget covers the request with its retries; a hung connector never
/// stretches an operation past it.
async fn within<T>(
    budget: Duration,
    operation: impl Future<Output = Result<T, ExportStoreError>>,
) -> Result<T, ExportStoreError> {
    tokio::time::timeout(budget, operation)
        .await
        .unwrap_or(Err(ExportStoreError::Timeout))
}

/// Maps an SDK failure to its stable kind without looking at messages.
fn classify<E>(error: SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> ExportStoreError {
    match error {
        SdkError::TimeoutError(_) | SdkError::ResponseError(_) => ExportStoreError::Timeout,
        SdkError::DispatchFailure(failure) => {
            if failure.is_timeout() {
                ExportStoreError::Timeout
            } else if failure.is_io() {
                ExportStoreError::Unreachable
            } else {
                ExportStoreError::Rejected
            }
        }
        SdkError::ServiceError(service) => status(service.raw().status().as_u16()),
        _ => ExportStoreError::Rejected,
    }
}

pub(super) fn status(code: u16) -> ExportStoreError {
    match code {
        401 | 403 => ExportStoreError::Auth,
        404 => ExportStoreError::NotFound,
        // Ranges are asked only inside `export.size_bytes`: a refused one
        // means the object is shorter than its row says.
        416 => ExportStoreError::Tampered,
        500..=599 => ExportStoreError::Service,
        _ => ExportStoreError::Rejected,
    }
}
