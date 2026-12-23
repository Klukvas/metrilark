//! What one verification saw, and the JSON `deletion_job.verification` keeps
//! (ADR-0007 п. 12): counters per store, the mutation ids, the moments. A
//! finding is written in the same shape with `found`, so the next finding of
//! the job pages instead of alerting.
use super::ch::{JobMutation, StaleParts, TableRows};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

/// Bumped when a field changes meaning.
pub const PROOF_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Proof {
    pub kind: &'static str,
    /// ClickHouse's clock at the check.
    pub checked_at: DateTime<Utc>,
    /// Start of the builder cycle that ran after the job entered verifying.
    pub builder_cycle_at: DateTime<Utc>,
    pub clickhouse_rows: TableRows,
    pub mutations: Vec<JobMutation>,
    pub parts: StaleParts,
    /// `None`: not part of this job (a key job has no journal purge).
    pub journal_rows: Option<i64>,
    pub export_objects: Option<usize>,
    pub export_keys: Option<usize>,
    pub export_key_filters: Option<usize>,
    pub control_plane_checked: Vec<&'static str>,
    pub control_plane_with_rows: Vec<&'static str>,
}

/// What the runner does with the proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Proven,
    /// Data of the job is left: the stores that hold it.
    Found(Vec<&'static str>),
    /// A mutation still runs or a pre-mutation part waits for removal.
    Pending,
}

impl Proof {
    pub fn outcome(&self) -> Outcome {
        let running = self.mutations.iter().any(|m| !m.done && !m.failed);
        let incomplete = match self.kind {
            "property_keys" => {
                self.export_keys.is_none()
                    || self.export_objects.is_none()
                    || self.export_key_filters.is_none()
            }
            "project" | "organization" => !self.control_plane_checked.contains(&"backend_key"),
            _ => true,
        };
        if incomplete || running || self.parts.inactive > 0 {
            return Outcome::Pending;
        }
        let found = self.found();
        if found.is_empty() {
            Outcome::Proven
        } else {
            Outcome::Found(found)
        }
    }

    fn found(&self) -> Vec<&'static str> {
        let checks = [
            (
                "clickhouse_rows",
                self.clickhouse_rows.values().any(|rows| *rows > 0),
            ),
            ("mutation_failed", self.mutations.iter().any(|m| m.failed)),
            ("detached_parts", self.parts.detached > 0),
            (
                "journal_rows",
                self.journal_rows.is_some_and(|rows| rows > 0),
            ),
            ("export_keys", self.export_keys.is_some_and(|n| n > 0)),
            ("export_objects", self.export_objects.is_some_and(|n| n > 0)),
            (
                "export_key_filters",
                self.export_key_filters.is_some_and(|n| n > 0),
            ),
            (
                "control_plane_rows",
                !self.control_plane_with_rows.is_empty(),
            ),
        ];
        checks
            .into_iter()
            .filter_map(|(name, hit)| hit.then_some(name))
            .collect()
    }

    /// The JSON of the proof; a finding adds the stores that hold data.
    pub fn to_json(&self, found: &[&'static str]) -> Value {
        let mutations: Vec<Value> = self
            .mutations
            .iter()
            .map(|m| json!({"table": m.table, "mutation_id": m.mutation_id}))
            .collect();
        let mut proof = json!({
            "version": PROOF_VERSION,
            "kind": self.kind,
            "checked_at": self.checked_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "builder_cycle_at": self.builder_cycle_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "clickhouse": {
                "rows": self.clickhouse_rows,
                "mutations": mutations,
                "inactive_parts": self.parts.inactive,
                "detached_parts": self.parts.detached,
            },
            "journal": self.journal_rows.map(|rows| json!({"rows": rows})),
            "exports": {
                "objects": self.export_objects,
                "keys": self.export_keys,
                "key_filters": self.export_key_filters,
            },
            "control_plane": {
                "checked": self.control_plane_checked,
                "with_rows": self.control_plane_with_rows,
            },
        });
        if !found.is_empty() {
            proof["found"] = json!(found);
        }
        proof
    }
}

