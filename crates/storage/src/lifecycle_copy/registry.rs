//! One `deletion_registry` row as the `registry/` prefix stores it (ADR-0007
//! п. 11): every column, because `registry reconcile` (4-07) restores the row
//! from this object alone. The columns are identifiers, a generation, a time
//! and the deleted property key's name; no names, addresses or other personal data.
use chrono::{DateTime, Utc};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    pub registry_seq: i64,
    pub id: Uuid,
    pub kind: String,
    pub organization_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub up_to_generation: Option<i64>,
    pub key_name: Option<String>,
    pub fenced_at: DateTime<Utc>,
}

impl RegistryEntry {
    /// `registry/{registry_seq}-{kind}-{id}.json`; `registry_seq` is never reused.
    pub fn key(&self) -> String {
        format!(
            "registry/{}-{}-{}.json",
            self.registry_seq, self.kind, self.id
        )
    }

    pub fn body(&self) -> Vec<u8> {
        let id = |value: Option<Uuid>| value.map(|id| id.to_string());
        serde_json::json!({
            "registry_seq": self.registry_seq,
            "id": self.id.to_string(),
            "kind": self.kind,
            "organization_id": id(self.organization_id),
            "project_id": id(self.project_id),
            "user_id": id(self.user_id),
            "up_to_generation": self.up_to_generation,
            "key_name": self.key_name,
            "fenced_at": self.fenced_at,
        })
        .to_string()
        .into_bytes()
    }
}
