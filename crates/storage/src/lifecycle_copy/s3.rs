//! aws-sdk-s3 behind [`LifecycleCopy`] (ADR-0009, консилиум 1-05): built by
//! hand without aws-config, static keys from files, rustls on ring, path-style
//! addresses, checksums only where S3 requires them, a bounded number of
//! attempts and one budget for the whole PUT.
#[cfg(test)]
mod version_tests;
mod versions;
use super::history::{
    CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, ObjectVersion, first_versions,
};
use super::store::{CopyPrefix, CopyStore, GetFuture, ListFuture, OBJECT_LIMIT};
use super::{CopyError, LifecycleCopy, PUT_BUDGET, PutFuture};
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    retry::RetryConfig, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use metrilark_core::config::LifecycleCopySettings;
use metrilark_core::deploy::DeployEnv;
use secrecy::{ExposeSecret, SecretString};
use std::time::Duration;

/// Three tries fit the budget: a silent server costs one attempt timeout each.
const MAX_ATTEMPTS: u32 = 3;
const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(1500);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1000);

/// Where the copy lives. Built from validated configuration; keys come from files.
pub struct S3CopySettings {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: SecretString,
    pub secret_access_key: SecretString,
}
impl std::fmt::Debug for S3CopySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3CopySettings([REDACTED])")
    }
}

#[derive(Clone)]
pub struct S3Copy {
    client: aws_sdk_s3::Client,
    bucket: String,
    require_history: bool,
}
impl std::fmt::Debug for S3Copy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3Copy([REDACTED])")
    }
}

impl S3Copy {
    /// Empty keys or names refuse to build, so the API does not start without a copy.
    pub fn new(settings: S3CopySettings) -> Result<Self, CopyError> {
        let empty = |s: &str| s.trim().is_empty();
        if empty(&settings.endpoint)
            || empty(&settings.bucket)
            || empty(&settings.region)
            || empty(settings.access_key_id.expose_secret())
            || empty(settings.secret_access_key.expose_secret())
        {
            return Err(CopyError::Rejected);
        }
        let http = crate::s3_http::http_client(&settings.endpoint);
        let credentials = Credentials::new(
            settings.access_key_id.expose_secret(),
            settings.secret_access_key.expose_secret(),
            None,
            None,
            "metrilark-lifecycle-copy",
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
                    .operation_attempt_timeout(ATTEMPT_TIMEOUT)
                    .operation_timeout(PUT_BUDGET)
                    .build(),
            )
            .build();
        Ok(Self {
            client: aws_sdk_s3::Client::from_conf(config),
            bucket: settings.bucket,
            require_history: true,
        })
    }

    /// The client from validated settings; every failure is a stable code and
    /// stops the start of the API, the worker or the CLI.
    pub fn from_config(
        copy: &LifecycleCopySettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        copy.validate(env)
            .map_err(|_| "lifecycle_copy_configuration_invalid")?;
        let mut client = Self::new(S3CopySettings {
            endpoint: copy.endpoint.clone(),
            bucket: copy.bucket.clone(),
            region: copy.region.clone(),
            path_style: copy.path_style,
            access_key_id: copy
                .access_key_id
                .resolve("lifecycle_copy.access_key_id", env)
                .map_err(|_| "lifecycle_copy_access_key_id")?,
            secret_access_key: copy
                .secret_access_key
                .resolve("lifecycle_copy.secret_access_key", env)
                .map_err(|_| "lifecycle_copy_secret_access_key")?,
        })
        .map_err(|_| "lifecycle_copy_client")?;
        client.require_history = !copy.is_local_garage(env);
        Ok(client)
    }

    async fn put_once(&self, key: &str, body: Vec<u8>, only_new: bool) -> Result<(), CopyError> {
        let request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type("application/json")
            .set_if_none_match(only_new.then(|| "*".to_owned()))
            .body(ByteStream::from(body))
            .send();
        // The SDK's own operation timeout and this one both stop at the budget:
        // a hung connector or sleep never stretches a cancel past it.
        match tokio::time::timeout(PUT_BUDGET, request).await {
            Err(_) => Err(CopyError::OutcomeUnknown),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(classify(&error)),
        }
    }

    async fn get_once(&self, key: &str) -> Result<Option<Vec<u8>>, CopyError> {
        if CopyPrefix::of(key).is_none() {
            return Err(CopyError::Rejected);
        }
        let request = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send();
        let read = async {
            let output = match request.await {
                Ok(output) => output,
                Err(error) if missing(&error) => return Ok(None),
                Err(error) => return Err(classify(&error)),
            };
            if output.content_length().is_some_and(|length| {
                u64::try_from(length).map_or(true, |length| length > OBJECT_LIMIT)
            }) {
                return Err(CopyError::Rejected);
            }
            read_at_most(output.body).await.map(Some)
        };
        tokio::time::timeout(PUT_BUDGET, read)
            .await
            .unwrap_or(Err(CopyError::OutcomeUnknown))
    }

