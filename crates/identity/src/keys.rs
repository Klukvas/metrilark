//! Purpose separated application keys and the bounded master-key overlap.
use crate::SessionDigest;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, SecretString};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const GOOGLE_FLOW_LABEL: &[u8] = b"metrilark/auth/google-flow/v1";

#[derive(Debug, thiserror::Error)]
#[error("invalid_identity_key_configuration")]
pub struct KeyError;
#[derive(Debug, Clone)]
pub struct PreviousMasterKey {
    pub kid: u32,
    pub secret: SecretString,
    pub rotated_at: DateTime<Utc>,
}
#[derive(Clone)]
pub struct SessionKeys {
    current_kid: u32,
    csrf: [u8; 32],
    mail: [u8; 32],
    google: [u8; 32],
    previous: Option<PreviousKeys>,
    suppression: SecretString,
}
#[derive(Clone)]
struct PreviousKeys {
    csrf: [u8; 32],
    google: [u8; 32],
    rotated_at: DateTime<Utc>,
}
impl PreviousKeys {
    fn accepted_at(&self, now: DateTime<Utc>) -> bool {
        now >= self.rotated_at && now.signed_duration_since(self.rotated_at) < Duration::hours(24)
    }
}
impl std::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionKeys")
            .field("current_kid", &self.current_kid)
            .finish_non_exhaustive()
    }
}
impl SessionKeys {
    pub fn new(
        current_kid: u32,
        current: SecretString,
        previous: Option<PreviousMasterKey>,
        suppression: SecretString,
    ) -> Result<Self, KeyError> {
        if current.expose_secret().len() < 32 || suppression.expose_secret().len() < 32 {
            return Err(KeyError);
        }
        let csrf = derive(&current, b"metrilark/auth/csrf/v1")?;
        let mail = derive(&current, b"metrilark/auth/email-limit/v1")?;
        let google = derive(&current, GOOGLE_FLOW_LABEL)?;
        let previous = previous
            .map(|p| {
                if p.kid == current_kid || p.secret.expose_secret().len() < 32 {
                    return Err(KeyError);
                };
                Ok(PreviousKeys {
                    csrf: derive(&p.secret, b"metrilark/auth/csrf/v1")?,
                    google: derive(&p.secret, GOOGLE_FLOW_LABEL)?,
                    rotated_at: p.rotated_at,
                })
            })
            .transpose()?;
        Ok(Self {
            current_kid,
            csrf,
            mail,
            google,
            previous,
            suppression,
        })
    }
    pub fn csrf(&self, digest: &SessionDigest) -> SecretString {
        URL_SAFE_NO_PAD
            .encode(mac(&self.csrf, digest.as_bytes()))
            .into()
    }
    pub fn verify_csrf(&self, digest: &SessionDigest, wire: &str) -> bool {
        self.verify_at(digest, wire, Utc::now())
    }
    fn verify_at(&self, digest: &SessionDigest, wire: &str, now: DateTime<Utc>) -> bool {
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(wire) else {
            return false;
        };
        if bytes.len() != 32 || URL_SAFE_NO_PAD.encode(&bytes) != wire {
            return false;
        }
        let current = mac(&self.csrf, digest.as_bytes()).ct_eq(bytes.as_slice());
        let (old, eligible) = self
            .previous
            .as_ref()
            .map(|previous| {
                (
                    mac(&previous.csrf, digest.as_bytes()),
                    previous.accepted_at(now),
                )
            })
            .unwrap_or(([0; 32], false));
        bool::from(
            current | (old.ct_eq(bytes.as_slice()) & subtle::Choice::from(u8::from(eligible))),
        )
    }
    #[cfg(feature = "test-hooks")]
    pub fn verify_csrf_at(&self, digest: &SessionDigest, wire: &str, now: DateTime<Utc>) -> bool {
        self.verify_at(digest, wire, now)
    }
    /// The key new Google flows are sealed with.
    pub(crate) fn google_flow(&self) -> &[u8; 32] {
        &self.google
    }
    /// The keys a returning Google flow may be sealed with: a flow started
    /// just before a rotation finishes on the previous one.
    pub(crate) fn google_flow_accepted(
        &self,
        now: DateTime<Utc>,
    ) -> impl Iterator<Item = &[u8; 32]> {
        let previous = self.previous.as_ref().filter(|p| p.accepted_at(now));
        std::iter::once(&self.google).chain(previous.map(|p| &p.google))
    }
    pub fn limit_mac(&self, limit: &str) -> [u8; 32] {
        mac(&self.mail, limit.as_bytes())
    }
    pub fn suppression_mac(&self, limit: &str) -> [u8; 32] {
        suppression_mac(&self.suppression, limit)
    }
}
/// The suppression-list HMAC of an address's limit form (ADR-0003 п. 9). The
/// operator's `email unsuppress` holds only this key, never the master key,
/// so it computes the worker's value without a whole `SessionKeys`.
pub fn suppression_mac(key: &SecretString, limit: &str) -> [u8; 32] {
    mac(key.expose_secret().as_bytes(), limit.as_bytes())
}
fn derive(secret: &SecretString, label: &[u8]) -> Result<[u8; 32], KeyError> {
    let mut out = [0; 32];
    Hkdf::<Sha256>::new(
        Some(b"metrilark/auth/v1"),
        secret.expose_secret().as_bytes(),
    )
    .expand(label, &mut out)
    .map_err(|_| KeyError)?;
    Ok(out)
}
pub(crate) fn mac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut h = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary key length");
    h.update(message);
    h.finalize().into_bytes().into()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purpose_separation_and_rotation_boundary() {
        let at = DateTime::from_timestamp(1_000_000, 0).expect("time");
        let old =
            SessionKeys::new(1, "a".repeat(32).into(), None, "s".repeat(32).into()).expect("keys");
        let new = SessionKeys::new(
            2,
            "b".repeat(32).into(),
            Some(PreviousMasterKey {
                kid: 1,
                secret: "a".repeat(32).into(),
                rotated_at: at,
            }),
            "s".repeat(32).into(),
        )
        .expect("keys");
        let digest = SessionDigest::from_bytes([9; 32]);
        let token = old.csrf(&digest);
        assert!(new.verify_at(
            &digest,
            token.expose_secret(),
            at + Duration::hours(24) - Duration::seconds(1)
        ));
        assert!(!new.verify_at(&digest, token.expose_secret(), at + Duration::hours(24)));
        assert!(!new.verify_at(
            &SessionDigest::from_bytes([8; 32]),
            token.expose_secret(),
            at
        ));
        assert_ne!(new.limit_mac("address"), new.suppression_mac("address"));
        assert_eq!(
            old.suppression_mac("address"),
            new.suppression_mac("address")
        );
        // The operator CLI's key-only form is the worker's value (4-08 S15).
        assert_eq!(
            suppression_mac(&"s".repeat(32).into(), "address"),
            new.suppression_mac("address")
        );
    }
}
