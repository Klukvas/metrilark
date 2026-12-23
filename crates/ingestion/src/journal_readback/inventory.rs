//! The saved readback inventory as `journal.readback_export` returns it, the
//! canonical manifest digest (same text as `journal.readback_capture`) and the
//! computed relation paths. Paths are never taken from a caller: only
//! `base/<database oid>/<relfilenode>[_fork][.segment]` of the default tablespace.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use uuid::Uuid;

/// Relation kinds of one leaf: heap, every index, TOAST and every TOAST index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelationKind {
    Heap,
    Index,
    Toast,
    ToastIndex,
}

impl RelationKind {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "heap" => Some(Self::Heap),
            "index" => Some(Self::Index),
            "toast" => Some(Self::Toast),
            "toast_index" => Some(Self::ToastIndex),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Heap => "heap",
            Self::Index => "index",
            Self::Toast => "toast",
            Self::ToastIndex => "toast_index",
        }
    }

    /// Indexes always hold a btree metapage; heap and TOAST may be empty.
    pub const fn is_index(self) -> bool {
        matches!(self, Self::Index | Self::ToastIndex)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fork {
    Main,
    Fsm,
    Vm,
    Init,
}

impl Fork {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "main" => Some(Self::Main),
            "fsm" => Some(Self::Fsm),
            "vm" => Some(Self::Vm),
            "init" => Some(Self::Init),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Fsm => "fsm",
            Self::Vm => "vm",
            Self::Init => "init",
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Main => "",
            Self::Fsm => "_fsm",
            Self::Vm => "_vm",
            Self::Init => "_init",
        }
    }
}

/// One inventory row (OIDs as non-negative 32-bit values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub item_no: i64,
    pub leaf_oid: u32,
    pub relation_oid: u32,
    pub kind: RelationKind,
    pub tablespace_oid: u32,
    pub relfilenode: u32,
    pub fork: Fork,
    pub segment: i64,
    pub size_bytes: i64,
    pub allocated_bytes: i64,
}

impl Item {
    /// File name inside `base/<database oid>/`.
    pub fn file_name(&self) -> String {
        let mut name = format!("{}{}", self.relfilenode, self.fork.suffix());
        if self.segment > 0 {
            let _ = write!(name, ".{}", self.segment);
        }
        name
    }

    pub fn relative_path(&self, database_oid: u32) -> String {
        format!("base/{database_oid}/{}", self.file_name())
    }

    /// Main fork segment 0: the only path a primary may keep as a zero tombstone.
    pub fn is_main_segment_zero(&self) -> bool {
        self.fork == Fork::Main && self.segment == 0
    }
}

/// One append-only phase record of the operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseRecord {
    pub phase: String,
    pub node_slot: String,
    pub result: String,
    pub receipt_sha256: Option<String>,
    pub fence_lsn: Option<String>,
    pub replay_lsn: Option<String>,
    pub at_us: i64,
}

/// Trusted dataset facts (S2 bootstrap receipt) and the active node of meta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bootstrap {
    pub dataset_id: Uuid,
    pub bootstrap_at_us: i64,
    pub system_identifier: String,
    pub active_slot: String,
    pub incarnation: Uuid,
}

/// The immutable manifest header plus the facts the actor binds to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub bootstrap: Bootstrap,
    pub operation_id: Uuid,
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub event_key_leaf_oid: u32,
    pub business_key_leaf_oid: u32,
    pub inventory_count: i64,
    pub manifest_sha256: String,
    pub captured_at_us: i64,
    pub event_key_deadline_us: i64,
    pub business_key_deadline_us: i64,
    pub database_oid: u32,
    pub database_tablespace: String,
    pub segment_size: i64,
    pub block_size: i64,
    pub fence_lsn: Option<String>,
    pub phases: Vec<PhaseRecord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HeaderError(pub &'static str);

fn text(value: &Value, key: &'static str) -> Result<String, HeaderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(HeaderError(key))
}

fn optional_text(value: &Value, key: &'static str) -> Result<Option<String>, HeaderError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(HeaderError(key)),
    }
}

fn integer(value: &Value, key: &'static str) -> Result<i64, HeaderError> {
    value
        .get(key)
        .and_then(Value::as_i64)
        .ok_or(HeaderError(key))
}

