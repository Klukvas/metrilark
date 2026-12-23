//! NFKC policy and bounded, cancellation-safe Argon2id work.
use crate::{BannedPasswords, EmailForms};
use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version,
    password_hash::SaltString,
};
use rand::{RngCore, rngs::OsRng};
use secrecy::{ExposeSecret, SecretString};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    #[error("password_too_short")]
    TooShort,
    #[error("password_too_long")]
    TooLong,
    #[error("password_context")]
    Context,
    #[error("password_breached")]
    Breached,
    #[error("auth_busy")]
    Busy,
    #[error("invalid_password_configuration")]
    InvalidConfiguration,
    #[error("password_hash_failed")]
    HashFailure,
}
#[derive(Debug, Clone)]
pub struct StoredPassword {
    pub phc: SecretString,
    pub pepper_kid: u32,
}
#[derive(Debug, Clone)]
pub struct PasswordPepper {
    pub kid: u32,
    pub secret: SecretString,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordVerification {
    Invalid,
    Verified { rehash: bool },
    Busy,
}
#[derive(Debug)]
struct WorkGate {
    active: Arc<Semaphore>,
    admitted: Arc<Semaphore>,
}
impl WorkGate {
    fn new() -> Self {
        Self {
            active: Arc::new(Semaphore::new(2)),
            admitted: Arc::new(Semaphore::new(18)),
        }
    }
    async fn enter(&self) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), PasswordError> {
        let admission = self
            .admitted
            .clone()
            .try_acquire_owned()
            .map_err(|_| PasswordError::Busy)?;
        let active = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.active.clone().acquire_owned(),
        )
        .await
        .map_err(|_| PasswordError::Busy)?
        .map_err(|_| PasswordError::Busy)?;
        Ok((admission, active))
    }
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, PasswordError> {
        let permits = self.enter().await?;
        // Both permits live in the blocking closure. Dropping an HTTP future cannot release
        // memory/CPU capacity while its uncancellable Argon2 invocation still runs.
        tokio::task::spawn_blocking(move || {
            let _permits = permits;
            work()
        })
        .await
        .map_err(|_| PasswordError::HashFailure)
    }
}
#[derive(Debug, Clone)]
pub struct PasswordEngine {
    current: PasswordPepper,
    previous: Vec<PasswordPepper>,
    filter: BannedPasswords,
    dummy: StoredPassword,
    gate: Arc<WorkGate>,
    #[cfg(any(test, feature = "test-hooks"))]
    rehash_failure: Option<PasswordError>,
    #[cfg(any(test, feature = "test-hooks"))]
    new_hash_calls: Arc<std::sync::atomic::AtomicUsize>,
}
impl PasswordEngine {
    pub fn new(
        current: PasswordPepper,
        previous: Vec<PasswordPepper>,
    ) -> Result<Self, PasswordError> {
        Self::with_filter(current, previous, BannedPasswords::embedded()?)
    }
    pub fn with_filter(
        current: PasswordPepper,
        previous: Vec<PasswordPepper>,
        filter: BannedPasswords,
    ) -> Result<Self, PasswordError> {
        if current.secret.expose_secret().len() < 32
            || previous
                .iter()
                .any(|p| p.secret.expose_secret().len() < 32 || p.kid == current.kid)
            || previous
                .iter()
                .enumerate()
                .any(|(i, p)| previous[..i].iter().any(|q| q.kid == p.kid))
        {
            return Err(PasswordError::InvalidConfiguration);
        }
        let dummy = hash_password(
            &SecretString::from("metrilark-fixed-dummy-password"),
            &current,
        )?;
        Ok(Self {
            current,
            previous,
            filter,
            dummy,
            gate: Arc::new(WorkGate::new()),
            #[cfg(any(test, feature = "test-hooks"))]
            rehash_failure: None,
            #[cfg(any(test, feature = "test-hooks"))]
            new_hash_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }
    pub fn validate_new(
        &self,
        password: &SecretString,
        email: &EmailForms,
    ) -> Result<SecretString, PasswordError> {
        let normalized = normalize(password)?;
        let length = normalized.expose_secret().chars().count();
        if length < 15 {
            return Err(PasswordError::TooShort);
        }
        let folded = normalized.expose_secret().to_lowercase();
        let local = email.canonical().split('@').next().unwrap_or_default();
        if folded == "metrilark" || folded == email.canonical() || folded == local {
            return Err(PasswordError::Context);
        }
        if self.filter.contains_normalized(normalized.expose_secret()) {
            return Err(PasswordError::Breached);
        }
        Ok(normalized)
    }
    pub async fn hash_new(
        &self,
        password: &SecretString,
        email: &EmailForms,
    ) -> Result<StoredPassword, PasswordError> {
        #[cfg(any(test, feature = "test-hooks"))]
        self.new_hash_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let normalized = self.validate_new(password, email)?;
        self.hash_normalized(normalized).await
    }
    /// Test-only count of new-password hashing calls, shared across engine clones.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn new_hash_calls(&self) -> usize {
        self.new_hash_calls
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Only call after successful verification. Existing passwords do not run new-password policy.
    pub async fn rehash(&self, password: &SecretString) -> Result<StoredPassword, PasswordError> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(error) = self.rehash_failure {
            return Err(error);
        }
        self.hash_normalized(normalize(password)?).await
    }
    /// Injects a failure only in the optional upgrade, leaving verification and new hashes real.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_rehash_failure(self, error: PasswordError) -> Self {
        Self {
            rehash_failure: Some(error),
            ..self
        }
    }
    async fn hash_normalized(
        &self,
        password: SecretString,
    ) -> Result<StoredPassword, PasswordError> {
        let pepper = self.current.clone();
        self.gate
            .run(move || hash_password(&password, &pepper))
            .await?
    }
    pub async fn verify(
        &self,
        password: &SecretString,
        stored: Option<&StoredPassword>,
    ) -> PasswordVerification {
        let normalized = normalize(password);
        let malformed = normalized.is_err();
        let normalized =
            normalized.unwrap_or_else(|_| SecretString::from("invalid-oversized-input"));
        let candidate = stored.filter(|s| !malformed && valid_phc(s.phc.expose_secret()));
        let pepper = candidate.and_then(|s| {
            std::iter::once(&self.current)
                .chain(self.previous.iter())
                .find(|p| p.kid == s.pepper_kid)
        });
        let real = candidate.is_some() && pepper.is_some();
        let pepper = pepper.unwrap_or(&self.current).clone();
        let selected = if real {
            candidate.expect("present")
        } else {
            &self.dummy
        }
        .clone();
        let current_kid = self.current.kid;
        let result = self
            .gate
            .run(move || {
                let Ok(parsed) = PasswordHash::new(selected.phc.expose_secret()) else {
                    return PasswordVerification::Invalid;
                };
                let Ok(argon) = argon(&pepper) else {
                    return PasswordVerification::Invalid;
                };
                if argon
                    .verify_password(normalized.expose_secret().as_bytes(), &parsed)
                    .is_err()
                    || !real
                {
                    return PasswordVerification::Invalid;
                }
                PasswordVerification::Verified {
                    rehash: selected.pepper_kid != current_kid || !current_params(&parsed),
                }
            })
            .await;
        match result {
            Ok(value) => value,
            Err(PasswordError::Busy) => PasswordVerification::Busy,
            Err(_) => PasswordVerification::Invalid,
        }
    }
}
fn normalize(value: &SecretString) -> Result<SecretString, PasswordError> {
    if value.expose_secret().len() > 16_384 {
        return Err(PasswordError::TooLong);
    }
    let normalized: String = value.expose_secret().nfkc().collect();
    if normalized.chars().count() > 128 {
        return Err(PasswordError::TooLong);
    }
    Ok(normalized.into())
}
fn params() -> Params {
    Params::new(19456, 2, 1, None).expect("fixed parameters")
}
fn argon(pepper: &PasswordPepper) -> Result<Argon2<'_>, PasswordError> {
    Argon2::new_with_secret(
        pepper.secret.expose_secret().as_bytes(),
        Algorithm::Argon2id,
        Version::V0x13,
        params(),
    )
    .map_err(|_| PasswordError::InvalidConfiguration)
}
fn hash_password(
    password: &SecretString,
    pepper: &PasswordPepper,
) -> Result<StoredPassword, PasswordError> {
    let mut salt_bytes = [0u8; 16];
    OsRng
        .try_fill_bytes(&mut salt_bytes)
        .map_err(|_| PasswordError::HashFailure)?;
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|_| PasswordError::HashFailure)?;
    let phc = argon(pepper)?
        .hash_password(password.expose_secret().as_bytes(), &salt)
        .map_err(|_| PasswordError::HashFailure)?
        .to_string();
    Ok(StoredPassword {
        phc: phc.into(),
        pepper_kid: pepper.kid,
    })
}
fn valid_phc(value: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(value) else {
        return false;
    };
    parsed.algorithm.as_str() == "argon2id"
        && parsed.version == Some(19)
        && parsed
            .params
            .get_decimal("m")
            .is_some_and(|m| (8..=19456).contains(&m))
        && parsed
            .params
            .get_decimal("t")
            .is_some_and(|t| (1..=2).contains(&t))
        && parsed.params.get_decimal("p") == Some(1)
        && parsed.hash.is_some()
        && parsed.salt.is_some()
}
fn current_params(parsed: &PasswordHash<'_>) -> bool {
    parsed.algorithm.as_str() == "argon2id"
        && parsed.version == Some(19)
        && parsed.params.get_decimal("m") == Some(19456)
        && parsed.params.get_decimal("t") == Some(2)
        && parsed.params.get_decimal("p") == Some(1)
        && parsed.hash.as_ref().is_some_and(|hash| hash.len() == 32)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn engine(kid: u32, secret: char, previous: Vec<PasswordPepper>) -> PasswordEngine {
        PasswordEngine::new(
            PasswordPepper {
                kid,
                secret: secret.to_string().repeat(32).into(),
            },
            previous,
        )
        .expect("engine")
    }
    #[test]
    fn nfkc_length_precedes_policy_and_context_matches_whole_password() {
        let engine = engine(1, 'p', vec![]);
        let email = EmailForms::parse("a@example.com").expect("email");
        assert_eq!(
            engine.validate_new(&"ﬃ".repeat(4).into(), &email).err(),
            Some(PasswordError::TooShort)
        );
        assert!(engine.validate_new(&"ﬃ".repeat(5).into(), &email).is_ok());
        assert_eq!(
            engine.validate_new(&"ﬃ".repeat(43).into(), &email).err(),
            Some(PasswordError::TooLong)
        );
        let long = EmailForms::parse("longcontextusername@example.com").expect("email");
        assert_eq!(
            engine
                .validate_new(&"ＬＯＮＧＣＯＮＴＥＸＴＵＳＥＲＮＡＭＥ".into(), &long)
                .err(),
            Some(PasswordError::Context)
        );
        assert!(
            engine
                .validate_new(&"a copper zephyr with 7 violets!".into(), &email)
                .is_ok()
        );
    }
    #[tokio::test]
    async fn pepper_normalization_dummy_and_rehash() {
        let old = engine(1, 'a', vec![]);
        let email = EmailForms::parse("person@example.com").expect("email");
        let password = SecretString::from("violet ﬃ nebula 91!");
        let stored = old.hash_new(&password, &email).await.expect("hash");
        let new = engine(
            2,
            'b',
            vec![PasswordPepper {
                kid: 1,
                secret: "a".repeat(32).into(),
            }],
        );
        assert_eq!(
            new.verify(&SecretString::from("violet ffi nebula 91!"), Some(&stored))
                .await,
            PasswordVerification::Verified { rehash: true }
        );
        assert_eq!(
            new.verify(&"incorrect password".into(), Some(&stored))
                .await,
            PasswordVerification::Invalid
        );
        assert_eq!(
            new.verify(&password, None).await,
            PasswordVerification::Invalid
        );
        let rehashed = new.rehash(&password).await.expect("rehash");
        assert_eq!(
            new.verify(&password, Some(&rehashed)).await,
            PasswordVerification::Verified { rehash: false }
        );
    }
    #[tokio::test]
    async fn rehash_failure_hook_preserves_verification_and_new_password_hashing() {
        let email = EmailForms::parse("rehash@example.test").expect("email");
        let password = SecretString::from("violet copper nebula 91!");
        let stored = engine(1, 'a', vec![])
            .hash_new(&password, &email)
            .await
            .expect("old hash");
        let engine = engine(
            2,
            'b',
            vec![PasswordPepper {
                kid: 1,
                secret: "a".repeat(32).into(),
            }],
        );
        for error in [PasswordError::Busy, PasswordError::HashFailure] {
            let failing = engine.clone().with_rehash_failure(error);
            assert_eq!(
                failing.verify(&password, Some(&stored)).await,
                PasswordVerification::Verified { rehash: true }
            );
            assert_eq!(failing.rehash(&password).await.err(), Some(error));
            assert_eq!(
                failing
                    .verify(&"wrong password".into(), Some(&stored))
                    .await,
                PasswordVerification::Invalid
            );
            assert!(failing.hash_new(&password, &email).await.is_ok());
        }
        let upgraded = engine.rehash(&password).await.expect("unaffected engine");
        assert_eq!(
            engine.verify(&password, Some(&upgraded)).await,
            PasswordVerification::Verified { rehash: false }
        );
    }
    #[tokio::test]
    async fn raw_130_codepoints_can_normalize_to_65_and_verify() {
        let engine = engine(1, 'p', vec![]);
        let email = EmailForms::parse("person@example.com").expect("email");
        let raw: SecretString = "e\u{301}".repeat(65).into();
        assert_eq!(raw.expose_secret().chars().count(), 130);
        let normalized = engine
            .validate_new(&raw, &email)
            .expect("normalized policy");
        assert_eq!(normalized.expose_secret().chars().count(), 65);
        let stored = engine.hash_new(&raw, &email).await.expect("create");
        assert_eq!(
            engine.verify(&raw, Some(&stored)).await,
            PasswordVerification::Verified { rehash: false }
        );
        assert_eq!(
            engine.verify(&"é".repeat(65).into(), Some(&stored)).await,
            PasswordVerification::Verified { rehash: false }
        );
    }
    #[test]
    fn ascii_length_boundaries_and_full_email_context() {
        let engine = engine(1, 'p', vec![]);
        let email = EmailForms::parse("a@example.com").expect("email");
        assert_eq!(
            engine.validate_new(&"z9!".repeat(4).into(), &email).err(),
            Some(PasswordError::TooShort)
        );
        assert!(engine.validate_new(&"z9!".repeat(5).into(), &email).is_ok());
        assert!(
            engine
                .validate_new(&format!("{}!9", "q".repeat(126)).into(), &email)
                .is_ok()
        );
        assert_eq!(
            engine
                .validate_new(&format!("{}!9", "q".repeat(127)).into(), &email)
                .err(),
            Some(PasswordError::TooLong)
        );
        let context = EmailForms::parse("longcontextusername@example.com").expect("email");
        assert_eq!(
            engine
                .validate_new(&"LONGCONTEXTUSERNAME@EXAMPLE.COM".into(), &context)
                .err(),
            Some(PasswordError::Context)
        );
    }
    #[tokio::test]
    async fn cancellation_keeps_permit_until_blocking_work_finishes() {
        let gate = Arc::new(WorkGate::new());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let task_gate = gate.clone();
        let task = tokio::spawn(async move {
            task_gate
                .run(move || {
                    let _ = started_tx.send(());
                    release_rx.recv().expect("release");
                })
                .await
        });
        started_rx.await.expect("started");
        assert_eq!(gate.active.available_permits(), 1);
        task.abort();
        let _ = task.await;
        assert_eq!(gate.active.available_permits(), 1);
        assert_eq!(gate.admitted.available_permits(), 17);
        release_tx.send(()).expect("release");
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while gate.active.available_permits() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker finishes");
    }
    #[tokio::test]
    async fn queue_is_bounded_and_wait_times_out() {
        let gate = WorkGate::new();
        let active = gate
            .active
            .clone()
            .acquire_many_owned(2)
            .await
            .expect("take active");
        assert!(matches!(gate.enter().await, Err(PasswordError::Busy)));
        let admitted = gate
            .admitted
            .clone()
            .acquire_many_owned(18)
            .await
            .expect("take admission");
        assert!(matches!(gate.enter().await, Err(PasswordError::Busy)));
        drop(admitted);
        drop(active);
    }
}
