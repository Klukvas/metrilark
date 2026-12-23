use crate::{dto, error::ApiError};
use metrilark_storage::projects::{ProjectInput, ProjectPatch, SettingsPatch};
use serde::Deserialize;
use serde_json::{Map, Value};

fn object(body: &[u8], allowed: &[&str], nonempty: bool) -> Result<Map<String, Value>, ApiError> {
    let value: Value = dto::parse(body)?;
    let Value::Object(map) = value else {
        return Err(ApiError::field("/", "invalid"));
    };
    if (nonempty && map.is_empty()) || map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(ApiError::field("/", "invalid"));
    }
    Ok(map)
}
fn optional<T: serde::de::DeserializeOwned>(
    map: &Map<String, Value>,
    key: &'static str,
) -> Result<Option<T>, ApiError> {
    map.get(key)
        .map(|v| serde_json::from_value(v.clone()).map_err(|_| ApiError::field("/", "invalid")))
        .transpose()
}

pub fn project(body: &[u8]) -> Result<ProjectInput, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        name: String,
        timezone: String,
        #[serde(default)]
        domains: Vec<String>,
    }
    let input: Input = dto::parse(body)?;
    Ok(ProjectInput {
        name: input.name,
        timezone: input.timezone,
        domains: input.domains,
    })
}
pub fn patch(body: &[u8]) -> Result<ProjectPatch, ApiError> {
    let map = object(body, &["name", "timezone", "primary_goal_id"], true)?;
    let primary_goal_id = match map.get("primary_goal_id") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(id)) => {
            Some(Some(dto::parse_id("goal", id).ok_or_else(|| {
                ApiError::field("/primary_goal_id", "invalid")
            })?))
        }
        _ => return Err(ApiError::field("/primary_goal_id", "invalid")),
    };
    Ok(ProjectPatch {
        name: optional(&map, "name")?,
        timezone: optional(&map, "timezone")?,
        primary_goal_id,
    })
}
pub fn settings(body: &[u8]) -> Result<SettingsPatch, ApiError> {
    let map = object(
        body,
        &[
            "domains",
            "path_templates",
            "property_policy",
            "property_denylist",
            "property_allowlist",
            "blocked_event_names",
        ],
        true,
    )?;
    // Bound collection cardinality before deserializing and normalizing strings.
    for (key, path, limit) in [
        ("domains", "/domains", 20),
        ("path_templates", "/path_templates", 50),
        ("property_denylist", "/property_denylist", 200),
        ("property_allowlist", "/property_allowlist", 100),
        ("blocked_event_names", "/blocked_event_names", 200),
    ] {
        if map
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|v| v.len() > limit)
        {
            return Err(ApiError::field(path, "too_long"));
        }
    }
    Ok(SettingsPatch {
        domains: optional(&map, "domains")?,
        path_templates: optional(&map, "path_templates")?,
        property_policy: optional(&map, "property_policy")?,
        property_denylist: optional(&map, "property_denylist")?,
        property_allowlist: optional(&map, "property_allowlist")?,
        blocked_event_names: optional(&map, "blocked_event_names")?,
    })
}
pub fn environment(body: &[u8]) -> Result<bool, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Patch {
        hostname_filter_enabled: bool,
    }
    Ok(dto::parse::<Patch>(body)?.hostname_filter_enabled)
}

