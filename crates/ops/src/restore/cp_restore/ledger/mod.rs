//! Restore step 9 under `cp_restore` (4-07 S16): the `ledger/` archive is
//! loaded through `ledger_archive_load` when it is newer than the restored
//! ledger, and hours the journal counted but the control plane lost become
//! `ledger_restore_gap` corrections. Both helpers check the caller's
//! `session_user`, so only the real login reaches their bodies.

pub mod archive_load;
pub(crate) mod archive_record;
pub mod gap;
pub mod held;

/// Lower-case hex, as the SQL helpers `encode(…, 'hex')`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Exactly 64 hex digits into a SHA-256 value.
pub(crate) fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0_u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(digest)
}

/// SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0_u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

#[cfg(test)]
mod tests {
    use super::{hex, parse_sha256, sha256};

    #[test]
    fn digests_round_trip_through_hex() {
        let digest = sha256(b"ledger");
        assert_eq!(parse_sha256(&hex(&digest)), Some(digest));
        assert_eq!(parse_sha256("ab"), None);
        assert_eq!(parse_sha256(&"+1".repeat(32)), None);
        assert_eq!(parse_sha256(&"zz".repeat(32)), None);
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
