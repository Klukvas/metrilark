//! The two buckets of `metrilark backup manifest` (4-07 S7, ADR-0008 п. 10,
//! D-8): the copy's own bucket, read to hash every object of a copy, and the
//! evidence bucket, where `manifests/{store}/{id}.start|done.json` are
//! written once. aws-sdk-s3 built like the lifecycle copy (no aws-config,
//! keys from files, rustls on ring, path-style). `restore verify` reads the
//! first version of a done manifest and hashes each object again by the
//! version it recorded (ADR-0008 п. 14).
use crate::lifecycle_copy::{ObjectVersion, first_versions};
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    retry::RetryConfig, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use metrilark_core::config::LifecycleCopySettings;
use metrilark_core::deploy::DeployEnv;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// Every manifest key starts here; the evidence client refuses other keys.
pub const MANIFEST_PREFIX: &str = "manifests/";
/// A manifest lists objects and cursors; a larger one is not ours.
const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);
/// One PostgreSQL relation file is at most 1 GiB: read and hashed in one call.
const OPERATION_BUDGET: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BucketError {
    #[error("backup_bucket_auth")]
    Auth,
    #[error("backup_bucket_unreachable")]
    Unreachable,
    #[error("backup_bucket_outcome_unknown")]
    OutcomeUnknown,
    #[error("backup_bucket_rejected")]
    Rejected,
    /// The key already holds an object.
    #[error("backup_bucket_precondition")]
    Precondition,
    /// The store answered that it cannot list versions: not a transient
    /// fault, retrying does not help.
    #[error("backup_bucket_versions_unsupported")]
    VersionsUnsupported,
}

fn evidence_error(error: metrilark_metering::archive::StoreError) -> BucketError {
    use metrilark_metering::archive::StoreError;
    match error {
        StoreError::Auth => BucketError::Auth,
        StoreError::Unreachable => BucketError::Unreachable,
        StoreError::OutcomeUnknown => BucketError::OutcomeUnknown,
        StoreError::Rejected | StoreError::Precondition => BucketError::Rejected,
    }
}

impl BucketError {
    pub fn code(self) -> &'static str {
        match self {
            BucketError::Auth => "backup_bucket_auth",
            BucketError::Unreachable => "backup_bucket_unreachable",
            BucketError::OutcomeUnknown => "backup_bucket_outcome_unknown",
            BucketError::Rejected => "backup_bucket_rejected",
            BucketError::Precondition => "backup_bucket_precondition",
            BucketError::VersionsUnsupported => "backup_bucket_versions_unsupported",
        }
    }
}

pub type BucketFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, BucketError>> + Send + 'a>>;

/// One object of a copy as the manifest records it: the stored bytes (the
/// ciphertext) are hashed, not the data they protect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDigest {
    pub key: String,
    /// `None` on a store without versioning (Garage).
    pub version_id: Option<String>,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// The copy's bucket, read only.
pub trait BackupSource: Send + Sync {
    /// Every object under the prefix, read once and hashed, in key order.
    fn digests<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<ObjectDigest>>;
}

/// The `manifests/` prefix of the evidence bucket. Nothing here deletes.
pub trait ManifestSink: Send + Sync {
    /// The currently visible bytes for drift checks only. Versioned
    /// implementations whose get() is pinned must bypass that pin here.
    fn current<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.get(key)
    }
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>>;
    /// PUT with `If-None-Match: *`.
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BucketFuture<'a, ()>;
    fn list<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<String>>;
}

/// The evidence bucket as `restore verify` reads it. A later version of a
/// manifest can only be a substitution, so only the first one counts.
pub trait ManifestHistory: Send + Sync {
    /// `None` when the key has no version.
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>>;
    /// The explicit single-version stand exception is in force.
    fn reads_single_version(&self) -> bool {
        false
    }
}