    /// Each page has its own budget: the prefixes grow forever, a page does not.
    async fn list_all(&self, prefix: CopyPrefix) -> Result<Vec<String>, CopyError> {
        let mut keys = Vec::new();
        let mut token = None;
        loop {
            let request = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix.as_str())
                .set_continuation_token(token.take())
                .send();
            let page = match tokio::time::timeout(PUT_BUDGET, request).await {
                Err(_) => return Err(CopyError::OutcomeUnknown),
                Ok(Err(error)) => return Err(classify(&error)),
                Ok(Ok(page)) => page,
            };
            for object in page.contents() {
                let key = object.key().ok_or(CopyError::Rejected)?;
                if CopyPrefix::of(key) != Some(prefix) {
                    return Err(CopyError::Rejected);
                }
                keys.push(key.to_owned());
            }
            if page.is_truncated() != Some(true) {
                return Ok(keys);
            }
            token = Some(
                page.next_continuation_token()
                    .ok_or(CopyError::Rejected)?
                    .to_owned(),
            );
        }
    }
}

impl LifecycleCopy for S3Copy {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(self.put_once(key, body, false))
    }
}

impl CopyStore for S3Copy {
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(self.put_once(key, body, true))
    }
    fn get<'a>(&'a self, key: &'a str) -> GetFuture<'a> {
        Box::pin(self.get_once(key))
    }
    fn list(&self, prefix: CopyPrefix) -> ListFuture<'_> {
        Box::pin(self.list_all(prefix))
    }
}

impl CopyHistory for S3Copy {
    fn read_first(&self, prefix: HistoryPrefix) -> HistoryFuture<'_> {
        Box::pin(async move {
            if self.require_history {
                return self.retained(prefix).await;
            }
            let mut objects = Vec::new();
            for version in first_versions(self.list_versions(prefix).await?) {
                let body = self.get_version(&version).await?;
                objects.push(FirstObject {
                    key: version.key,
                    last_modified: version.last_modified,
                    body,
                });
            }
            Ok(objects)
        })
    }
}

impl S3Copy {
    /// Garage keeps one version per key: ListObjectsV2 is the single-version
    /// path, restricted to configured local test or development servers.
    async fn list_versions(&self, prefix: HistoryPrefix) -> Result<Vec<ObjectVersion>, CopyError> {
        let mut versions = Vec::new();
        let mut token = None;
        let mut markers = std::collections::BTreeSet::new();
        let mut listed = std::collections::BTreeSet::new();
        loop {
            let request = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix.as_str())
                .set_continuation_token(token.take())
                .send();
            let page = match tokio::time::timeout(PUT_BUDGET, request).await {
                Err(_) => return Err(CopyError::OutcomeUnknown),
                Ok(Err(error)) => return Err(classify(&error)),
                Ok(Ok(page)) => page,
            };
            for object in page.contents() {
                let key = object.key().filter(|key| prefix.holds(key));
                let at = object
                    .last_modified()
                    .and_then(|at| chrono::DateTime::from_timestamp(at.secs(), at.subsec_nanos()));
                let (Some(key), Some(last_modified)) = (key, at) else {
                    return Err(CopyError::Rejected);
                };
                if !listed.insert(key.to_owned()) {
                    return Err(CopyError::Rejected);
                }
                versions.push(ObjectVersion {
                    key: key.to_owned(),
                    version_id: None,
                    last_modified,
                });
            }
            match (page.is_truncated(), page.next_continuation_token()) {
                (Some(false), None | Some("")) => return Ok(versions),
                (Some(true), Some(next))
                    if !next.trim().is_empty() && markers.insert(next.to_owned()) =>
                {
                    token = Some(next.to_owned());
                }
                _ => return Err(CopyError::Rejected),
            }
        }
    }

    /// The bytes of one version; a key that vanished after the listing is an error.
    async fn get_version(&self, version: &ObjectVersion) -> Result<Vec<u8>, CopyError> {
        let request = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&version.key)
            .set_version_id(version.version_id.clone())
            .send();
        let read = async {
            let output = request.await.map_err(|error| classify(&error))?;
            read_at_most(output.body).await
        };
        tokio::time::timeout(PUT_BUDGET, read)
            .await
            .unwrap_or(Err(CopyError::OutcomeUnknown))
    }
}

async fn read_at_most(mut body: ByteStream) -> Result<Vec<u8>, CopyError> {
    let mut bytes = Vec::new();
    while let Some(part) = body
        .try_next()
        .await
        .map_err(|_| CopyError::OutcomeUnknown)?
    {
        if u64::try_from(bytes.len() + part.len()).map_or(true, |length| length > OBJECT_LIMIT) {
            return Err(CopyError::Rejected);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// 404 on GET: the key is free. Decided by status, not by message.
fn missing<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> bool {
    matches!(error, SdkError::ServiceError(service) if service.raw().status().as_u16() == 404)
}

/// Maps an SDK failure to its stable kind without looking at messages.
fn classify<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> CopyError {
    match error {
        SdkError::TimeoutError(_) | SdkError::ResponseError(_) => CopyError::OutcomeUnknown,
        SdkError::DispatchFailure(failure) => {
            if failure.is_timeout() {
                CopyError::OutcomeUnknown
            } else if failure.is_io() {
                CopyError::Unreachable
            } else {
                CopyError::Rejected
            }
        }
        SdkError::ServiceError(service) => status(service.raw().status().as_u16()),
        _ => CopyError::Rejected,
    }
}

pub(super) fn status(code: u16) -> CopyError {
    match code {
        401 | 403 => CopyError::Auth,
        409 | 412 => CopyError::Precondition,
        500..=599 => CopyError::Service,
        _ => CopyError::Rejected,
    }
}
