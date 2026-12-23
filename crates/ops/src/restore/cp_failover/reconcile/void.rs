//! `registry_void/` (ADR-0008 п. 7): a forged registry entry cannot be
//! deleted (Compliance-lock, first version), so a record signed with the
//! operator's offline Ed25519 key voids it. Reconcile trusts only the public
//! key compiled in here; the node key cannot sign.
//!
//! Object `registry_void/{registry_seq}.json`, body
//! `{"registry_seq": N, "id": "<entry uuid>", "signature": "<base64>"}`, the
//! signature over [`message`]. Binding the entry id means a void of one
//! entry never covers another under the same number.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use metrilark_storage::lifecycle_copy::FirstObject;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use uuid::Uuid;

/// The public half of the offline signing key. This one was generated for
/// development and its private half destroyed: until the owner puts the
/// production key here (blocker before production, 4-07 «Секреты»), no void
/// verifies and every hold stays — the failure keeps data.
pub const REGISTRY_VOID_PUBLIC_KEY: [u8; 32] = [
    0x86, 0x44, 0x87, 0x42, 0xc5, 0x00, 0x5e, 0xdb, 0xbc, 0x6a, 0x92, 0xbf, 0xf1, 0x95, 0x35, 0x33,
    0x57, 0x9f, 0xc4, 0x4f, 0x60, 0x13, 0xe8, 0x28, 0x2e, 0x96, 0x3e, 0x6b, 0x6b, 0x82, 0x9b, 0xa2,
];

/// The key voids are checked with; tests pass their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoidKey([u8; 32]);

impl VoidKey {
    pub const fn new(public_key: [u8; 32]) -> Self {
        Self(public_key)
    }

    /// The compiled-in key of [`REGISTRY_VOID_PUBLIC_KEY`].
    pub const fn compiled() -> Self {
        Self(REGISTRY_VOID_PUBLIC_KEY)
    }
}

/// A void whose signature verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoidRecord {
    pub registry_seq: i64,
    pub id: Uuid,
}

/// The signed bytes: a fixed domain, the number and the entry id.
pub fn message(registry_seq: i64, id: Uuid) -> String {
    format!("metrilark-registry-void-v1:{registry_seq}:{id}")
}

/// The key a void of this number lives under.
pub fn void_key(registry_seq: i64) -> String {
    format!("registry_void/{registry_seq}.json")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VoidBody {
    registry_seq: i64,
    id: Uuid,
    signature: String,
}

/// The void, if its key, body and signature all agree.
pub fn verified_void(object: &FirstObject, key: &VoidKey) -> Option<VoidRecord> {
    let body: VoidBody = serde_json::from_slice(&object.body).ok()?;
    if body.registry_seq < 1 || object.key != void_key(body.registry_seq) {
        return None;
    }
    let signature = STANDARD.decode(body.signature.as_bytes()).ok()?;
    UnparsedPublicKey::new(&ED25519, key.0)
        .verify(message(body.registry_seq, body.id).as_bytes(), &signature)
        .ok()?;
    Some(VoidRecord {
        registry_seq: body.registry_seq,
        id: body.id,
    })
}
