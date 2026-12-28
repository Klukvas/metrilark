//! RFC8785 canonicalization and domain-separated keyed tags, without key storage.
use crate::{Rejection, SourceClass, privacy::StageOne, validation::Event};
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, SecretSlice};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

pub fn canonical_jcs(value: &Value) -> Result<Vec<u8>, Rejection> {
    serde_json_canonicalizer::to_vec(value).map_err(|_| Rejection::invalid())
}
pub fn fingerprint_object(
    event: &Event,
    stage_one: &StageOne,
    environment: Uuid,
    source: SourceClass,
) -> Result<Value, Rejection> {
    let mut object = json!({ "fp_v": 1, "env": environment.to_string(), "src": source.as_str(), "schema_version": event.schema_version,
        "name": event.name, "occurred_at_ms": crate::time::parse_occurred_at(&event.occurred_at)?.timestamp_millis(),
        "url": stage_one.url, "referrer_host": stage_one.referrer_host, "properties": stage_one.properties, "business_key": stage_one.business_key });
    // Only a signal has these keys, so the tag of every other event is the
    // one computed before they existed and `fp_v` stays 1 (ADR-0011).
    if let Some(engagement) = event.engagement() {
        object["pageview_id"] = engagement.pageview_id.into();
        object["engaged_ms"] = engagement.engaged_ms.into();
    }
    Ok(object)
}
pub fn business_object(environment: Uuid, name: &str, business_key: &str) -> Value {
    json!({ "bk_v": 1, "env": environment.to_string(), "name": name, "business_key": business_key })
}
pub fn tag(key: &SecretSlice<u8>, object: &Value) -> Result<[u8; 16], Rejection> {
    if key.expose_secret().len() != 32 {
        return Err(Rejection::invalid());
    }
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.expose_secret()).map_err(|_| Rejection::invalid())?;
    mac.update(&canonical_jcs(object)?);
    let digest = mac.finalize().into_bytes();
    let mut result = [0; 16];
    result.copy_from_slice(&digest[..16]);
    Ok(result)
}
#[derive(Clone)]
pub struct Key {
    pub kid: u8,
    pub bytes: SecretSlice<u8>,
}
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Debug)]
pub struct Keyring {
    current: u8,
    live: Vec<Key>,
}
impl Keyring {
    pub fn new(current: u8, live: Vec<Key>) -> Result<Self, Rejection> {
        let unique: std::collections::BTreeSet<_> = live.iter().map(|key| key.kid).collect();
        if unique.len() != live.len()
            || !unique.contains(&current)
            || live.iter().any(|key| key.bytes.expose_secret().len() != 32)
        {
            return Err(Rejection::invalid());
        }
        Ok(Self { current, live })
    }
    /// One current 32-byte key at kid 1.
    pub fn from_current(bytes: Vec<u8>) -> Result<Self, Rejection> {
        Self::from_ring(1, vec![(1, bytes)])
    }
    /// Current kid plus every still-live 32-byte key. The current kid must be in the ring.
    pub fn from_ring(current: u8, live: Vec<(u8, Vec<u8>)>) -> Result<Self, Rejection> {
        Self::new(
            current,
            live.into_iter()
                .map(|(kid, bytes)| Key {
                    kid,
                    bytes: bytes.into(),
                })
                .collect(),
        )
    }
    pub fn current_kid(&self) -> u8 {
        self.current
    }
    pub fn tag_for(&self, kid: u8, object: &Value) -> Result<[u8; 16], Rejection> {
        tag(
            &self
                .live
                .iter()
                .find(|key| key.kid == kid)
                .ok_or_else(Rejection::invalid)?
                .bytes,
            object,
        )
    }
    pub fn current_tag(&self, object: &Value) -> Result<(u8, [u8; 16]), Rejection> {
        Ok((self.current, self.tag_for(self.current, object)?))
    }
    pub fn business_candidates(&self, object: &Value) -> Result<Vec<(u8, [u8; 16])>, Rejection> {
        self.live
            .iter()
            .map(|key| Ok((key.kid, tag(&key.bytes, object)?)))
            .collect()
    }
}
