//! Read-only API tokens (ADR-0013): `mlk_rt_` + 43 base62 digits of 32 random
//! bytes + the six-digit CRC32 of the body, as backend keys pack theirs. The
//! prefix has no environment: a token reads reports of both.
use crate::backend_key::{ALPHABET, base62, crc32};
use crate::project::Validation;
use chrono::{DateTime, Duration, Utc};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

pub const PREFIX: &str = "mlk_rt_";
/// Active tokens of one user in one organization.
pub const ACTIVE_LIMIT: usize = 5;
pub const DEFAULT_DAYS: i64 = 90;
/// The table repeats this bound in a CHECK.
pub const MAX_DAYS: i64 = 365;

const BODY: usize = 43;
const CHECKSUM: usize = 6;
/// Characters of the body kept to tell tokens apart in a list.
const SHOWN: usize = 4;

#[derive(Debug, Clone)]
pub struct Input {
    pub name: String,
    pub expires_at: Option<DateTime<Utc>>,
}

fn invalid(path: &str, code: &'static str) -> Validation {
    Validation {
        path: path.into(),
        code,
    }
}

impl Input {
    /// The expiry to store, judged on the database clock `now`.
    pub fn validate(&self, now: DateTime<Utc>) -> Result<DateTime<Utc>, Validation> {
        match self.name.chars().count() {
            0 => return Err(invalid("/name", "required")),
            1..=60 => {}
            _ => return Err(invalid("/name", "too_long")),
        }
        if self.name.chars().any(char::is_control) {
            return Err(invalid("/name", "invalid_format"));
        }
        let expires_at = self
            .expires_at
            .unwrap_or(now + Duration::days(DEFAULT_DAYS));
        if expires_at <= now {
            return Err(invalid("/expires_at", "not_in_future"));
        }
        if expires_at > now + Duration::days(MAX_DAYS) {
            return Err(invalid("/expires_at", "too_far"));
        }
        Ok(expires_at)
    }
}

/// Contains the only recoverable secret; its Debug implementation is redacted.
pub struct Issued {
    secret: String,
    pub hash: [u8; 32],
    pub display_prefix: String,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued").finish_non_exhaustive()
    }
}

impl Issued {
    pub fn generate() -> Option<Self> {
        let mut entropy = [0; 32];
        OsRng.try_fill_bytes(&mut entropy).ok()?;
        Some(Self::from_entropy(&entropy))
    }

    fn from_entropy(entropy: &[u8; 32]) -> Self {
        let body = base62(entropy, BODY);
        let secret = format!("{PREFIX}{body}{}", checksum(&body));
        Self {
            hash: digest(&secret),
            display_prefix: secret[..PREFIX.len() + SHOWN].to_owned(),
            secret,
        }
    }

    pub fn into_secret(self) -> String {
        self.secret
    }
}

/// The lookup hash of a well-formed token. A wrong prefix, length, alphabet
/// or checksum is refused here, before the database is asked.
pub fn lookup_hash(raw: &str) -> Option<[u8; 32]> {
    let payload = raw.strip_prefix(PREFIX)?;
    if payload.len() != BODY + CHECKSUM || !payload.bytes().all(|b| ALPHABET.contains(&b)) {
        return None;
    }
    let (body, sum) = payload.split_at(BODY);
    (checksum(body) == sum).then(|| digest(raw))
}

fn checksum(body: &str) -> String {
    base62(&crc32(body.as_bytes()).to_be_bytes(), CHECKSUM)
}

fn digest(raw: &str) -> [u8; 32] {
    Sha256::digest(raw.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, expires_at: Option<DateTime<Utc>>) -> Input {
        Input {
            name: name.into(),
            expires_at,
        }
    }

    #[test]
    fn an_issued_token_is_found_by_its_hash_and_never_printed() {
        for entropy in [[0; 32], [255; 32], std::array::from_fn(|i| i as u8)] {
            let issued = Issued::from_entropy(&entropy);
            assert!(!format!("{issued:?}").contains(&issued.secret));
            assert_eq!(issued.display_prefix, issued.secret[..11]);
            let hash = issued.hash;
            let secret = issued.into_secret();
            assert_eq!(secret.len(), 56);
            assert_eq!(lookup_hash(&secret), Some(hash));
        }
        // The packing is the backend key's: same body and checksum digits.
        assert_eq!(
            Issued::from_entropy(&[0; 32]).into_secret(),
            "mlk_rt_00000000000000000000000000000000000000000002CZclj"
        );
    }

    #[test]
    fn a_malformed_token_never_reaches_the_lookup() {
        let good = Issued::from_entropy(&[7; 32]).into_secret();
        let mut mistyped = good.clone().into_bytes();
        mistyped[10] = if mistyped[10] == b'a' { b'b' } else { b'a' };
        let mistyped = String::from_utf8(mistyped).expect("ASCII");
        for raw in [
            "",
            PREFIX,
            &good[1..],
            &good[..55],
            &format!("{good}0"),
            &format!(" {good}"),
            &good.replacen("mlk_rt_", "mlk_prod_sk_", 1),
            &good.replacen("mlk_rt_", "MLK_RT_", 1),
            &format!("{}\u{e9}{}", &good[..20], &good[22..]),
            &mistyped,
        ] {
            assert_eq!(lookup_hash(raw), None, "{raw}");
        }
    }

    #[test]
    fn expiry_defaults_to_90_days_and_is_bounded() {
        let now = Utc::now();
        assert_eq!(
            input("cli", None).validate(now),
            Ok(now + Duration::days(90))
        );
        let last = now + Duration::days(365);
        assert_eq!(input("cli", Some(last)).validate(now), Ok(last));
        for (expires_at, code) in [
            (now, "not_in_future"),
            (now - Duration::days(1), "not_in_future"),
            (last + Duration::seconds(1), "too_far"),
        ] {
            let error = input("cli", Some(expires_at)).validate(now).unwrap_err();
            assert_eq!((error.path.as_str(), error.code), ("/expires_at", code));
        }
    }

    #[test]
    fn names_use_contract_validation_codes() {
        for (name, code) in [
            (String::new(), "required"),
            ("a".repeat(61), "too_long"),
            ("a\nb".into(), "invalid_format"),
        ] {
            let error = input(&name, None).validate(Utc::now()).unwrap_err();
            assert_eq!((error.path.as_str(), error.code), ("/name", code));
        }
        assert!(input(&"я".repeat(60), None).validate(Utc::now()).is_ok());
    }
}
