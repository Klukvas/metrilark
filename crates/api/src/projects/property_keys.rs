//! `listPropertyKeys`: the project's property key registry (ADR-0005 пп.
//! 10–11). The registry job fills it hourly and daily from ClickHouse; the API
//! only reads PostgreSQL, so a restore pause does not apply. The registry is
//! project-wide: `environment` is validated but both environments get the
//! same list.
use super::{Scoped, diagnostics::parse_environment};
use crate::error::ApiError;
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use metrilark_storage::projects::PropertyKeyRow;
use serde_json::{Value, json};

/// `PropertyKeyInfo.value_types` enum: anything else is not reported.
const VALUE_TYPES: [&str; 3] = ["string", "number", "boolean"];

pub(super) async fn list(request: &Scoped<'_>, query: &str) -> Result<Response, ApiError> {
    parse_environment(query)?;
    let listing = request
        .repository
        .list_property_keys(
            &request.session.digest,
            request.rule,
            request.org,
            request.project,
        )
        .await?;
    let items: Vec<Value> = listing.items.iter().map(view).collect();
    Ok(Json(json!({
        "items": items,
        // The registry job does not record when it ran yet (follow-up).
        "registry_updated_at": null,
        "over_project_limit": listing.over_project_limit,
        // No key name: a held key stays hidden from the list (C1).
        "property_key_hold": listing.held_at.map(|at| json!({"held_at": at})),
    }))
    .into_response())
}

fn view(row: &PropertyKeyRow) -> Value {
    let value_types: Vec<&str> = VALUE_TYPES
        .into_iter()
        .filter(|kind| row.value_types.iter().any(|stored| stored == kind))
        .collect();
    json!({
        "key": row.key,
        "status": row.status,
        "value_types": value_types,
        "events_7d": row.events_7d.max(0),
        "max_daily_cardinality": row.max_daily_cardinality.max(0),
        "flags": {
            "probable_identifier": row.probable_identifier,
            "high_cardinality": row.high_cardinality,
        },
        "redacted_values_7d": row.redacted_values_7d.max(0),
        "first_seen_on": row.first_seen_on,
        "last_seen_on": row.last_seen_on,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    /// The live row of a key carries the fields of the DTO fixture's items.
    #[test]
    fn view_matches_the_dto_fixture_item() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../docs/contracts/fixtures/dto/property-keys.json"
        ))
        .expect("property keys fixture");
        let expected = &fixture["cases"][0]["response"]["items"][1];
        let row = PropertyKeyRow {
            key: "session_hash".into(),
            status: "allowed".into(),
            value_types: vec![],
            events_7d: 18450,
            max_daily_cardinality: 8120,
            probable_identifier: true,
            high_cardinality: false,
            redacted_values_7d: 3,
            first_seen_on: NaiveDate::from_ymd_opt(2026, 10, 20).expect("date"),
            last_seen_on: NaiveDate::from_ymd_opt(2026, 11, 10).expect("date"),
        };
        assert_eq!(&view(&row), expected);
    }

    #[test]
    fn unknown_stored_value_types_are_not_reported() {
        let row = PropertyKeyRow {
            key: "plan".into(),
            status: "allowed".into(),
            value_types: vec!["boolean".into(), "object".into(), "string".into()],
            events_7d: 1,
            max_daily_cardinality: 1,
            probable_identifier: false,
            high_cardinality: false,
            redacted_values_7d: 0,
            first_seen_on: NaiveDate::from_ymd_opt(2026, 11, 10).expect("date"),
            last_seen_on: NaiveDate::from_ymd_opt(2026, 11, 10).expect("date"),
        };
        assert_eq!(view(&row)["value_types"], json!(["string", "boolean"]));
    }
}