fn oid(value: &Value, key: &'static str) -> Result<u32, HeaderError> {
    u32::try_from(integer(value, key)?).map_err(|_| HeaderError(key))
}

fn uuid(value: &Value, key: &'static str) -> Result<Uuid, HeaderError> {
    Uuid::parse_str(&text(value, key)?).map_err(|_| HeaderError(key))
}

impl Bootstrap {
    pub fn from_header(header: &str) -> Result<Self, HeaderError> {
        let value: Value = serde_json::from_str(header).map_err(|_| HeaderError("header"))?;
        Self::from_value(&value)
    }

    fn from_value(value: &Value) -> Result<Self, HeaderError> {
        let system_identifier = text(value, "system_identifier")?;
        if system_identifier.is_empty() || !system_identifier.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HeaderError("system_identifier"));
        }
        Ok(Self {
            dataset_id: uuid(value, "dataset_id")?,
            bootstrap_at_us: integer(value, "bootstrap_at_us")?,
            system_identifier,
            active_slot: text(value, "active_slot")?,
            incarnation: uuid(value, "incarnation")?,
        })
    }
}

impl Manifest {
    pub fn from_header(header: &str) -> Result<Self, HeaderError> {
        let value: Value = serde_json::from_str(header).map_err(|_| HeaderError("header"))?;
        let phases = value
            .get("phases")
            .and_then(Value::as_array)
            .ok_or(HeaderError("phases"))?
            .iter()
            .map(|phase| {
                Ok(PhaseRecord {
                    phase: text(phase, "phase")?,
                    node_slot: text(phase, "node_slot")?,
                    result: text(phase, "result")?,
                    receipt_sha256: optional_text(phase, "receipt_sha256")?,
                    fence_lsn: optional_text(phase, "fence_lsn")?,
                    replay_lsn: optional_text(phase, "replay_lsn")?,
                    at_us: integer(phase, "at_us")?,
                })
            })
            .collect::<Result<Vec<_>, HeaderError>>()?;
        Ok(Self {
            bootstrap: Bootstrap::from_value(&value)?,
            operation_id: uuid(&value, "operation_id")?,
            dataset_id: uuid(&value, "manifest_dataset_id")?,
            activation_id: uuid(&value, "activation_id")?,
            event_key_leaf_oid: oid(&value, "event_key_leaf_oid")?,
            business_key_leaf_oid: oid(&value, "business_key_leaf_oid")?,
            inventory_count: integer(&value, "inventory_count")?,
            manifest_sha256: text(&value, "manifest_sha256")?,
            captured_at_us: integer(&value, "captured_at_us")?,
            event_key_deadline_us: integer(&value, "event_key_deadline_us")?,
            business_key_deadline_us: integer(&value, "business_key_deadline_us")?,
            database_oid: oid(&value, "database_oid")?,
            database_tablespace: text(&value, "database_tablespace")?,
            segment_size: integer(&value, "segment_size")?,
            block_size: integer(&value, "block_size")?,
            fence_lsn: optional_text(&value, "fence_lsn")?,
            phases,
        })
    }

    pub fn has_phase(&self, phase: &str, result: &str) -> bool {
        self.phases
            .iter()
            .any(|record| record.phase == phase && record.result == result)
    }

    pub fn has_incident(&self) -> bool {
        self.phases.iter().any(|record| record.phase == "incident")
    }
}

/// The canonical digest text of `journal.readback_capture` (v1): a header
/// line, then one `item|leaf|relation|kind|tablespace|filenode|fork|segment|size|allocated`
/// line per item in `item_no` order.
pub fn digest_text(manifest: &Manifest, items: &[Item]) -> String {
    let mut text = format!(
        "v1|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        manifest.operation_id,
        manifest.dataset_id,
        manifest.activation_id,
        manifest.event_key_leaf_oid,
        manifest.business_key_leaf_oid,
        items.len(),
        manifest.captured_at_us,
        manifest.event_key_deadline_us,
        manifest.business_key_deadline_us,
    );
    for item in items {
        let _ = write!(
            text,
            "\n{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            item.item_no,
            item.leaf_oid,
            item.relation_oid,
            item.kind.as_str(),
            item.tablespace_oid,
            item.relfilenode,
            item.fork.as_str(),
            item.segment,
            item.size_bytes,
            item.allocated_bytes,
        );
    }
    text
}

