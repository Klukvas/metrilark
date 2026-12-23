//! Exports in verifying (ADR-0007 п. 12, п. 9): the entity's prefix in the
//! `exports` bucket is empty, and after a key deletion no export request of
//! the project filters by the key any more.
use metrilark_storage::deletion_runner::verify::{KeyEvidence, ProjectExport};
use metrilark_storage::export_store::ExportObjectKey;
use metrilark_storage::export_store::{ExportObjects, ExportPrefix, ExportStoreError};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Objects left under the prefixes.
pub async fn objects(
    store: &dyn ExportObjects,
    prefixes: &[ExportPrefix],
) -> Result<usize, ExportStoreError> {
    let mut left = 0;
    for prefix in prefixes {
        left += store.list(prefix).await?.len();
    }
    Ok(left)
}

/// Only exclude known unrelated exports. A late upload, an orphan or
/// a malformed object under this project's prefix must block completion.
pub async fn key_objects(
    store: &dyn ExportObjects,
    organization: Uuid,
    project: Uuid,
    exports: &[ProjectExport],
    evidence: &KeyEvidence,
) -> Result<usize, ExportStoreError> {
    let unrelated: BTreeSet<_> = exports
        .iter()
        .filter(|row| !evidence.affected.contains(&row.id))
        .map(|row| {
            ExportObjectKey::new(organization, project, row.id)
                .as_str()
                .to_owned()
        })
        .collect();
    let prefix = ExportPrefix::project(organization, project);
    Ok(store
        .list(&prefix)
        .await?
        .iter()
        .filter(|object| !unrelated.contains(&object.key))
        .count())
}

/// Exports whose request still holds a `prop:<key>:<value>` filter of a
/// deleted key; the request nulls such filters (1-06).
pub fn key_filters(exports: &[ProjectExport], keys: &[String]) -> usize {
    exports
        .iter()
        .filter(|export| filters_by_key(&export.request, keys))
        .count()
}

fn filters_by_key(request: &serde_json::Value, keys: &[String]) -> bool {
    let Some(filters) = request
        .get("filters")
        .and_then(|filters| filters.as_array())
    else {
        return false;
    };
    filters
        .iter()
        .filter_map(|filter| filter.as_str())
        .any(|filter| {
            let mut parts = filter.splitn(3, ':');
            parts.next() == Some("prop")
                && parts
                    .next()
                    .is_some_and(|key| keys.iter().any(|deleted| deleted == key))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn export(request: serde_json::Value) -> ProjectExport {
        ProjectExport {
            id: Uuid::nil(),
            state: "expired".into(),
            request,
        }
    }

    #[test]
    fn only_a_filter_by_a_deleted_key_counts() {
        let keys = vec!["plan".to_owned()];
        let exports = [
            export(json!({"filters": ["prop:plan:pro", "path:/"]})),
            export(json!({"filters": [null, "path:/"]})),
            export(json!({"filters": ["prop:planet:mars"]})),
            export(json!({"datasets": ["breakdowns"]})),
        ];
        assert_eq!(key_filters(&exports, &keys), 1);
    }
}
