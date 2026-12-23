//! Offline, integrity-checked production filter. No network requests on password paths.
use crate::PasswordError;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, sync::Arc};
use xorf::{BinaryFuse16, Filter};
#[derive(Clone)]
pub struct BannedPasswords(Arc<BinaryFuse16>);
impl std::fmt::Debug for BannedPasswords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BannedPasswords(top_1000000)")
    }
}
impl BannedPasswords {
    pub fn embedded() -> Result<Self, PasswordError> {
        let metadata: serde_json::Value =
            serde_json::from_str(include_str!("../data/passwords-provenance.json"))
                .map_err(|_| PasswordError::InvalidConfiguration)?;
        if metadata["distinct_nfkc_keys"] != 1_000_000
            || metadata["no_false_negatives_verified"] != 1_000_000
            || metadata["format_version"] != 1
        {
            return Err(PasswordError::InvalidConfiguration);
        }
        let hash = metadata["filter_sha256"]
            .as_str()
            .ok_or(PasswordError::InvalidConfiguration)?;
        let expected = decode_hash(hash)?;
        Self::from_bytes(include_bytes!("../data/passwords.bf16"), expected)
    }
    pub fn from_path(path: &Path, expected_sha256: [u8; 32]) -> Result<Self, PasswordError> {
        let metadata = std::fs::metadata(path).map_err(|_| PasswordError::InvalidConfiguration)?;
        if metadata.len() > 3_000_000 {
            return Err(PasswordError::InvalidConfiguration);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|_| PasswordError::InvalidConfiguration)?
            .take(3_000_001)
            .read_to_end(&mut bytes)
            .map_err(|_| PasswordError::InvalidConfiguration)?;
        Self::from_bytes(&bytes, expected_sha256)
    }
    pub fn from_bytes(bytes: &[u8], expected_sha256: [u8; 32]) -> Result<Self, PasswordError> {
        if bytes.len() < 12
            || bytes.len() > 3_000_000
            || bytes.get(..8) != Some(b"MLKBF16\x01")
            || <[u8; 32]>::from(Sha256::digest(bytes)) != expected_sha256
        {
            return Err(PasswordError::InvalidConfiguration);
        }
        let len = u32::from_le_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| PasswordError::InvalidConfiguration)?,
        ) as usize;
        let header = bytes
            .get(
                12..12usize
                    .checked_add(len)
                    .ok_or(PasswordError::InvalidConfiguration)?,
            )
            .ok_or(PasswordError::InvalidConfiguration)?;
        let mut filter: BinaryFuse16 =
            serde_json::from_slice(header).map_err(|_| PasswordError::InvalidConfiguration)?;
        let raw = &bytes[12 + len..];
        let descriptor = &filter.descriptor;
        if !raw.len().is_multiple_of(2)
            || raw.len() < 2_000_000
            || !descriptor.segment_length.is_power_of_two()
            || descriptor.segment_count_length < descriptor.segment_length
            || descriptor.segment_length_mask != descriptor.segment_length - 1
            || !descriptor
                .segment_count_length
                .is_multiple_of(descriptor.segment_length)
            || (u64::from(descriptor.segment_count_length)
                + 2 * u64::from(descriptor.segment_length))
                * 2
                != raw.len() as u64
        {
            return Err(PasswordError::InvalidConfiguration);
        }
        filter.fingerprints = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(Self(Arc::new(filter)))
    }
    pub fn contains_normalized(&self, password: &str) -> bool {
        let key = u64::from_le_bytes(
            Sha256::digest(password.as_bytes())[..8]
                .try_into()
                .expect("eight bytes"),
        );
        self.0.contains(&key)
    }
}
fn decode_hash(value: &str) -> Result<[u8; 32], PasswordError> {
    if value.len() != 64 {
        return Err(PasswordError::InvalidConfiguration);
    }
    let mut out = [0; 32];
    for (index, part) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let text = std::str::from_utf8(part).map_err(|_| PasswordError::InvalidConfiguration)?;
        out[index] =
            u8::from_str_radix(text, 16).map_err(|_| PasswordError::InvalidConfiguration)?
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_is_real_and_corruption_fails_closed() {
        let filter = BannedPasswords::embedded().expect("production filter");
        assert!(filter.contains_normalized("password"));
        let bytes = include_bytes!("../data/passwords.bf16");
        let mut corrupted = bytes.to_vec();
        corrupted[20] ^= 1;
        let checksum = Sha256::digest(bytes).into();
        assert!(BannedPasswords::from_bytes(&corrupted, checksum).is_err());
        assert!(BannedPasswords::from_bytes(&bytes[..bytes.len() - 2], checksum).is_err());
        let truncated = &bytes[..bytes.len() - 2];
        assert!(BannedPasswords::from_bytes(truncated, Sha256::digest(truncated).into()).is_err());
        let mut wrong_version = bytes.to_vec();
        wrong_version[7] = 2;
        assert!(
            BannedPasswords::from_bytes(&wrong_version, Sha256::digest(&wrong_version).into())
                .is_err()
        );
    }
}
