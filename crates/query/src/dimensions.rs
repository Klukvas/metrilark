//! Dimension catalogue for `listDimensions` (built-ins + registry `prop:*`).

use serde::Serialize;
use std::collections::BTreeSet;

/// OpenAPI `DimensionInfo.scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionScope {
    Event,
    Visit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DimensionInfo {
    pub dimension: String,
    pub scope: DimensionScope,
    pub filterable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funnel_filterable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

const BUILTIN_ROWS: &[(&str, DimensionScope)] = &[
    ("path", DimensionScope::Event),
    ("name", DimensionScope::Event),
    ("referrer_host", DimensionScope::Visit),
    ("referrer_source", DimensionScope::Visit),
    ("utm_source", DimensionScope::Visit),
    ("utm_medium", DimensionScope::Visit),
    ("utm_campaign", DimensionScope::Visit),
    ("utm_term", DimensionScope::Visit),
    ("utm_content", DimensionScope::Visit),
    ("entry_path", DimensionScope::Visit),
    ("exit_path", DimensionScope::Visit),
    ("browser", DimensionScope::Visit),
    ("os", DimensionScope::Visit),
    ("device_type", DimensionScope::Visit),
];

/// Built-in catalogue as owned `DimensionInfo` rows.
pub fn builtin_dimensions() -> Vec<DimensionInfo> {
    BUILTIN_ROWS
        .iter()
        .map(|(name, scope)| DimensionInfo {
            dimension: (*name).to_owned(),
            scope: *scope,
            filterable: true,
            funnel_filterable: Some(true),
            reason: None,
        })
        .collect()
}

/// Registry row inputs for merging `prop:*` into the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryDimensionKey {
    pub key: String,
    pub status: String,
    pub probable_identifier: bool,
}

/// Merge built-ins with visible registry property keys.
///
/// Held and deleted keys are omitted (same as deleted). Excluded / denied /
/// probable-identifier keys stay listed with `filterable: false` and a reason.
pub fn list_dimensions(
    registry: &[RegistryDimensionKey],
    hidden: &BTreeSet<&str>,
) -> Vec<DimensionInfo> {
    let mut items = builtin_dimensions();
    let mut seen = BTreeSet::new();
    for row in registry {
        if hidden.contains(row.key.as_str()) || row.status == "deleted" {
            continue;
        }
        if !property_key_ok(&row.key) || !seen.insert(row.key.as_str()) {
            continue;
        }
        if let Some(info) = prop_dimension(row) {
            items.push(info);
        }
    }
    items
}

fn prop_dimension(row: &RegistryDimensionKey) -> Option<DimensionInfo> {
    let dimension = format!("prop:{}", row.key);
    let (filterable, funnel_filterable, reason) = match row.status.as_str() {
        "excluded" => (false, Some(false), Some("excluded")),
        "denied" | "auto_denied" => (false, Some(false), Some("denied")),
        "deleted" => return None,
        _ if row.probable_identifier => (false, Some(false), Some("probable_identifier")),
        _ => (true, Some(true), None),
    };
    Some(DimensionInfo {
        dimension,
        scope: DimensionScope::Event,
        filterable,
        funnel_filterable,
        reason,
    })
}

/// Whether a `prop:` key may be used as a report filter / breakdown dimension.
pub fn prop_key_filter_allowed(status: &str, probable_identifier: bool) -> bool {
    match status {
        "excluded" | "denied" | "auto_denied" | "deleted" => false,
        _ if probable_identifier => false,
        _ => true,
    }
}

/// Scope of a dimension name (`prop:*` → event).
pub fn scope_of(dimension: &str) -> Option<DimensionScope> {
    if let Some(rest) = dimension.strip_prefix("prop:") {
        if property_key_ok(rest) {
            return Some(DimensionScope::Event);
        }
        return None;
    }
    BUILTIN_ROWS
        .iter()
        .find(|(name, _)| *name == dimension)
        .map(|(_, scope)| *scope)
}

fn property_key_ok(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Extract `prop:` key from a filter expression `dimension:op:value`.
pub fn prop_key_from_filter(expression: &str) -> Option<&str> {
    let rest = expression.strip_prefix("prop:")?;
    let key = rest.split(':').next()?;
    property_key_ok(key).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_cover_openapi_fixed_set() {
        let items = builtin_dimensions();
        assert_eq!(items.len(), 14);
        assert_eq!(scope_of("path"), Some(DimensionScope::Event));
        assert_eq!(scope_of("browser"), Some(DimensionScope::Visit));
        assert_eq!(scope_of("prop:plan"), Some(DimensionScope::Event));
        assert_eq!(scope_of("prop:Bad"), None);
        assert_eq!(scope_of("geo"), None);
    }

    #[test]
    fn held_and_deleted_hidden_excluded_not_filterable() {
        let hidden: BTreeSet<&str> = ["held_key"].into_iter().collect();
        let registry = [
            RegistryDimensionKey {
                key: "plan".into(),
                status: "allowed".into(),
                probable_identifier: false,
            },
            RegistryDimensionKey {
                key: "held_key".into(),
                status: "allowed".into(),
                probable_identifier: false,
            },
            RegistryDimensionKey {
                key: "gone".into(),
                status: "deleted".into(),
                probable_identifier: false,
            },
            RegistryDimensionKey {
                key: "session_hash".into(),
                status: "excluded".into(),
                probable_identifier: false,
            },
            RegistryDimensionKey {
                key: "email".into(),
                status: "allowed".into(),
                probable_identifier: true,
            },
            RegistryDimensionKey {
                key: "blocked".into(),
                status: "denied".into(),
                probable_identifier: false,
            },
        ];
        let items = list_dimensions(&registry, &hidden);
        let props: Vec<_> = items
            .iter()
            .filter(|d| d.dimension.starts_with("prop:"))
            .collect();
        assert_eq!(props.len(), 4);
        let by: std::collections::BTreeMap<&str, &DimensionInfo> = props
            .iter()
            .copied()
            .map(|d| (d.dimension.as_str(), d))
            .collect();
        assert!(by.contains_key("prop:plan"));
        assert!(!by.contains_key("prop:held_key"));
        assert!(!by.contains_key("prop:gone"));
        assert_eq!(by["prop:session_hash"].reason, Some("excluded"));
        assert!(!by["prop:session_hash"].filterable);
        assert_eq!(by["prop:email"].reason, Some("probable_identifier"));
        assert_eq!(by["prop:blocked"].reason, Some("denied"));
        assert!(!prop_key_filter_allowed("excluded", false));
        assert!(!prop_key_filter_allowed("allowed", true));
        assert!(prop_key_filter_allowed("allowed", false));
    }

    #[test]
    fn prop_key_from_filter_splits_expression() {
        assert_eq!(
            prop_key_from_filter("prop:session_hash:is:abc"),
            Some("session_hash")
        );
        assert_eq!(prop_key_from_filter("path:is:/home"), None);
    }
}
