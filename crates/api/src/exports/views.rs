//! `ExportJob` of OpenAPI. `size_bytes` is the decrypted size
//! (`export.plaintext_size`); the encrypted object's size and the key never
//! leave the database.
use crate::dto;
use metrilark_storage::export::ExportView;
use serde_json::{Map, Value, json};

/// `ExportRequest` keys, in the order the contract lists them.
const REQUEST_KEYS: [&str; 6] = [
    "environment",
    "from",
    "to",
    "timezone",
    "filters",
    "datasets",
];

pub(super) fn job(view: &ExportView) -> Value {
    json!({
        "id": dto::typeid("exp", view.id),
        "project_id": dto::typeid("prj", view.project_id),
        "state": view.state,
        "created_at": view.created_at,
        "finished_at": view.finished_at,
        "expires_at": view.expires_at,
        "size_bytes": view.plaintext_size,
        "request": request(&view.request),
        "error_code": view.error_code,
    })
}

/// The stored request as `ExportRequest`. A filter whose value a property
/// deletion replaced with null is left out: a `FilterExpression` without a
/// value does not exist.
fn request(stored: &Value) -> Value {
    let mut shown = Map::new();
    for key in REQUEST_KEYS {
        let Some(value) = stored.get(key) else {
            continue;
        };
        let value = match (key, value) {
            ("filters", Value::Array(filters)) => {
                let kept: Vec<Value> = filters.iter().filter(|f| f.is_string()).cloned().collect();
                if kept.is_empty() {
                    continue;
                }
                Value::Array(kept)
            }
            _ => value.clone(),
        };
        shown.insert(key.to_owned(), value);
    }
    Value::Object(shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use uuid::Uuid;

    #[test]
    fn job_shows_plaintext_size_and_drops_nulled_filters() {
        let view = ExportView {
            id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            state: "ready".into(),
            request: json!({
                "environment": "production", "from": "2026-11-01", "to": "2026-11-30",
                "timezone": "Europe/Kyiv", "datasets": ["overview"],
                "filters": [null, "path:is:/a"], "internal": "x"
            }),
            plaintext_size: Some(42),
            error_code: None,
            created_at: Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
            finished_at: None,
            expires_at: None,
        };
        let body = job(&view);
        assert_eq!(body["size_bytes"], 42);
        assert_eq!(body["request"]["filters"], json!(["path:is:/a"]));
        assert!(body["request"].get("internal").is_none());
        assert!(body["id"].as_str().is_some_and(|id| id.starts_with("exp_")));
        let only_nulled = ExportView {
            request: json!({"filters": [null], "datasets": ["breakdowns"]}),
            ..view
        };
        assert!(job(&only_nulled)["request"].get("filters").is_none());
    }
}