/// The copy's bucket as `restore verify` reads it: one object hashed again.
pub trait VersionedSource: Send + Sync {
    /// The version the manifest recorded (`None`: the only one); `None`
    /// when that object is gone.
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version_id: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>>;
    /// The explicit single-version stand exception is in force.
    fn reads_single_version(&self) -> bool {
        false
    }
}

pub struct S3Bucket {
    client: aws_sdk_s3::Client,
    bucket: String,
    /// Keys outside this prefix are refused (`None`: any key).
    scope: Option<&'static str>,
    require_history: bool,
}

impl std::fmt::Debug for S3Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3Bucket([REDACTED])")
    }
}

/// Refuse incomplete or cycling listings before accepting any listed copy.
#[derive(Default)]
struct Pages(std::collections::BTreeSet<String>);

impl Pages {
    fn next(
        &mut self,
        truncated: Option<bool>,
        next: Option<&str>,
    ) -> Result<Option<String>, BucketError> {
        match (truncated, next) {
            (Some(false), None) => Ok(None),
            (Some(true), Some(t))
                if !t.is_empty()
                    && t.trim() == t
                    && t.len() <= 4096
                    && self.0.insert(t.to_owned()) =>
            {
                Ok(Some(t.to_owned()))
            }
            _ => Err(BucketError::Rejected),
        }
    }
}

impl S3Bucket {
    /// The copy's bucket: any key, read only through [`BackupSource`].
    pub fn source(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        Self::build(settings, env, None, "backup_source")
    }

    /// The evidence bucket, `manifests/` keys only.
    /// Recovery comparison requires original versions even on test endpoints.
    pub fn versioned_evidence(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        let mut bucket = Self::evidence(settings, env)?;
        bucket.require_history = true;
        Ok(bucket)
    }

    /// A version is required even on a loopback recovery stand. Allow
    /// only the exact archive prefix, never arbitrary keys from a manifest.
    pub fn ledger_versions(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        let mut bucket = Self::build(
            settings,
            env,
            Some(metrilark_metering::archive::ARCHIVE_PREFIX),
            "backup_source",
        )?;
        bucket.require_history = true;
        Ok(bucket)
    }

