//! The manifest objects in the evidence bucket:
//! `manifests/{store}/{backup_id}.start.json` before a copy and
//! `.done.json` after it. Restore uses only copies with a `.done.json`.
use crate::restore::cp_restore::{LedgerCursorSnapshot, RegistryMaximums};
use crate::restore::journal::cursors::JournalSnapshot;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The stores a manifest describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Store {
    Pg,
    Ch,
    Ledger,
}

impl Store {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pg" => Some(Store::Pg),
            "ch" => Some(Store::Ch),
            "ledger" => Some(Store::Ledger),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Store::Pg => "pg",
            Store::Ch => "ch",
            Store::Ledger => "ledger",
        }
    }

    /// How long the copy can be restored (ADR-0008 п. 1, п. 4, п. 7): the
    /// oldest PostgreSQL full lives up to 22 days, a ClickHouse copy 8, the
    /// ledger archive 400.
    pub fn lifetime(self) -> Duration {
        match self {
            Store::Pg => Duration::days(22),
            Store::Ch => Duration::days(8),
            Store::Ledger => Duration::days(400),
        }
    }
}

pub fn start_key(store: Store, backup_id: &str) -> String {
    format!("manifests/{}/{backup_id}.start.json", store.as_str())
}

pub fn done_key(store: Store, backup_id: &str) -> String {
    format!("manifests/{}/{backup_id}.done.json", store.as_str())
}

/// `[a-z0-9-]`, 1..=128: the id is part of object keys and file names.
pub fn valid_backup_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What the wrapper knows before the copy starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartManifest {
    pub backup_id: String,
    pub store: Store,
    pub tool: String,
    pub tool_version: String,
    pub app_git_sha: String,
    pub started_at: DateTime<Utc>,
}

/// One object of the copy: the stored bytes (ciphertext) are hashed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectEntry {
    pub key: String,
    pub version_id: Option<String>,
    pub size: u64,
    pub sha256: String,
}

/// How a manifest writes a sha256: lowercase hex.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The positions at the time of the copy. Restore reads its cursors from
/// the restored data, not from here (ADR-0008 п. 10): these select and check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursors {
    pub journal: JournalSnapshot,
    pub ledger_cursor: Option<LedgerCursorSnapshot>,
    /// max `registry_seq` and `lifecycle_seq` (ADR-0008 п. 10).
    pub registry: RegistryMaximums,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneManifest {
    #[serde(flatten)]
    pub start: StartManifest,
    pub finished_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Store-specific fields from the wrapper, checked by [`check_details`].
    pub details: Value,
    pub cursors: Cursors,
    pub objects: Vec<ObjectEntry>,
    /// The visitor salt is never in a copy (ADR-0008 п. 5).
    pub salt_excluded: bool,
}

/// The fields PostgreSQL copies must carry (ADR-0008 п. 10).
const PG_DETAILS: [&str; 5] = [
    "label",
    "start_lsn",
    "stop_lsn",
    "timeline",
    "migration_version",
];

/// The fields ClickHouse copies must carry (ADR-0008 п. 10, 4-07 S8).
const CH_DETAILS: [&str; 6] = [
    "freeze_at",
    "clickhouse_migration_version",
    "schema_fingerprint",
    "ingest_checkpoint",
    "mapping_v",
    "metrics_v",
];

/// `pg` and `ch`: exactly their fields. `ledger`: an object, its fields are
/// the writer's (S9).
pub fn check_details(store: Store, details: &Value) -> bool {
    let Some(fields) = details.as_object() else {
        return false;
    };
    match store {
        Store::Pg => pg_details(fields),
        Store::Ch => ch_details(fields),
        Store::Ledger => true,
    }
}

fn ch_details(fields: &serde_json::Map<String, Value>) -> bool {
    let number = |key: &str| fields.get(key).and_then(Value::as_u64);
    let fingerprint = fields.get("schema_fingerprint").and_then(Value::as_str);
    let checkpoint = fields.get("ingest_checkpoint");
    fields.len() == CH_DETAILS.len()
        && fields
            .get("freeze_at")
            .and_then(Value::as_str)
            .is_some_and(|at| DateTime::parse_from_rfc3339(at).is_ok())
        && number("clickhouse_migration_version").is_some_and(|version| version > 0)
        && fingerprint
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        && checkpoint.is_some_and(|row| row.is_null() || row.get("activation_id").is_some())
        && number("mapping_v").is_some()
        && number("metrics_v").is_some()
}

fn pg_details(fields: &serde_json::Map<String, Value>) -> bool {
    let lsn = |key: &str| fields.get(key).and_then(Value::as_str).is_some_and(is_lsn);
    let positive = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
    };
    fields.len() == PG_DETAILS.len()
        && fields
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|label| !label.is_empty())
        && lsn("start_lsn")
        && lsn("stop_lsn")
        && positive("timeline")
        && positive("migration_version")
}

/// `X/X` with 1..=8 hex digits on each side, as PostgreSQL prints a pg_lsn.
fn is_lsn(value: &str) -> bool {
    let hex =
        |part: &str| (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_hexdigit());
    value
        .split_once('/')
        .is_some_and(|(high, low)| hex(high) && hex(low))
}

/// The ids of the store's copies restore may use: those with a `.done.json`.
/// A `.start.json` alone is a copy that never finished.
pub fn usable_backups(store: Store, keys: &[String]) -> Vec<String> {
    let prefix = format!("manifests/{}/", store.as_str());
    let mut ids: Vec<String> = keys
        .iter()
        .filter_map(|key| key.strip_prefix(&prefix)?.strip_suffix(".done.json"))
        .filter(|id| valid_backup_id(id))
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids
}