pub fn digest_hex(manifest: &Manifest, items: &[Item]) -> String {
    hex(&Sha256::digest(digest_text(manifest, items).as_bytes()))
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Structural checks of a complete inventory, independent of the SQL capture:
/// ordered unique item numbers, the default tablespace, both leaves with heap,
/// index, TOAST and TOAST index, main segment 0 of every relation, and the
/// digest/count of the manifest.
pub fn verify(manifest: &Manifest, items: &[Item]) -> Result<(), &'static str> {
    if items.is_empty() || i64::try_from(items.len()).ok() != Some(manifest.inventory_count) {
        return Err("inventory_count");
    }
    if items
        .iter()
        .enumerate()
        .any(|(index, item)| i64::try_from(index + 1).ok() != Some(item.item_no))
    {
        return Err("inventory_order");
    }
    if manifest.database_tablespace != "pg_default"
        || items.iter().any(|item| item.tablespace_oid != 0)
    {
        return Err("foreign_tablespace");
    }
    for leaf in [manifest.event_key_leaf_oid, manifest.business_key_leaf_oid] {
        for kind in [
            RelationKind::Heap,
            RelationKind::Index,
            RelationKind::Toast,
            RelationKind::ToastIndex,
        ] {
            if !items
                .iter()
                .any(|item| item.leaf_oid == leaf && item.kind == kind)
            {
                return Err("inventory_incomplete");
            }
        }
    }
    let relations: std::collections::BTreeSet<u32> =
        items.iter().map(|item| item.relation_oid).collect();
    if relations.iter().any(|relation| {
        !items
            .iter()
            .any(|item| item.relation_oid == *relation && item.is_main_segment_zero())
    }) {
        return Err("main_segment_missing");
    }
    if digest_hex(manifest, items) != manifest.manifest_sha256 {
        return Err("manifest_digest");
    }
    Ok(())
}

/// Main-fork rule (S5 council В-2), the one place for observed sizes:
/// per leaf the main forks hold > 0 bytes; every index/TOAST index main
/// segment 0 holds at least one block; a heap/TOAST main of 0 bytes needs
/// zero allocated blocks too. `observed(item)` is `(st_size, st_blocks)`.
pub fn main_fork_rule(
    manifest: &Manifest,
    items: &[Item],
    observed: impl Fn(&Item) -> Option<(u64, u64)>,
) -> Result<(), &'static str> {
    let block = u64::try_from(manifest.block_size).map_err(|_| "block_size")?;
    for leaf in [manifest.event_key_leaf_oid, manifest.business_key_leaf_oid] {
        let mut total = 0u64;
        for item in items
            .iter()
            .filter(|item| item.leaf_oid == leaf && item.fork == Fork::Main)
        {
            let (size, blocks) = observed(item).ok_or("main_missing")?;
            total = total.saturating_add(size);
            if item.segment == 0 && item.kind.is_index() && size < block {
                return Err("index_main_below_block");
            }
            if item.segment == 0 && size == 0 && blocks != 0 {
                return Err("empty_main_with_blocks");
            }
        }
        if total == 0 {
            return Err("leaf_main_empty");
        }
    }
    Ok(())
}

/// Every name of an inventory relation in `base/<db>/`:
/// `<rfn>`, `<rfn>.N`, `<rfn>_fsm[.N]`, `<rfn>_vm[.N]`, `<rfn>_init[.N]`.
pub fn belongs_to(name: &str, filenodes: &std::collections::BTreeSet<u32>) -> bool {
    let (stem, segment) = match name.split_once('.') {
        Some((stem, segment)) => (stem, Some(segment)),
        None => (name, None),
    };
    if segment.is_some_and(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let base = ["_fsm", "_vm", "_init"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix))
        .unwrap_or(stem);
    !base.is_empty()
        && base.bytes().all(|b| b.is_ascii_digit())
        && base
            .parse::<u32>()
            .is_ok_and(|rfn| filenodes.contains(&rfn))
}

#[cfg(test)]
mod tests;