/// Only the strong, quoted configuration ETag issued by this API matches.
/// An absent header is distinct from an invalid or stale one.
pub fn version(header: Option<&str>) -> Result<i32, ApiError> {
    use axum::http::StatusCode;
    let raw = header
        .ok_or_else(|| ApiError::new(StatusCode::PRECONDITION_REQUIRED, "precondition_required"))?;
    let version = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| raw.len() <= 32 && !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| {
            s.parse::<i32>()
                .ok()
                .filter(|v| *v > 0 && v.to_string() == s)
        });
    version.ok_or_else(|| ApiError::new(StatusCode::PRECONDITION_FAILED, "version_conflict"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strong_etag_and_missing_are_distinct() {
        assert_eq!(version(Some("\"12\"")).unwrap(), 12);
        assert_eq!(version(None).unwrap_err().status.as_u16(), 428);
        for bad in [
            "",
            "garbage",
            "\"1111111111111111111111111111111\"",
            "12",
            "W/\"12\"",
            "*",
            "\"1\",\"2\"",
            "\"0\"",
            "\"2147483648\"",
            "\"01\"",
        ] {
            assert_eq!(version(Some(bad)).unwrap_err().status.as_u16(), 412);
        }
    }
    #[test]
    fn patch_distinguishes_null_goal_and_refuses_null_settings() {
        assert_eq!(
            patch(br#"{"primary_goal_id":null}"#)
                .unwrap()
                .primary_goal_id,
            Some(None)
        );
        assert!(patch(br#"{"name":null}"#).is_err());
        assert!(settings(br#"{"domains":null}"#).is_err());
        assert!(settings(br#"{}"#).is_err());
        assert!(settings(br#"{"config_version":2}"#).is_err());
    }
    #[test]
    fn settings_reject_collection_counts_before_element_normalization() {
        for (key, count, path) in [
            ("domains", 21, "/domains"),
            ("path_templates", 51, "/path_templates"),
            ("property_denylist", 201, "/property_denylist"),
            ("property_allowlist", 101, "/property_allowlist"),
            ("blocked_event_names", 201, "/blocked_event_names"),
        ] {
            let body =
                serde_json::to_vec(&serde_json::json!({key: vec!["invalid"; count]})).unwrap();
            let error = settings(&body).unwrap_err();
            assert_eq!(error.status.as_u16(), 422);
            assert_eq!(
                error.details.unwrap()["fields"][0],
                serde_json::json!({"path": path, "code": "too_long"})
            );
        }
    }
    #[test]
    fn public_identifier_normative_vectors() {
        use metrilark_control::public_id::{encode, normalize};
        let fixture: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/contracts/fixtures/vectors/ids.json"
        )))
        .unwrap();
        for vector in fixture["public_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "pk")
        {
            let raw = vector["input"].as_str().unwrap();
            let expected = vector["normalized"].as_str();
            assert_eq!(normalize(raw).as_deref(), expected, "{}", vector["id"]);
            if let Some(hex) = vector["bytes_hex"].as_str() {
                let bytes: Vec<u8> = hex
                    .as_bytes()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                    .collect();
                let entropy: [u8; 16] = bytes.try_into().unwrap();
                let environment = match vector["environment"].as_str().unwrap() {
                    "prod" => "production",
                    "stg" => "staging",
                    _ => panic!("fixture environment"),
                };
                assert_eq!(
                    encode(environment, &entropy).as_deref(),
                    expected,
                    "{}",
                    vector["id"]
                );
            }
        }
    }
    #[test]
    fn full_size_settings_patch_exceeds_auth_budget_and_normalizes() {
        let template = format!("/{}", "a".repeat(511));
        let domain = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(57),
            "com".to_owned(),
        ]
        .join(".");
        let body = serde_json::to_vec(&serde_json::json!({
            "domains": vec![domain; 20],
            "path_templates": vec![template.clone(); 50],
            "property_policy": "allowlist",
            "property_denylist": vec!["d".repeat(64); 200],
            "property_allowlist": vec!["a".repeat(64); 100],
        }))
        .unwrap();
        assert!(body.len() > 16_384);
        assert!(body.len() < crate::operations::body_limit("updateProjectSettings"));
        assert_eq!(
            crate::operations::body_limit("updateProjectSettings"),
            65_536
        );
        for operation in [
            "login",
            "createProject",
            "updateProject",
            "updateEnvironment",
        ] {
            assert_eq!(crate::operations::body_limit(operation), 16_384);
        }
        let parsed = settings(&body).unwrap();
        let normalized = parsed.validated().unwrap();
        assert_eq!(normalized.path_templates.unwrap(), vec![template; 50]);
        assert_eq!(normalized.property_denylist.unwrap().len(), 200);
        assert_eq!(normalized.property_allowlist.unwrap().len(), 100);
    }
}
