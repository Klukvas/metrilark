//! Credential codecs. Channel checks deliberately precede format and CRC checks.
use secrecy::{ExposeSecretMut, SecretSlice};

const BASE32: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("invalid_format")]
    Format,
    #[error("invalid_padding")]
    Padding,
    #[error("invalid_crc")]
    Crc,
}
impl IdError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Format => "invalid_format",
            Self::Padding => "invalid_padding",
            Self::Crc => "invalid_crc",
        }
    }
}
pub fn normalize_public(raw: &str, kind: &str) -> Result<String, IdError> {
    if !raw.is_ascii() || !matches!(kind, "pk" | "dt") {
        return Err(IdError::Format);
    }
    let value = raw.to_ascii_lowercase();
    let payload = value
        .strip_prefix(&format!("mlk_prod_{kind}_"))
        .or_else(|| value.strip_prefix(&format!("mlk_stg_{kind}_")))
        .ok_or(IdError::Format)?;
    if payload.len() != 33 || !payload.bytes().all(|byte| BASE32.contains(&byte)) {
        return Err(IdError::Format);
    }
    let last = BASE32
        .iter()
        .position(|byte| *byte == payload.as_bytes()[25])
        .ok_or(IdError::Format)?;
    if last & 3 != 0 {
        return Err(IdError::Padding);
    }
    let (body, checksum) = payload.split_at(26);
    if encode_bits(&crc32(body.as_bytes()).to_be_bytes()) != checksum {
        return Err(IdError::Crc);
    }
    Ok(value)
}
pub fn encode_public(environment: &str, kind: &str, entropy: &[u8; 16]) -> Result<String, IdError> {
    if !matches!(environment, "prod" | "stg") || !matches!(kind, "pk" | "dt") {
        return Err(IdError::Format);
    }
    let body = encode_bits(entropy);
    Ok(format!(
        "mlk_{environment}_{kind}_{body}{}",
        encode_bits(&crc32(body.as_bytes()).to_be_bytes())
    ))
}
fn encode_bits(bytes: &[u8]) -> String {
    (0..(bytes.len() * 8).div_ceil(5))
        .map(|group| {
            let value = (0..5).fold(0usize, |value, bit| {
                let position = group * 5 + bit;
                (value << 1)
                    | if position < bytes.len() * 8 {
                        usize::from((bytes[position / 8] >> (7 - position % 8)) & 1)
                    } else {
                        0
                    }
            });
            char::from(BASE32[value])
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
fn base62_u32(value: u32) -> String {
    let (digits, _) = (0..6).fold((Vec::new(), value), |(mut digits, remainder), _| {
        digits.push(char::from(BASE62[(remainder % 62) as usize]));
        (digits, remainder / 62)
    });
    digits.into_iter().rev().collect()
}
pub struct BackendKey {
    pub bytes: SecretSlice<u8>,
    pub display_suffix: String,
}
impl std::fmt::Debug for BackendKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackendKey([redacted])")
    }
}
pub fn parse_backend(raw: &str) -> Result<BackendKey, IdError> {
    let payload = raw
        .strip_prefix("mlk_prod_sk_")
        .or_else(|| raw.strip_prefix("mlk_stg_sk_"))
        .ok_or(IdError::Format)?;
    if payload.len() != 49 || !payload.bytes().all(|byte| BASE62.contains(&byte)) {
        return Err(IdError::Format);
    }
    let (body, checksum) = payload.split_at(43);
    if base62_u32(crc32(body.as_bytes())) != checksum {
        return Err(IdError::Crc);
    }
    Ok(BackendKey {
        bytes: decode_backend_body(body)?,
        display_suffix: payload[45..].into(),
    })
}
fn decode_backend_body(body: &str) -> Result<SecretSlice<u8>, IdError> {
    let mut bytes: SecretSlice<u8> = vec![0u8; 32].into();
    for digit in body.bytes() {
        let mut carry = BASE62
            .iter()
            .position(|candidate| *candidate == digit)
            .ok_or(IdError::Format)? as u16;
        for byte in bytes.expose_secret_mut().iter_mut().rev() {
            let value = u16::from(*byte) * 62 + carry;
            *byte = value as u8;
            carry = value >> 8;
        }
        if carry != 0 {
            return Err(IdError::Format);
        }
    }
    Ok(bytes)
}
pub fn valid_backend(raw: &str) -> bool {
    parse_backend(raw).is_ok()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Pid,
    Header,
    Bearer,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelOutcome {
    Checked,
    WrongKeyType,
    Unauthorized,
}
impl ChannelOutcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::Checked => "checked",
            Self::WrongKeyType => "wrong_key_type",
            Self::Unauthorized => "unauthorized",
        }
    }
    pub fn http_status(self) -> Option<u16> {
        match self {
            Self::Checked => None,
            Self::WrongKeyType => Some(403),
            Self::Unauthorized => Some(401),
        }
    }
}
/// Prefix-only channel decision. A Checked bearer still requires valid_backend.
pub fn check_channel(channel: Channel, raw: &str) -> ChannelOutcome {
    let pk = raw.starts_with("mlk_prod_pk_") || raw.starts_with("mlk_stg_pk_");
    let sk = raw.starts_with("mlk_prod_sk_") || raw.starts_with("mlk_stg_sk_");
    match channel {
        Channel::Bearer if pk => ChannelOutcome::WrongKeyType,
        Channel::Bearer if sk => ChannelOutcome::Checked,
        Channel::Bearer => ChannelOutcome::Unauthorized,
        _ if sk => ChannelOutcome::WrongKeyType,
        _ if normalize_public(raw, "pk").is_ok() => ChannelOutcome::Checked,
        _ => ChannelOutcome::Unauthorized,
    }
}
pub fn parse_typeid(value: &str, prefix: &str) -> Result<uuid::Uuid, IdError> {
    let body = value
        .strip_prefix(&format!("{prefix}_"))
        .ok_or(IdError::Format)?;
    if prefix.is_empty()
        || !prefix.bytes().all(|byte| byte.is_ascii_lowercase())
        || body.len() != 26
    {
        return Err(IdError::Format);
    }
    let values: Result<Vec<_>, _> = body
        .bytes()
        .map(|byte| {
            BASE32
                .iter()
                .position(|candidate| *candidate == byte)
                .ok_or(IdError::Format)
        })
        .collect();
    let values = values?;
    if values[0] > 7 {
        return Err(IdError::Padding);
    }
    Ok(uuid::Uuid::from_u128(
        values
            .into_iter()
            .fold(0u128, |acc, value| (acc << 5) | value as u128),
    ))
}