    /// The evidence bucket, `manifests/` keys only.
    pub fn evidence(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
    ) -> Result<Self, &'static str> {
        Self::build(settings, env, Some(MANIFEST_PREFIX), "backup_evidence")
    }

    fn build(
        settings: &LifecycleCopySettings,
        env: Option<DeployEnv>,
        scope: Option<&'static str>,
        section: &'static str,
    ) -> Result<Self, &'static str> {
        settings
            .validate(env)
            .map_err(|_| "backup_bucket_configuration_invalid")?;
        let access = settings
            .access_key_id
            .resolve(&format!("{section}.access_key_id"), env)
            .map_err(|_| "backup_bucket_access_key_id")?;
        let secret = settings
            .secret_access_key
            .resolve(&format!("{section}.secret_access_key"), env)
            .map_err(|_| "backup_bucket_secret_access_key")?;
        if access.expose_secret().trim().is_empty() || secret.expose_secret().trim().is_empty() {
            return Err("backup_bucket_keys_empty");
        }
        Ok(Self {
            client: client(settings, &access, &secret),
            bucket: settings.bucket.clone(),
            scope,
            require_history: !settings.is_local_garage(env),
        })
    }

    fn allowed(&self, key: &str) -> Result<(), BucketError> {
        match self.scope {
            Some(prefix) if !(key.len() > prefix.len() && key.starts_with(prefix)) => {
                Err(BucketError::Rejected)
            }
            _ if key.is_empty() => Err(BucketError::Rejected),
            _ => Ok(()),
        }
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, BucketError> {
        let mut keys = Vec::new();
        let mut token = None;
        let mut pages = Pages::default();
        loop {
            let page = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix)
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|error| classify(&error))?;
            for object in page.contents() {
                let key = object.key().ok_or(BucketError::Rejected)?;
                self.allowed(key)?;
                if !key.starts_with(prefix) {
                    return Err(BucketError::Rejected);
                }
                keys.push(key.to_owned());
            }
            token = pages.next(page.is_truncated(), page.next_continuation_token())?;
            if token.is_none() {
                keys.sort();
                if keys.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err(BucketError::Rejected);
                }
                return Ok(keys);
            }
        }
    }

    /// `None` when the key (or that version of it) is gone.
    async fn digest(
        &self,
        key: String,
        version_id: Option<&str>,
    ) -> Result<Option<ObjectDigest>, BucketError> {
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&key)
            .set_version_id(version_id.map(str::to_owned))
            .send()
            .await
        {
            Ok(output) => output,
            Err(error) if missing(&error) => return Ok(None),
            Err(error) => return Err(classify(&error)),
        };
        check_version(
            self.require_history,
            version_id,
            output.version_id(),
            output.delete_marker(),
        )?;
        let version_id = output.version_id().map(str::to_owned);
        let mut body = output.body;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        while let Some(part) = body
            .try_next()
            .await
            .map_err(|_| BucketError::OutcomeUnknown)?
        {
            size += u64::try_from(part.len()).map_err(|_| BucketError::Rejected)?;
            hasher.update(&part);
        }
        Ok(Some(ObjectDigest {
            key,
            version_id,
            size,
            sha256: hasher.finalize().into(),
        }))
    }

    async fn digests_under(&self, prefix: &str) -> Result<Vec<ObjectDigest>, BucketError> {
        if prefix.is_empty() {
            return Err(BucketError::Rejected);
        }
        let mut digests = Vec::new();
        for key in self.keys(prefix).await? {
            // A key listed a moment ago and gone now is the copy changing
            // under us, as before: refused.
            digests.push(self.digest(key, None).await?.ok_or(BucketError::Rejected)?);
        }
        Ok(digests)
    }

    async fn get_manifest(
        &self,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<Option<Vec<u8>>, BucketError> {
        self.allowed(key)?;
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .set_version_id(version_id.map(str::to_owned))
            .send()
            .await
        {
            Ok(output) => output,
            Err(error) if missing(&error) => return Ok(None),
            Err(error) => return Err(classify(&error)),
        };
        if output.content_length().is_some_and(|length| {
            u64::try_from(length).map_or(true, |length| length > MANIFEST_LIMIT)
        }) {
            return Err(BucketError::Rejected);
        }
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|_| BucketError::OutcomeUnknown)?;
        Ok(Some(bytes.into_bytes().to_vec()))
    }

    async fn put_manifest(&self, key: &str, body: Vec<u8>) -> Result<(), BucketError> {
        self.allowed(key)?;
        if body.is_empty() || body.len() as u64 > MANIFEST_LIMIT {
            return Err(BucketError::Rejected);
        }
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type("application/json")
            .if_none_match("*")
            .body(ByteStream::from(body))
            .send()
            .await
            .map(|_| ())
            .map_err(|error| classify(&error))
    }

    async fn list_manifests(&self, prefix: &str) -> Result<Vec<String>, BucketError> {
        self.allowed(prefix)?;
        crate::ledger_archive::listing::keys(&self.client, &self.bucket, prefix, OPERATION_BUDGET)
            .await
            .map_err(evidence_error)
    }

    async fn first_manifest(&self, key: &str) -> Result<Option<Vec<u8>>, BucketError> {
        self.allowed(key)?;
        if self.require_history {
            let limit = i64::try_from(MANIFEST_LIMIT).map_err(|_| BucketError::Rejected)?;
            let first = crate::ledger_archive::history::first_retained(
                &self.client,
                &self.bucket,
                key,
                limit,
                OPERATION_BUDGET,
            )
            .await
            .map_err(evidence_error);
            return match first {
                Err(BucketError::OutcomeUnknown) => Err(self.versions_or_unknown(key).await),
                other => other,
            };
        }
        let Some(first) = first_versions(self.versions_of(key).await?)
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        self.get_manifest(key, first.version_id.as_deref()).await
    }

    /// The shared history reader reports any 5xx as an unknown outcome. A
    /// store without versioning answers the S3 code `NotImplemented` to every
    /// listing: one probe tells it apart, so the operator is not sent to
    /// retry. Only that code means "unsupported"; any other failure of the
    /// probe (access denied, timeout, 5xx, a broken answer) is reported as
    /// its own error, never as a missing feature.
    async fn versions_or_unknown(&self, key: &str) -> BucketError {
        let probe = self
            .client
            .list_object_versions()
            .bucket(&self.bucket)
            .prefix(key)
            .max_keys(1)
            .send()
            .await;
        match probe {
            Err(SdkError::ServiceError(service))
                if service.err().meta().code() == Some("NotImplemented") =>
            {
                BucketError::VersionsUnsupported
            }
            Err(error) => classify(&error),
            // The listing works, so the history reader's failure was not about
            // missing versioning: its outcome stays unknown.
            Ok(_) => BucketError::OutcomeUnknown,
        }
    }

    /// Garage keeps one version per key: ListObjectsV2 is the single-version
    /// path used only for disposable databases and local fixtures.
    async fn versions_of(&self, key: &str) -> Result<Vec<ObjectVersion>, BucketError> {
        let mut versions = Vec::new();
        let mut token = None;
        let mut pages = Pages::default();
        loop {
            let page = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(key)
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|error| classify(&error))?;
            for object in page.contents() {
                let listed = object
                    .key()
                    .filter(|k| k.starts_with(key))
                    .ok_or(BucketError::Rejected)?;
                if listed != key {
                    continue;
                }
                if !versions.is_empty() {
                    return Err(BucketError::Rejected);
                }
                let last_modified = object
                    .last_modified()
                    .and_then(|at| chrono::DateTime::from_timestamp(at.secs(), at.subsec_nanos()))
                    .ok_or(BucketError::Rejected)?;
                versions.push(ObjectVersion {
                    key: key.to_owned(),
                    version_id: None,
                    last_modified,
                });
            }
            token = pages.next(page.is_truncated(), page.next_continuation_token())?;
            if token.is_none() {
                return Ok(versions);
            }
        }
    }

    async fn digest_of(
        &self,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<Option<ObjectDigest>, BucketError> {
        self.allowed(key)?;
        if self.require_history && version_id.is_none() {
            return Err(BucketError::Rejected);
        }
        self.digest(key.to_owned(), version_id).await
    }
}

