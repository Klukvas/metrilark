//! Immutable create-once receipts of the native actor (v1). The binding —
//! operation, phase, node, manifest digest and fence — decides whether a
//! repeated call may return the existing receipt; any other binding is a
//! conflict. Authenticity comes from the actor's UID and the 0700 directory,
//! not from a hash; the hash only ties the receipt to the phase record.
use super::argv::ActorPhase;
use super::config::NodeSlot;
use super::files::{self, FileError, Observation};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const RECEIPT_VERSION: i64 = 1;
/// Upper bound of a stored receipt, also of one sent over the actor socket.
pub const MAX_RECEIPT_BYTES: usize = 1 << 20;

/// Name-based UUID (version 8 layout) of a fixed domain and parts.
pub fn derived_uuid(domain: &str, parts: &[&str]) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    for part in parts {
        hasher.update(b"|");
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// What a repeated call must match to get the existing receipt back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub operation_id: Uuid,
    pub phase: ActorPhase,
    pub node_slot: NodeSlot,
    pub manifest_sha256: String,
    pub fence_lsn: Option<String>,
}

impl Binding {
    pub fn file_name(&self) -> String {
        format!(
            "{}.{}.{}.json",
            self.operation_id,
            self.phase.as_str(),
            self.node_slot.as_str()
        )
    }

    pub fn receipt_id(&self) -> Uuid {
        derived_uuid(
            "metrilark-journal-readback-receipt-v1",
            &[
                &self.operation_id.to_string(),
                self.phase.as_str(),
                self.node_slot.as_str(),
            ],
        )
    }

    fn of(value: &Value) -> Option<Self> {
        Some(Self {
            operation_id: Uuid::parse_str(value.get("operation_id")?.as_str()?).ok()?,
            phase: ActorPhase::parse(value.get("phase")?.as_str()?)?,
            node_slot: NodeSlot::parse(value.get("node_slot")?.as_str()?)?,
            manifest_sha256: value.get("manifest_sha256")?.as_str()?.to_owned(),
            fence_lsn: match value.get("fence_lsn")? {
                Value::Null => None,
                Value::String(lsn) => Some(lsn.clone()),
                _ => return None,
            },
        })
    }
}

/// One observed inventory path in the receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub item_no: i64,
    pub path: String,
    pub observation: Observation,
}

/// Everything a receipt states besides its binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub node_incarnation: Uuid,
    pub system_identifier: String,
    pub pgdata: String,
    pub database_oid: u32,
    pub inventory_count: i64,
    pub replay_lsn: Option<String>,
    pub observations: Vec<Observed>,
    pub extra_paths: Vec<String>,
    pub checkpoint: Option<(i64, i64, String)>,
    pub passed: bool,
    pub code: &'static str,
    pub observed_at_us: i64,
    pub timings: String,
}

pub fn render(binding: &Binding, body: &Body) -> Vec<u8> {
    let observations: Vec<Value> = body
        .observations
        .iter()
        .map(|observed| {
            let (state, size, blocks) = match observed.observation {
                Observation::Absent => ("absent", Value::Null, Value::Null),
                Observation::NotRegular => ("not_regular", Value::Null, Value::Null),
                Observation::File { size, blocks, .. } => ("file", json!(size), json!(blocks)),
            };
            json!({"item_no": observed.item_no, "path": observed.path, "state": state, "st_size": size, "st_blocks": blocks})
        })
        .collect();
    let checkpoint = body.checkpoint.as_ref().map_or(Value::Null, |(timed, requested, timeout)| {
        json!({"num_timed": timed, "num_requested": requested, "checkpoint_timeout": timeout})
    });
    let value = json!({
        "version": RECEIPT_VERSION,
        "receipt_id": binding.receipt_id().to_string(),
        "operation_id": binding.operation_id.to_string(),
        "phase": binding.phase.as_str(),
        "node_slot": binding.node_slot.as_str(),
        "node_incarnation": body.node_incarnation.to_string(),
        "system_identifier": body.system_identifier,
        "pgdata": body.pgdata,
        "database_oid": body.database_oid,
        "manifest_sha256": binding.manifest_sha256,
        "inventory_count": body.inventory_count,
        "fence_lsn": binding.fence_lsn,
        "replay_lsn": body.replay_lsn,
        "observations": observations,
        "extra_paths": body.extra_paths,
        "checkpoint": checkpoint,
        "verdict": if body.passed { "pass" } else { "fail" },
        "code": body.code,
        "observed_at_us": body.observed_at_us,
        "actor_version": env!("CARGO_PKG_VERSION"),
        "timings": body.timings,
    });
    serde_json::to_vec(&value).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("receipt_conflict")]
    Conflict,
    #[error("no_space")]
    NoSpace,
    #[error("{0}")]
    Io(&'static str),
}

