//! Lock key hashes and lookup windows (ADR-0001 §5).
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Dedup window of `dedup_event_key`: exactly 96 h (ADR-0002 §7).
pub const EVENT_WINDOW_HOURS: i64 = 96;
/// Dedup window of `dedup_business_key`: exactly 7 days.
pub const BUSINESS_WINDOW_HOURS: i64 = 168;
/// 100 event ids + 100 business keys × 2 live kid; `journal.lock_keys` enforces it too.
pub const MAX_LOCK_KEYS: usize = 300;

/// First 8 bytes of SHA-256("e" ‖ environment_id ‖ source_class ‖ event_id).
///
/// Fixed encoding (version 1; a change needs a full ingestion stop): the UUID's
/// 16 bytes, `source_class` as 2 bytes big-endian, then the UTF-8 event id as
/// the only variable-length field, so concatenations cannot collide.
pub fn event_lock_hash(environment_id: Uuid, source_class: i16, event_id: &str) -> i64 {
    let mut digest = Sha256::new();
    digest.update(b"e");
    digest.update(environment_id.as_bytes());
    digest.update(source_class.to_be_bytes());
    digest.update(event_id.as_bytes());
    first_eight(&digest.finalize())
}

/// First 8 bytes of SHA-256("b" ‖ environment_id ‖ name ‖ bk_tag) for one kid tag.
///
/// The 16-byte tag is the fixed-length suffix, so the UTF-8 name is delimited.
pub fn business_lock_hash(environment_id: Uuid, name: &str, bk_tag: &[u8; 16]) -> i64 {
    let mut digest = Sha256::new();
    digest.update(b"b");
    digest.update(environment_id.as_bytes());
    digest.update(name.as_bytes());
    digest.update(bk_tag);
    first_eight(&digest.finalize())
}

fn first_eight(digest: &[u8]) -> i64 {
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

/// Sorted distinct hashes: the global lock order shared by every writer.
pub(crate) fn sorted_unique(mut hashes: Vec<i64>) -> Vec<i64> {
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

/// `[received_at − W, received_at + 1 h)` in whole microseconds, as bound
/// parameters: lower inclusive, upper strict; no TimeZone/DST is involved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub lower: DateTime<Utc>,
    pub upper: DateTime<Utc>,
}

pub(crate) fn window(received_at: DateTime<Utc>, hours: i64) -> Window {
    Window {
        lower: received_at - Duration::hours(hours),
        upper: received_at + Duration::hours(1),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BUSINESS_WINDOW_HOURS, EVENT_WINDOW_HOURS, business_lock_hash, event_lock_hash,
        sorted_unique, window,
    };
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use uuid::Uuid;

    fn environment() -> Uuid {
        Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0001)
    }

    #[test]
    fn lock_hash_encoding_is_pinned() {
        // Pinned values: changing the encoding requires a full ingestion stop.
        let event = event_lock_hash(environment(), 1, "0123456789abcdef");
        let business = business_lock_hash(environment(), "purchase", &[7_u8; 16]);
        assert_eq!(event, EXPECTED_EVENT);
        assert_eq!(business, EXPECTED_BUSINESS);
    }

    #[test]
    fn lock_hash_separates_domains_and_fields() {
        let id = "0123456789abcdef";
        assert_ne!(
            event_lock_hash(environment(), 1, id),
            event_lock_hash(environment(), 2, id)
        );
        assert_ne!(
            event_lock_hash(environment(), 1, id),
            event_lock_hash(Uuid::nil(), 1, id)
        );
        let tag = [1_u8; 16];
        assert_ne!(
            business_lock_hash(environment(), "a", &tag),
            business_lock_hash(environment(), "b", &tag)
        );
        assert_ne!(
            business_lock_hash(environment(), "a", &tag),
            business_lock_hash(environment(), "a", &[2; 16])
        );
    }

    #[test]
    fn lock_order_is_sorted_and_distinct() {
        assert_eq!(
            sorted_unique(vec![5, -3, 5, i64::MIN, 0]),
            vec![i64::MIN, -3, 0, 5]
        );
    }

    #[test]
    fn windows_are_exact_microseconds_lower_inclusive_upper_strict() {
        assert_eq!((EVENT_WINDOW_HOURS, BUSINESS_WINDOW_HOURS), (96, 168));
        let received = Utc
            .with_ymd_and_hms(2026, 3, 29, 1, 30, 0)
            .single()
            .expect("valid")
            + Duration::microseconds(7);
        let event = window(received, EVENT_WINDOW_HOURS);
        assert_eq!(received - event.lower, Duration::hours(96));
        assert_eq!(event.upper - received, Duration::hours(1));
        let business = window(received, BUSINESS_WINDOW_HOURS);
        assert_eq!(received - business.lower, Duration::hours(168));
        // A European DST switch inside the window changes nothing: pure UTC.
        assert_eq!(
            event.lower,
            DateTime::parse_from_rfc3339("2026-03-25T01:30:00.000007Z")
                .expect("rfc3339")
                .with_timezone(&Utc)
        );
    }

    // Independently computed with Python hashlib/struct (big-endian i64 of the digest prefix).
    const EXPECTED_EVENT: i64 = -3_300_971_146_400_961_340;
    const EXPECTED_BUSINESS: i64 = 5_751_245_471_549_542_787;
}