impl BackupSource for S3Bucket {
    fn digests<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<ObjectDigest>> {
        Box::pin(self.digests_under(prefix))
    }
}

impl ManifestSink for S3Bucket {
    fn current<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        Box::pin(self.get_manifest(key, None))
    }
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        if self.require_history {
            return Box::pin(self.first_manifest(key));
        }
        Box::pin(self.get_manifest(key, None))
    }
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BucketFuture<'a, ()> {
        Box::pin(self.put_manifest(key, body))
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<String>> {
        Box::pin(self.list_manifests(prefix))
    }
}

impl ManifestHistory for S3Bucket {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        Box::pin(self.first_manifest(key))
    }
    fn reads_single_version(&self) -> bool {
        !self.require_history
    }
}

impl VersionedSource for S3Bucket {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version_id: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        Box::pin(self.digest_of(key, version_id))
    }
    fn reads_single_version(&self) -> bool {
        !self.require_history
    }
}

fn client(
    settings: &LifecycleCopySettings,
    access_key_id: &SecretString,
    secret_access_key: &SecretString,
) -> aws_sdk_s3::Client {
    let http = crate::s3_http::http_client(&settings.endpoint);
    let credentials = Credentials::new(
        access_key_id.expose_secret(),
        secret_access_key.expose_secret(),
        None,
        None,
        "metrilark-backup-manifest",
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

fn missing<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> bool {
    matches!(error, SdkError::ServiceError(service) if service.raw().status().as_u16() == 404)
}

/// The stable kind of an SDK failure; messages are never read.
fn classify<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> BucketError {
    match error {
        SdkError::TimeoutError(_) | SdkError::ResponseError(_) => BucketError::OutcomeUnknown,
        SdkError::DispatchFailure(failure) if failure.is_timeout() => BucketError::OutcomeUnknown,
        SdkError::DispatchFailure(failure) if failure.is_io() => BucketError::Unreachable,
        SdkError::ServiceError(service) => match service.raw().status().as_u16() {
            401 | 403 => BucketError::Auth,
            409 | 412 => BucketError::Precondition,
            500..=599 => BucketError::OutcomeUnknown,
            _ => BucketError::Rejected,
        },
        _ => BucketError::Rejected,
    }
}

fn check_version(
    strict: bool,
    requested: Option<&str>,
    returned: Option<&str>,
    deleted: Option<bool>,
) -> Result<(), BucketError> {
    if deleted == Some(true)
        || requested.is_some() && requested != returned
        || strict
            && !returned.is_some_and(|id| {
                !id.is_empty() && id.trim() == id && !id.eq_ignore_ascii_case("null")
            })
    {
        return Err(BucketError::Rejected);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_local_http_fixtures_may_skip_history() {
        let local = LifecycleCopySettings {
            endpoint: "http://127.0.0.1:3900".to_owned(),
            ..Default::default()
        };
        for env in [None, Some(DeployEnv::Production), Some(DeployEnv::Staging)] {
            assert!(!local.is_local_garage(env));
        }
        for env in [
            DeployEnv::Development,
            DeployEnv::Test,
            DeployEnv::StagingLocal,
        ] {
            assert!(local.is_local_garage(Some(env)));
            for endpoint in [
                "https://localhost",
                "http://s3.example.org",
                "https://s3.example.org",
            ] {
                let remote = LifecycleCopySettings {
                    endpoint: endpoint.to_owned(),
                    ..Default::default()
                };
                assert!(!remote.is_local_garage(Some(env)));
            }
        }
    }

    #[test]
    fn backup_listing_requires_an_explicit_end_and_fresh_tokens() {
        let mut pages = Pages::default();
        for token in ["first", "second"] {
            assert_eq!(
                pages.next(Some(true), Some(token)),
                Ok(Some(token.to_owned()))
            );
        }
        for (flag, next) in [
            (None, None),
            (Some(false), Some("more")),
            (Some(true), None),
            (Some(true), Some("")),
            (Some(true), Some(" padded ")),
            (Some(true), Some("first")),
        ] {
            assert_eq!(pages.next(flag, next), Err(BucketError::Rejected));
        }
        assert_eq!(pages.next(Some(false), None), Ok(None));
    }

    #[test]
    fn backup_version_metadata_must_match_the_manifest() {
        assert_eq!(check_version(false, None, None, None), Ok(()));
        assert_eq!(check_version(true, None, Some("v1"), None), Ok(()));
        assert_eq!(
            check_version(true, Some("v1"), Some("v1"), Some(false)),
            Ok(())
        );
        for returned in [None, Some(""), Some("null"), Some(" v1"), Some("v2")] {
            assert!(check_version(true, Some("v1"), returned, None).is_err());
        }
        assert!(check_version(true, None, Some("null"), None).is_err());
        assert!(check_version(true, None, None, None).is_err());
        assert!(check_version(false, Some("v1"), Some("v2"), None).is_err());
        assert!(check_version(true, Some("v1"), Some("v1"), Some(true)).is_err());
    }
}

mod restore_verify;
pub use restore_verify::{HISTORY_CONFIGURATION_INVALID, SINGLE_VERSION_STAND_KEY, VerifyHistory};

#[cfg(test)]
#[path = "backup_store/wire_tests.rs"]
mod wire_tests;