/// Whether a stored verification is a finding.
pub fn is_finding(stored: &Value) -> bool {
    stored.get("found").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn proof() -> Proof {
        let at = DateTime::from_timestamp(1_797_400_000, 0).unwrap();
        Proof {
            kind: "project",
            checked_at: at,
            builder_cycle_at: at,
            clickhouse_rows: BTreeMap::from([("events_raw", 0), ("diag_purge", 0)]),
            mutations: vec![JobMutation {
                table: "visits".into(),
                mutation_id: "mutation_4.txt".into(),
                done: true,
                failed: false,
                version: Some(4),
                partition: None,
            }],
            parts: StaleParts::default(),
            journal_rows: Some(0),
            export_objects: Some(0),
            export_keys: None,
            export_key_filters: None,
            control_plane_checked: vec!["goal", "membership", "backend_key"],
            control_plane_with_rows: Vec::new(),
        }
    }

    #[test]
    fn verification_proof_json_shape() {
        let proven = proof();
        assert_eq!(proven.outcome(), Outcome::Proven);
        assert_eq!(
            proven.to_json(&[]),
            json!({
                "version": 3,
                "kind": "project",
                "checked_at": "2026-12-16T05:46:40.000Z",
                "builder_cycle_at": "2026-12-16T05:46:40.000Z",
                "clickhouse": {
                    "rows": {"diag_purge": 0, "events_raw": 0},
                    "mutations": [{"table": "visits", "mutation_id": "mutation_4.txt"}],
                    "inactive_parts": 0,
                    "detached_parts": 0,
                },
                "journal": {"rows": 0},
                "exports": {"objects": 0, "keys": null, "key_filters": null},
                "control_plane": {"checked": ["goal", "membership", "backend_key"], "with_rows": []},
            })
        );
        assert!(!is_finding(&proven.to_json(&[])));

        let mut zombie = proof();
        zombie.clickhouse_rows.insert("events_raw", 1);
        zombie.control_plane_with_rows = vec!["goal"];
        let found = vec!["clickhouse_rows", "control_plane_rows"];
        assert_eq!(zombie.outcome(), Outcome::Found(found.clone()));
        let stored = zombie.to_json(&found);
        assert_eq!(stored["found"], json!(found));
        assert!(is_finding(&stored));
    }

    #[test]
    fn entity_proof_requires_an_independent_backend_key_check() {
        for kind in ["project", "organization"] {
            let mut check = proof();
            check.kind = kind;
            check
                .control_plane_checked
                .retain(|name| *name != "backend_key");
            assert_eq!(check.outcome(), Outcome::Pending);
            check.control_plane_checked.push("backend_key");
            check.control_plane_with_rows.push("backend_key");
            assert_eq!(check.outcome(), Outcome::Found(vec!["control_plane_rows"]));
            check.control_plane_with_rows.clear();
            assert_eq!(check.outcome(), Outcome::Proven);
        }
    }

    #[test]
    fn key_verification_requires_all_three_export_checks() {
        let mut check = proof();
        check.kind = "property_keys";
        check.journal_rows = None;
        check.export_key_filters = Some(0);
        check.export_keys = Some(0);
        assert_eq!(check.outcome(), Outcome::Proven);
        check.export_keys = Some(1);
        assert_eq!(check.outcome(), Outcome::Found(vec!["export_keys"]));
        check.export_objects = Some(1);
        check.export_key_filters = Some(1);
        assert_eq!(
            check.outcome(),
            Outcome::Found(vec!["export_keys", "export_objects", "export_key_filters"])
        );
        assert_eq!(
            check.to_json(&[])["exports"],
            json!({"objects":1,"keys":1,"key_filters":1})
        );
        check.export_keys = None;
        assert_eq!(check.outcome(), Outcome::Pending);
    }

    #[test]
    fn running_mutation_or_old_part_waits() {
        let mut running = proof();
        running.mutations[0].done = false;
        running.clickhouse_rows.insert("events_raw", 3);
        assert_eq!(running.outcome(), Outcome::Pending);

        let mut failed = proof();
        failed.mutations[0].done = false;
        failed.mutations[0].failed = true;
        assert_eq!(failed.outcome(), Outcome::Found(vec!["mutation_failed"]));

        let mut old_part = proof();
        old_part.parts.inactive = 1;
        assert_eq!(old_part.outcome(), Outcome::Pending);

        let mut detached = proof();
        detached.parts.detached = 1;
        assert_eq!(detached.outcome(), Outcome::Found(vec!["detached_parts"]));
    }
}
