//! ADR0005 §2. The caller supplies the selected salt; nothing is cached.
use crate::{Rejection, SourceClass};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, ExposeSecretMut, SecretSlice};
use sha2::Sha256;
use std::net::IpAddr;
use uuid::Uuid;

pub fn truncate_utf8(raw: &str, limit: usize) -> &str {
    let boundary = (0..=raw.len().min(limit))
        .rev()
        .find(|index| raw.is_char_boundary(*index))
        .unwrap_or(0);
    &raw[..boundary]
}
pub fn normalized_ua(raw: Option<&str>) -> &str {
    truncate_utf8(raw.unwrap_or("").trim_matches([' ', '\t']), 512)
}
fn lp(bytes: &[u8]) -> Vec<u8> {
    [(bytes.len() as u32).to_be_bytes().as_slice(), bytes].concat()
}
pub fn visitor_id(
    salt: &SecretSlice<u8>,
    project: Uuid,
    environment: Uuid,
    ip: Option<IpAddr>,
    ua: Option<&str>,
    source: SourceClass,
) -> Result<Option<u64>, Rejection> {
    if source == SourceClass::TrustedServer {
        return Ok(None);
    }
    let Some(ip) = ip else {
        return Ok(None);
    };
    let ip_bytes = match ip {
        IpAddr::V4(ip) => ip.octets().to_vec(),
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map_or_else(|| ip.octets()[..8].to_vec(), |ip| ip.octets().to_vec()),
    };
    let project_key = project_key(salt, project, environment)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(project_key.expose_secret())
        .map_err(|_| Rejection::invalid())?;
    mac.update(&[lp(&ip_bytes), lp(normalized_ua(ua).as_bytes())].concat());
    let digest = mac.finalize().into_bytes();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    Ok(Some(u64::from_be_bytes(first)))
}

fn project_key(
    salt: &SecretSlice<u8>,
    project: Uuid,
    environment: Uuid,
) -> Result<secrecy::SecretBox<[u8; 32]>, Rejection> {
    if salt.expose_secret().len() != 32 {
        return Err(Rejection::invalid());
    }
    let info = [
        b"mlk.visitor.v1".as_slice(),
        &lp(project.as_bytes()),
        &lp(environment.as_bytes()),
    ]
    .concat();
    let mut key = secrecy::SecretBox::new(Box::new([0u8; 32]));
    Hkdf::<Sha256>::new(Some(&[]), salt.expose_secret())
        .expand(&info, key.expose_secret_mut())
        .map_err(|_| Rejection::invalid())?;
    Ok(key)
}
