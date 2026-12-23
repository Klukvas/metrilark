//! aws-sdk-s3 behind [`ArchiveStore`]: the `ledger/` prefix of the evidence
//! bucket (ADR-0008 п. 7, 4-07 S9). Built like the lifecycle copy (no
//! aws-config, keys from files, rustls on ring, path-style), with a larger
//! budget: a day's object is not a few hundred bytes.
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    retry::RetryConfig, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::{ByteStream, DateTime as S3DateTime};
use aws_sdk_s3::types::{
    ChecksumAlgorithm, ObjectLockMode, ObjectLockRetention, ObjectLockRetentionMode,
};
use chrono::{DateTime, Utc};
use metrilark_core::config::{LedgerArchiveLockMode, LedgerArchiveSettings};
use metrilark_core::deploy::DeployEnv;
use metrilark_metering::archive::{
    ARCHIVE_PREFIX, ArchiveStore, LockPolicy, StoreError, StoreFuture,
};
use secrecy::{ExposeSecret, SecretString};
use std::time::Duration;

pub(crate) mod history;
pub(crate) mod listing;
pub use history::{OriginalDay, OriginalObject};

const MAX_ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(30);
const OPERATION_BUDGET: Duration = Duration::from_secs(90);
/// A day of sealed hours is far below this; a larger body is not ours.
const OBJECT_LIMIT: u64 = 256 * 1024 * 1024;

pub struct S3LedgerArchive {
    client: aws_sdk_s3::Client,
    bucket: String,
}

impl std::fmt::Debug for S3LedgerArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3LedgerArchive([REDACTED])")
    }
}

/// The lock policy of validated settings.
pub fn lock_policy(settings: &LedgerArchiveSettings) -> LockPolicy {
    match settings.lock_mode {
        LedgerArchiveLockMode::Compliance => LockPolicy::Compliance {
            lock_days: settings.lock_days,
            extend_below_days: settings.extend_below_days,
        },
        LedgerArchiveLockMode::Substitute => LockPolicy::Substitute {
            lock_seconds: settings.substitute_lock_seconds,
        },
    }
}

impl S3LedgerArchive {
    /// Every failure is a stable code that stops the worker's start.
    pub fn from_config(
        settings: &LedgerArchiveSettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        settings
            .validate(env)
            .map_err(|_| "ledger_archive_configuration_invalid")?;
        let access_key_id = settings
            .access_key_id
            .resolve("ledger_archive.access_key_id", env)
            .map_err(|_| "ledger_archive_access_key_id")?;
        let secret_access_key = settings
            .secret_access_key
            .resolve("ledger_archive.secret_access_key", env)
            .map_err(|_| "ledger_archive_secret_access_key")?;
        if access_key_id.expose_secret().trim().is_empty()
            || secret_access_key.expose_secret().trim().is_empty()
        {
            return Err("ledger_archive_keys_empty");
        }
        Ok(Self {
            client: client(settings, &access_key_id, &secret_access_key),
            bucket: settings.bucket.clone(),
        })
    }

    async fn get_object(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        ours(key)?;
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
        {
            Ok(output) => output,
            Err(error) if missing(&error) => return Ok(None),
            Err(error) => return Err(classify(&error)),
        };
        if output.content_length().is_some_and(|length| {
            u64::try_from(length).map_or(true, |length| length > OBJECT_LIMIT)
        }) {
            return Err(StoreError::Rejected);
        }
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|_| StoreError::OutcomeUnknown)?
            .into_bytes();
        Ok(Some(bytes.to_vec()))
    }

    async fn put_object(
        &self,
        key: &str,
        body: Vec<u8>,
        retain_until: Option<DateTime<Utc>>,
    ) -> Result<(), StoreError> {
        ours(key)?;
        let mut request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type("application/json")
            .if_none_match("*")
            .body(ByteStream::from(body));
        if let Some(until) = retain_until {
            // S3 requires an integrity checksum on a PUT with a retention.
            request = request
                .object_lock_mode(ObjectLockMode::Compliance)
                .object_lock_retain_until_date(s3_time(until))
                .checksum_algorithm(ChecksumAlgorithm::Sha256);
        }
        request
            .send()
            .await
            .map(|_| ())
            .map_err(|error| classify(&error))
    }

    async fn list_keys(&self) -> Result<Vec<String>, StoreError> {
        listing::keys(&self.client, &self.bucket, ARCHIVE_PREFIX, OPERATION_BUDGET).await
    }

    async fn retention(&self, key: &str) -> Result<Option<DateTime<Utc>>, StoreError> {
        ours(key)?;
        let output = match self
            .client
            .get_object_retention()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
        {
            Ok(output) => output,
            // NoSuchObjectLockConfiguration: the object has no retention.
            Err(error) if missing(&error) => return Ok(None),
            Err(error) => return Err(classify(&error)),
        };
        let Some(until) = output
            .retention()
            .and_then(ObjectLockRetention::retain_until_date)
        else {
            return Ok(None);
        };
        DateTime::from_timestamp(until.secs(), 0)
            .map(Some)
            .ok_or(StoreError::Rejected)
    }

    async fn put_retention(&self, key: &str, until: DateTime<Utc>) -> Result<(), StoreError> {
        ours(key)?;
        let retention = ObjectLockRetention::builder()
            .mode(ObjectLockRetentionMode::Compliance)
            .retain_until_date(s3_time(until))
            .build();
        self.client
            .put_object_retention()
            .bucket(&self.bucket)
            .key(key)
            .retention(retention)
            .checksum_algorithm(ChecksumAlgorithm::Sha256)
            .send()
            .await
            .map(|_| ())
            .map_err(|error| classify(&error))
    }
}

