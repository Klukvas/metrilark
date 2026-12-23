//! The `Metrilark-Fake-Signature` header (OpenAPI `receiveBillingWebhook`,
//! D-5): `t=<unix seconds>,v1=<64 hex>`, HMAC-SHA256 with the fake signing
//! key over `<t>.<raw body>`. The `fake-provider` process signs with
//! [`sign`]; the adapter checks with [`verify`], so the rule exists once.

use crate::limits;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// Header that carries the signature.
pub const SIGNATURE_HEADER: &str = "Metrilark-Fake-Signature";
/// Longest header value the contract allows.
const HEADER_MAX: usize = 128;
const TIME_DIGITS_MAX: usize = 12;
const TAG_BYTES: usize = 32;

type HmacSha256 = Hmac<Sha256>;

fn tag(key: &[u8], signed_at: i64, body: &[u8]) -> [u8; TAG_BYTES] {
    // HMAC takes a key of any length, so this never fails; the 32-byte floor
    // is checked where a key enters (adapter, process).
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(signed_at.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.finalize().into_bytes().into()
}

/// The header value for `body` signed at `signed_at` (unix seconds).
pub fn sign(key: &[u8], signed_at: i64, body: &[u8]) -> String {
    let hex: String = tag(key, signed_at, body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("t={signed_at},v1={hex}")
}

/// Whether `header` is a valid signature of the raw `body` made within
/// ±5 min of `now`. Every failure is the same `false`: the caller answers
/// one 401 whatever went wrong.
pub fn verify(key: &[u8], header: &str, body: &[u8], now: DateTime<Utc>) -> bool {
    let Some((signed_at, claimed)) = parse(header) else {
        return false;
    };
    let matches: bool = tag(key, signed_at, body).ct_eq(&claimed).into();
    // Checked after the tag, so the time window says nothing to someone
    // without the key.
    matches
        && DateTime::from_timestamp(signed_at, 0)
            .is_some_and(|at| limits::within_clock_skew(at, now))
}

/// `t=<1..12 digits>,v1=<64 lowercase hex>`, nothing else.
fn parse(header: &str) -> Option<(i64, [u8; TAG_BYTES])> {
    if header.len() > HEADER_MAX {
        return None;
    }
    let (time, hex) = header.strip_prefix("t=")?.split_once(",v1=")?;
    let digits_ok =
        (1..=TIME_DIGITS_MAX).contains(&time.len()) && time.bytes().all(|b| b.is_ascii_digit());
    if !digits_ok || hex.len() != TAG_BYTES * 2 {
        return None;
    }
    let mut claimed = [0u8; TAG_BYTES];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (byte, [high, low]) in claimed.iter_mut().zip(pairs) {
        *byte = (nibble(*high)? << 4) | nibble(*low)?;
    }
    Some((time.parse().ok()?, claimed))
}

fn nibble(symbol: u8) -> Option<u8> {
    match symbol {
        b'0'..=b'9' => Some(symbol - b'0'),
        b'a'..=b'f' => Some(symbol - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic test key: never a stand or CI key.
    const TEST_KEY: &[u8] = b"metrilark-fake-test-signing-key-not-a-secret";
    const SIGNED_AT: i64 = 1_796_000_000;
    const BODY: &str = concat!(
        r#"{"id":"evt_ref","type":"checkout.completed","created":1796000000,"#,
        r#""data":{"checkout_ref":"cs_ref","subscription_ref":"sub_ref","plan_id":"paid_1m","#,
        r#""current_period_end":"2027-01-10T00:00:00Z"}}"#
    );
    /// Computed apart from this code (Python `hmac`, SHA-256).
    const REFERENCE: &str =
        "t=1796000000,v1=94d114964161cd1fb6934667e5c84867f32954212676afac4bccb3990396daba";

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(SIGNED_AT + seconds, 0).expect("test timestamp")
    }

    #[test]
    fn signature_matches_reference_vector() {
        assert_eq!(sign(TEST_KEY, SIGNED_AT, BODY.as_bytes()), REFERENCE);
        assert!(verify(TEST_KEY, REFERENCE, BODY.as_bytes(), at(0)));
    }

    #[test]
    fn signature_covers_the_raw_bytes_and_the_key() {
        let reformatted = BODY.replace(',', ", ");
        assert!(!verify(TEST_KEY, REFERENCE, reformatted.as_bytes(), at(0)));
        let other_key = b"metrilark-fake-test-signing-key-not-a-secreT";
        assert!(!verify(other_key, REFERENCE, BODY.as_bytes(), at(0)));
        let other_time = REFERENCE.replace("t=1796000000", "t=1796000001");
        assert!(!verify(TEST_KEY, &other_time, BODY.as_bytes(), at(0)));
    }

    #[test]
    fn signature_time_window_is_five_minutes_both_ways() {
        for (offset, accepted) in [(-300, true), (300, true), (-301, false), (301, false)] {
            assert_eq!(
                verify(TEST_KEY, REFERENCE, BODY.as_bytes(), at(offset)),
                accepted,
                "{offset}"
            );
        }
    }

    #[test]
    fn header_outside_the_contract_pattern_is_rejected() {
        let hex = &REFERENCE["t=1796000000,v1=".len()..];
        let rows = [
            String::new(),
            format!("v1={hex},t=1796000000"),
            format!("t=,v1={hex}"),
            format!("t=1796000000000,v1={hex}"),
            format!("t=-1,v1={hex}"),
            format!("t=1796000000,v1={}", hex.to_uppercase()),
            format!("t=1796000000,v1={}", &hex[..62]),
            format!("t=1796000000,v1={hex}0"),
            format!("t=1796000000,v1={hex},v0=00"),
            format!(" t=1796000000,v1={hex}"),
        ];
        for header in rows {
            assert!(
                !verify(TEST_KEY, &header, BODY.as_bytes(), at(0)),
                "{header}"
            );
        }
    }
}
