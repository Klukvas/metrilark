//! Flag heuristics for registry jobs (ADR-0005 §10–§11, ADR-0006 §8).

/// Live property keys per project (all statuses except `deleted`).
pub const LIVE_KEY_LIMIT: usize = 100;

/// Distinct event names in one UTC day before `over_daily_limit`.
pub const EVENT_NAMES_DAILY_LIMIT: usize = 500;

/// Cardinality / day that marks a property key as a probable identifier.
pub const PROBABLE_ID_CARDINALITY: i64 = 1_000;

/// Cardinality / day that sets the `high_cardinality` warning flag (ADR-0005 §11).
/// Distinct from [`EXCLUDED_CARDINALITY`] (100 000 → status `excluded`).
pub const HIGH_CARDINALITY: i64 = 10_000;

/// Cardinality / day above which (strictly greater) a key is excluded from reports (`status = excluded`).
///
/// ADR-0005 §11 / OpenAPI / ADR-0006 §8: more than 100 000 distinct values per
/// day. Same numeric threshold as metrics `PROP_SKIP_CARDINALITY`; not the same
/// as [`HIGH_CARDINALITY`] (10 000 warning).
pub const EXCLUDED_CARDINALITY: i64 = 100_000;

/// Id-like event/property names: 6+ consecutive digits, hex ≥32, or UUID.
///
/// ADR-0006 §8 — flag `probable_identifier` and emit a mail hook (no letter body).
pub fn is_id_like_name(name: &str) -> bool {
    if looks_like_uuid(name) {
        return true;
    }
    if is_long_hex(name) {
        return true;
    }
    has_six_consecutive_digits(name)
}

fn looks_like_uuid(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() != 36 {
        return false;
    }
    let is_hex = |c: u8| c.is_ascii_hexdigit();
    b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b[..8].iter().copied().all(is_hex)
        && b[9..13].iter().copied().all(is_hex)
        && b[14..18].iter().copied().all(is_hex)
        && b[19..23].iter().copied().all(is_hex)
        && b[24..].iter().copied().all(is_hex)
}

fn is_long_hex(name: &str) -> bool {
    name.len() >= 32 && name.bytes().all(|c| c.is_ascii_hexdigit())
}

fn has_six_consecutive_digits(name: &str) -> bool {
    let mut run = 0u8;
    for c in name.bytes() {
        if c.is_ascii_digit() {
            run = run.saturating_add(1);
            if run >= 6 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_like_covers_adr_examples() {
        assert!(is_id_like_name("user-123456"));
        assert!(is_id_like_name("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(is_id_like_name("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!is_id_like_name("pageview"));
        assert!(!is_id_like_name("order-42"));
        assert!(!is_id_like_name("abc"));
    }
}