impl ArchiveStore for S3LedgerArchive {
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<Vec<u8>>> {
        Box::pin(self.get_object(key))
    }
    fn put_new<'a>(
        &'a self,
        key: &'a str,
        body: Vec<u8>,
        retain_until: Option<DateTime<Utc>>,
    ) -> StoreFuture<'a, ()> {
        Box::pin(self.put_object(key, body, retain_until))
    }
    fn list(&self) -> StoreFuture<'_, Vec<String>> {
        Box::pin(self.list_keys())
    }
    fn retain_until<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<DateTime<Utc>>> {
        Box::pin(self.retention(key))
    }
    fn extend<'a>(&'a self, key: &'a str, until: DateTime<Utc>) -> StoreFuture<'a, ()> {
        Box::pin(self.put_retention(key, until))
    }
}

/// Path-style client without aws-config; keys only from the resolved secrets.
fn client(
    settings: &LedgerArchiveSettings,
    access_key_id: &SecretString,
    secret_access_key: &SecretString,
) -> aws_sdk_s3::Client {
    let http = crate::s3_http::http_client(&settings.endpoint);
    let credentials = Credentials::new(
        access_key_id.expose_secret(),
        secret_access_key.expose_secret(),
        None,
        None,
        "metrilark-ledger-archive",
    );
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::v2026_11_10())
        .http_client(http)
        .credentials_provider(credentials)
        .region(Region::new(settings.region.clone()))
        .endpoint_url(settings.endpoint.clone())
        .force_path_style(settings.path_style)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .retry_config(RetryConfig::standard().with_max_attempts(MAX_ATTEMPTS))
        .timeout_config(
            TimeoutConfig::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .operation_attempt_timeout(ATTEMPT_TIMEOUT)
                .operation_timeout(OPERATION_BUDGET)
                .build(),
        )
        .build();
    aws_sdk_s3::Client::from_conf(config)
}

/// Only `ledger/` keys: the archive credentials never touch `registry/` or
/// `lifecycle/` objects by mistake.
fn ours(key: &str) -> Result<(), StoreError> {
    if key.len() > ARCHIVE_PREFIX.len() && key.starts_with(ARCHIVE_PREFIX) {
        Ok(())
    } else {
        Err(StoreError::Rejected)
    }
}

fn s3_time(at: DateTime<Utc>) -> S3DateTime {
    S3DateTime::from_secs(at.timestamp())
}

fn missing<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> bool {
    matches!(error, SdkError::ServiceError(service) if service.raw().status().as_u16() == 404)
}

/// The stable kind of an SDK failure; messages are never read.
fn classify<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> StoreError {
    match error {
        SdkError::TimeoutError(_) | SdkError::ResponseError(_) => StoreError::OutcomeUnknown,
        SdkError::DispatchFailure(failure) if failure.is_timeout() => StoreError::OutcomeUnknown,
        SdkError::DispatchFailure(failure) if failure.is_io() => StoreError::Unreachable,
        SdkError::ServiceError(service) => match service.raw().status().as_u16() {
            401 | 403 => StoreError::Auth,
            409 | 412 => StoreError::Precondition,
            500..=599 => StoreError::OutcomeUnknown,
            _ => StoreError::Rejected,
        },
        _ => StoreError::Rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ledger_keys_are_ours() {
        assert!(ours("ledger/2026-12-15.json").is_ok());
        for key in ["ledger/", "lifecycle/1-x-deleted.json", "registry/a", ""] {
            assert_eq!(ours(key), Err(StoreError::Rejected), "{key}");
        }
    }
}
