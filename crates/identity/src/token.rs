//! Opaque credentials: hashing always consumes decoded entropy, never its wire encoding.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid_token")]
pub struct TokenError;
// Two explicit types instead of a local macro: the tracing source lint rejects macros it cannot audit.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenDigest([u8; 32]);
impl TokenDigest {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
impl fmt::Debug for TokenDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenDigest([redacted])")
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionDigest([u8; 32]);
impl SessionDigest {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
impl fmt::Debug for SessionDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionDigest([redacted])")
    }
}
#[derive(Clone)]
pub struct RawToken(SecretString);
impl fmt::Debug for RawToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RawToken([redacted])")
    }
}
impl RawToken {
    pub fn generate() -> Result<Self, TokenError> {
        let mut bytes = [0u8; 32];
        OsRng.try_fill_bytes(&mut bytes).map_err(|_| TokenError)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes).into()))
    }
    pub fn parse(value: &str) -> Result<Self, TokenError> {
        if value.len() != 43 {
            return Err(TokenError);
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| TokenError)?;
        if bytes.len() != 32 || URL_SAFE_NO_PAD.encode(&bytes) != value {
            return Err(TokenError);
        }
        Ok(Self(value.into()))
    }
    pub fn expose(&self) -> SecretString {
        self.0.clone()
    }
    pub fn digest(&self) -> TokenDigest {
        TokenDigest(self.hash())
    }
    pub fn session_digest(&self) -> SessionDigest {
        SessionDigest(self.hash())
    }
    fn hash(&self) -> [u8; 32] {
        // Construction has already checked canonical length and encoding.
        let bytes = URL_SAFE_NO_PAD
            .decode(self.0.expose_secret())
            .expect("validated token encoding");
        Sha256::digest(bytes).into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn digest_is_of_entropy_and_wire_is_strict() {
        let raw = URL_SAFE_NO_PAD.encode([19u8; 32]);
        let token = RawToken::parse(&raw).expect("token");
        assert_eq!(
            token.digest().as_bytes(),
            &<[u8; 32]>::from(Sha256::digest([19u8; 32]))
        );
        assert_ne!(
            token.digest().as_bytes(),
            &<[u8; 32]>::from(Sha256::digest(raw.as_bytes()))
        );
        assert!(RawToken::parse(&(raw.clone() + "=")).is_err());
        assert!(!format!("{token:?}").contains(&raw));
    }
    #[test]
    fn mint_is_unique() {
        assert_ne!(
            RawToken::generate().expect("rng").digest(),
            RawToken::generate().expect("rng").digest()
        );
    }
}
