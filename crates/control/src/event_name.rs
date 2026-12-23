//! Event name rules for cabinet `blocked_event_names` (event.schema.json / OpenAPI).

/// Same pattern as `event.schema.json` `name`: `^[A-Za-z0-9_.:-]+$`, length 1..=120.
pub fn event_name_ok(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=120).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_schema_names_and_rejects_junk() {
        assert!(event_name_ok("signup"));
        assert!(event_name_ok("Purchase.Complete"));
        assert!(event_name_ok("a:b-c_1"));
        assert!(!event_name_ok(""));
        assert!(!event_name_ok(&"x".repeat(121)));
        assert!(!event_name_ok("has space"));
        assert!(!event_name_ok("emoji👍"));
    }
}