/// Create-once store; an existing receipt with the same binding is returned
/// unchanged (no new observation), any other content is a conflict.
pub fn store_once(
    directory: &impl rustix::fd::AsFd,
    binding: &Binding,
    bytes: &[u8],
) -> Result<Vec<u8>, StoreError> {
    let name = binding.file_name();
    match files::create_once(directory, &name, bytes) {
        Ok(()) => Ok(bytes.to_vec()),
        Err(FileError { code: "exists", .. }) => {
            let existing = files::read_child(directory, &name, MAX_RECEIPT_BYTES)
                .map_err(|error| StoreError::Io(error.code))?;
            let value: Value =
                serde_json::from_slice(&existing).map_err(|_| StoreError::Conflict)?;
            if Binding::of(&value).as_ref() == Some(binding) {
                Ok(existing)
            } else {
                Err(StoreError::Conflict)
            }
        }
        Err(error) if error.is_no_space() => Err(StoreError::NoSpace),
        Err(error) => Err(StoreError::Io(error.code)),
    }
}

/// The receipt as the maintenance path reads it from the actor's stdout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub binding: Binding,
    pub receipt_id: Uuid,
    pub receipt_sha256: [u8; 32],
    pub node_incarnation: Uuid,
    pub system_identifier: String,
    pub replay_lsn: Option<String>,
    pub passed: bool,
    pub code: String,
    pub value: Value,
}

/// Parses stdout and checks it is a v1 receipt for exactly `expected`
/// (except the node slot, which a standby reports itself).
pub fn verify(
    bytes: &[u8],
    operation_id: Uuid,
    phase: ActorPhase,
    manifest_sha256: &str,
) -> Result<Receipt, &'static str> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "receipt_json")?;
    if value.get("version").and_then(Value::as_i64) != Some(RECEIPT_VERSION) {
        return Err("receipt_version");
    }
    let binding = Binding::of(&value).ok_or("receipt_binding")?;
    if binding.operation_id != operation_id
        || binding.phase != phase
        || binding.manifest_sha256 != manifest_sha256
    {
        return Err("receipt_binding");
    }
    let receipt_id = Uuid::parse_str(
        value
            .get("receipt_id")
            .and_then(Value::as_str)
            .ok_or("receipt_id")?,
    )
    .map_err(|_| "receipt_id")?;
    if receipt_id != binding.receipt_id() {
        return Err("receipt_id");
    }
    let text = |key: &'static str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or("receipt_field")
    };
    let verdict = text("verdict")?;
    if verdict != "pass" && verdict != "fail" {
        return Err("receipt_verdict");
    }
    let mut sha = [0u8; 32];
    sha.copy_from_slice(&Sha256::digest(bytes));
    Ok(Receipt {
        node_incarnation: Uuid::parse_str(&text("node_incarnation")?)
            .map_err(|_| "receipt_field")?,
        system_identifier: text("system_identifier")?,
        replay_lsn: match value.get("replay_lsn") {
            Some(Value::String(lsn)) => Some(lsn.clone()),
            Some(Value::Null) | None => None,
            Some(_) => return Err("receipt_field"),
        },
        passed: verdict == "pass",
        code: text("code")?,
        receipt_id,
        receipt_sha256: sha,
        binding,
        value,
    })
}

#[cfg(test)]
mod tests;
