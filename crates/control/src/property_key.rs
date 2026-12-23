//! Approve / deny transitions for property keys (cabinet, 3-04 S5).
//!
//! Pure rules: storage applies them inside the project_settings transaction.

/// Outcome of approving or denying a registry property key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyKeyDecision {
    /// Update settings lists and optionally registry status; bump config_version.
    Apply {
        allowlist: Vec<String>,
        denylist: Vec<String>,
        registry_status: Option<&'static str>,
    },
    /// Key is permanently deleted — OpenAPI 409 `invalid_state`.
    InvalidState,
}

/// Validate a path `{property_key}` against OpenAPI `PropertyKey`.
pub fn property_key_ok(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Approve: allowlist mode adds the key; always removes a manual denylist entry.
/// Registry `pending_approval` / `denied` / `auto_denied` → `allowed`. Deleted → invalid.
pub fn approve(
    key: &str,
    registry_status: Option<&str>,
    policy: &str,
    allowlist: &[String],
    denylist: &[String],
) -> PropertyKeyDecision {
    if registry_status == Some("deleted") {
        return PropertyKeyDecision::InvalidState;
    }
    let mut allow = allowlist.to_vec();
    let mut deny = denylist.to_vec();
    deny.retain(|k| k != key);
    if policy == "allowlist" && !allow.iter().any(|k| k == key) {
        allow.push(key.to_owned());
        allow.sort();
    }
    let registry_status = match registry_status {
        Some("pending_approval" | "denied" | "auto_denied") => Some("allowed"),
        Some(_) | None => None,
    };
    PropertyKeyDecision::Apply {
        allowlist: allow,
        denylist: deny,
        registry_status,
    }
}

/// Deny: add to denylist, remove from allowlist; registry → `denied` when present.
/// Deleted → invalid.
pub fn deny(
    key: &str,
    registry_status: Option<&str>,
    allowlist: &[String],
    denylist: &[String],
) -> PropertyKeyDecision {
    if registry_status == Some("deleted") {
        return PropertyKeyDecision::InvalidState;
    }
    let mut allow = allowlist.to_vec();
    let mut deny_list = denylist.to_vec();
    allow.retain(|k| k != key);
    if !deny_list.iter().any(|k| k == key) {
        deny_list.push(key.to_owned());
        deny_list.sort();
    }
    let registry_status = match registry_status {
        Some("deleted") => unreachable!(),
        Some(_) => Some("denied"),
        None => None,
    };
    PropertyKeyDecision::Apply {
        allowlist: allow,
        denylist: deny_list,
        registry_status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approve_pending_to_allowed_and_deny_adds_denylist() {
        let decision = approve(
            "plan",
            Some("pending_approval"),
            "allowlist",
            &[],
            &["plan".into()],
        );
        assert_eq!(
            decision,
            PropertyKeyDecision::Apply {
                allowlist: vec!["plan".into()],
                denylist: vec![],
                registry_status: Some("allowed"),
            }
        );
        assert_eq!(
            deny("plan", Some("allowed"), &["plan".into()], &[]),
            PropertyKeyDecision::Apply {
                allowlist: vec![],
                denylist: vec!["plan".into()],
                registry_status: Some("denied"),
            }
        );
        assert_eq!(
            approve("gone", Some("deleted"), "open", &[], &[]),
            PropertyKeyDecision::InvalidState
        );
        assert_eq!(
            deny("gone", Some("deleted"), &[], &[]),
            PropertyKeyDecision::InvalidState
        );
    }

    #[test]
    fn approve_deny_are_idempotent_on_lists() {
        let once = deny("x", Some("allowed"), &[], &["x".into()]);
        let twice = deny("x", Some("denied"), &[], &["x".into()]);
        assert_eq!(once, twice);
        let a = approve("y", Some("allowed"), "open", &[], &[]);
        let b = approve("y", Some("allowed"), "open", &[], &[]);
        assert_eq!(a, b);
    }
}
