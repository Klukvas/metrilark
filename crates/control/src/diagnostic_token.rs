//! Diagnostic token issuance (ADR-0003 §10 / OpenAPI `DiagnosticTokenValue`).
//! Same packing as the public identifier, with kind `dt` instead of `pk`.
use chrono::{DateTime, Duration, Utc};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
pub const TTL: Duration = Duration::minutes(15);
pub const MAX_EVENTS: i32 = 10;
pub const HOURLY_LIMIT: i64 = 20;

#[derive(Debug, Clone)]
pub struct Input {
    pub environment: String,
    pub source_class: String,
}
impl Input {
    pub fn validate(&self) -> Result<(), crate::project::Validation> {
        let invalid = |path| crate::project::Validation {
            path: String::from(path),
            code: "invalid_format",
        };
        prefix(&self.environment).ok_or_else(|| invalid("/environment"))?;
        if !matches!(
            self.source_class.as_str(),
            "public_browser" | "trusted_server"
        ) {
            return Err(invalid("/source_class"));
        }
        Ok(())
    }
}

/// Contains the only recoverable secret; Debug never reveals it.
pub struct Issued {
    token: String,
    pub hash: [u8; 32],
}
impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued").finish_non_exhaustive()
    }
}
impl Issued {
    pub fn generate(environment: &str) -> Option<Self> {
        let mut entropy = [0; 16];
        OsRng.try_fill_bytes(&mut entropy).ok()?;
        Self::from_entropy(environment, &entropy)
    }
    fn from_entropy(environment: &str, entropy: &[u8; 16]) -> Option<Self> {
        let token = encode(environment, entropy)?;
        Some(Self {
            hash: Sha256::digest(token.as_bytes()).into(),
            token,
        })
    }
    pub fn into_token(self) -> String {
        self.token
    }
}

pub fn expires_at(now: DateTime<Utc>) -> DateTime<Utc> {
    now + TTL
}

pub fn prefix(environment: &str) -> Option<&'static str> {
    match environment {
        "production" => Some("mlk_prod_dt_"),
        "staging" => Some("mlk_stg_dt_"),
        _ => None,
    }
}

fn encode(environment: &str, entropy: &[u8; 16]) -> Option<String> {
    let prefix = prefix(environment)?;
    let body = encode_bytes(entropy);
    let checksum = encode_bytes(&crc32(body.as_bytes()).to_be_bytes());
    Some(format!("{prefix}{body}{checksum}"))
}

fn encode_bytes(bytes: &[u8]) -> String {
    let bits = bytes.len() * 8;
    (0..bits.div_ceil(5))
        .map(|group| {
            let index = (0..5).fold(0usize, |value, bit| {
                let position = group * 5 + bit;
                (value << 1)
                    | if position < bits {
                        usize::from((bytes[position / 8] >> (7 - position % 8)) & 1)
                    } else {
                        0
                    }
            });
            char::from(ALPHABET[index])
        })
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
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
    fn normative_vectors_match_ids_fixture() {
        let cases = [
            (
                "production",
                [
                    0x8f, 0x3a, 0x01, 0xc4, 0x5e, 0x7b, 0x9d, 0x20, 0x61, 0xf4, 0xa3, 0xc8, 0xb0,
                    0x7e, 0x5d, 0x19,
                ],
                "mlk_prod_dt_hwx03h2yfeej0rfmmf4b0zjx34smsjtg0",
            ),
            (
                "staging",
                [
                    0x1c, 0x2d, 0x3e, 0x4f, 0x50, 0x61, 0x72, 0x83, 0x94, 0xa5, 0xb6, 0xc7, 0xd8,
                    0xe9, 0xfa, 0x0b,
                ],
                "mlk_stg_dt_3gpkwktgc5s87555pv3xhtft1cb8h4vj0",
            ),
        ];
        for (environment, entropy, wire) in cases {
            let issued = Issued::from_entropy(environment, &entropy).expect("encode");
            assert_eq!(issued.token, wire);
            assert_eq!(
                issued.hash,
                <[u8; 32]>::from(Sha256::digest(wire.as_bytes()))
            );
            assert!(format!("{issued:?}").contains("Issued"));
            assert!(!format!("{issued:?}").contains("mlk_"));
        }
    }

    #[test]
    fn input_rejects_closed_sets() {
        assert!(
            Input {
                environment: "production".into(),
                source_class: "public_browser".into(),
            }
            .validate()
            .is_ok()
        );
        assert!(
            Input {
                environment: "dev".into(),
                source_class: "public_browser".into(),
            }
            .validate()
            .is_err()
        );
        assert!(
            Input {
                environment: "production".into(),
                source_class: "other".into(),
            }
            .validate()
            .is_err()
        );
    }
}
