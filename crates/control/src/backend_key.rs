//! Backend credential issuance (ADR-0003 §10). This implementation chooses
//! big-endian base62 with the 0-9A-Za-z alphabet, padded to 43 digits; the
//! six-digit IEEE CRC32 covers the ASCII body.
use chrono::{DateTime, Utc};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

pub(crate) const ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const SCOPES: [&str; 1] = ["ingest:write"];
pub const ACTIVE_LIMIT: i64 = 5;

#[derive(Debug, Clone)]
pub struct Input {
    pub environment: String,
    pub name: String,
    pub expires_at: Option<DateTime<Utc>>,
}
impl Input {
    pub fn validate(&self) -> Result<(), crate::project::Validation> {
        let invalid = |path| crate::project::Validation {
            path: String::from(path),
            code: "invalid_format",
        };
        prefix(&self.environment).ok_or_else(|| invalid("/environment"))?;
        let name_length = self.name.chars().count();
        if name_length == 0 || name_length > 60 {
            return Err(crate::project::Validation {
                path: "/name".into(),
                code: if name_length == 0 {
                    "required"
                } else {
                    "too_long"
                },
            });
        }
        Ok(())
    }
}

/// Contains the only recoverable secret; its Debug implementation is redacted.
pub struct Issued {
    secret: String,
    pub hash: [u8; 32],
    pub prefix: &'static str,
    pub display_suffix: String,
}
impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued").finish_non_exhaustive()
    }
}
impl Issued {
    pub fn generate(environment: &str) -> Option<Self> {
        let mut entropy = [0; 32];
        OsRng.try_fill_bytes(&mut entropy).ok()?;
        Self::from_entropy(environment, &entropy)
    }
    fn from_entropy(environment: &str, entropy: &[u8; 32]) -> Option<Self> {
        let prefix = prefix(environment)?;
        let body = base62(entropy, 43);
        let checksum = base62(&crc32(body.as_bytes()).to_be_bytes(), 6);
        let secret = format!("{prefix}{body}{checksum}");
        Some(Self {
            hash: Sha256::digest(secret.as_bytes()).into(),
            display_suffix: secret[secret.len() - 4..].to_owned(),
            secret,
            prefix,
        })
    }
    pub fn into_secret(self) -> String {
        self.secret
    }
}

pub fn prefix(environment: &str) -> Option<&'static str> {
    match environment {
        "production" => Some("mlk_prod_sk_"),
        "staging" => Some("mlk_stg_sk_"),
        _ => None,
    }
}

pub(crate) fn base62(bytes: &[u8], width: usize) -> String {
    let mut number = bytes.to_vec();
    let mut result = vec![b'0'; width];
    for digit in result.iter_mut().rev() {
        let mut remainder = 0u16;
        for byte in &mut number {
            let value = remainder * 256 + u16::from(*byte);
            *byte = (value / 62) as u8;
            remainder = value % 62;
        }
        *digit = ALPHABET[usize::from(remainder)];
    }
    result.into_iter().map(char::from).collect()
}
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |value, _| {
            (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_secret_key_vectors_match_the_encoder_and_checksum() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/contracts/fixtures/vectors/ids.json"
        ))
        .expect("shared vectors");
        for vector in vectors["secret_keys"].as_array().expect("secret keys") {
            let raw = vector["input"].as_str().expect("input");
            let environment = match vector["environment"].as_str().expect("environment") {
                "prod" => "production",
                "stg" => "staging",
                _ => panic!("unknown vector environment"),
            };
            let payload = raw
                .strip_prefix(prefix(environment).unwrap())
                .expect("prefix");
            assert_eq!(payload.len(), 49);
            let checksum = base62(&crc32(&payload.as_bytes()[..43]).to_be_bytes(), 6);
            assert_eq!(
                payload[43..] == checksum,
                vector["valid"].as_bool().expect("valid"),
                "{}",
                vector["id"]
            );
            if let Some(hex) = vector["bytes_hex"].as_str() {
                let bytes: [u8; 32] = std::array::from_fn(|i| {
                    u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()
                });
                let issued = Issued::from_entropy(environment, &bytes).expect("issued");
                assert_eq!(issued.secret, raw);
                assert_eq!(
                    issued.display_suffix,
                    vector["display_suffix"].as_str().expect("suffix")
                );
            }
        }
    }
    #[test]
    fn names_use_contract_validation_codes() {
        for (name, expected) in [(String::new(), "required"), ("a".repeat(61), "too_long")] {
            let invalid = Input {
                environment: "production".into(),
                name,
                expires_at: None,
            }
            .validate()
            .unwrap_err();
            assert_eq!(invalid.path, "/name");
            assert_eq!(invalid.code, expected);
        }
    }
    #[test]
    fn packing_hash_suffix_and_redaction() {
        for env in ["production", "staging"] {
            for bytes in [[0; 32], [255; 32], std::array::from_fn(|i| i as u8)] {
                let key = Issued::from_entropy(env, &bytes).unwrap();
                let raw = &key.secret;
                let payload = &raw[key.prefix.len()..];
                assert_eq!(payload.len(), 49);
                assert!(payload.bytes().all(|b| ALPHABET.contains(&b)));
                assert_eq!(
                    &payload[43..],
                    base62(&crc32(&payload.as_bytes()[..43]).to_be_bytes(), 6)
                );
                assert_eq!(key.hash, <[u8; 32]>::from(Sha256::digest(raw.as_bytes())));
                assert_eq!(key.display_suffix, raw[raw.len() - 4..]);
                assert!(!format!("{key:?}").contains(raw));
            }
        }
        // Fixed vectors independently calculated with integer divmod and zlib.
        for (bytes, expected) in [
            ([0; 32], "00000000000000000000000000000000000000000002CZclj"),
            (
                [255; 32],
                "yhjskwdA6OZ1AL1YmHWZWm8LLG7HjnuCA2j5rOw8Xp13sRzl1",
            ),
            (
                std::array::from_fn(|i| i as u8),
                "003aUlTJC7tjlCTQj2uNU3MFagCXG9LRKRcwGkBIDlf1Yo7hP",
            ),
        ] {
            assert_eq!(
                Issued::from_entropy("production", &bytes).unwrap().secret,
                format!("mlk_prod_sk_{expected}")
            );
        }
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        assert_eq!(base62(&[255], 2), "47");
    }
}
