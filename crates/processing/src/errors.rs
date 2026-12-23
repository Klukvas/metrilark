//! ClickHouse write-error classification (ADR-0006 §9, Q1 interim).
//!
//! TODO(3-00): replace the interim non-retryable allowlist with the ClickHouse
//! 26.8 catalogue from ticket 3-00 (receiver 5-02). Until then every unknown
//! code is temporary.

use clickhouse::error::Error as ClickHouseError;

/// Class of a ClickHouse write failure for quarantine / retry decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteClass {
    /// Retry the whole packet; never quarantine (network, timeout, unknown…).
    Temporary,
    /// Non-retryable data-class code → bisect packet down to one row.
    Deterministic { code: String },
}

/// Interim non-retryable ClickHouse codes from ADR-0006 §9 examples.
///
/// TODO(3-00): revisit after the 26.8 catalogue lands.
const DETERMINISTIC_EXACT: &[&str] = &["TYPE_MISMATCH", "TOO_LARGE_STRING_SIZE"];

/// Prefixes treated as deterministic (`CANNOT_PARSE_*`).
///
/// TODO(3-00): revisit after the 26.8 catalogue lands.
const DETERMINISTIC_PREFIXES: &[&str] = &["CANNOT_PARSE_"];

/// Classify a ClickHouse client error. Exception text is never logged here.
pub fn classify_clickhouse_error(error: &ClickHouseError) -> WriteClass {
    match error {
        ClickHouseError::TimedOut | ClickHouseError::Network(_) => WriteClass::Temporary,
        ClickHouseError::BadResponse(body) => classify_code(extract_code(body)),
        other => {
            // Surface string may embed a code; never treat the whole body as a code.
            let rendered = other.to_string();
            classify_code(extract_code(&rendered))
        }
    }
}

fn classify_code(code: Option<&str>) -> WriteClass {
    let Some(code) = code else {
        return WriteClass::Temporary;
    };
    if DETERMINISTIC_EXACT.contains(&code)
        || DETERMINISTIC_PREFIXES
            .iter()
            .any(|prefix| code.starts_with(prefix))
    {
        WriteClass::Deterministic {
            code: code.to_owned(),
        }
    } else {
        // TODO(3-00): unknown → temporary until the 26.8 list is sealed.
        WriteClass::Temporary
    }
}

/// Pull a ClickHouse exception name from a BadResponse / error string.
///
/// Typical shapes: `Code: 53. DB::Exception: … TYPE_MISMATCH …` or a bare name.
fn extract_code(body: &str) -> Option<&str> {
    for candidate in DETERMINISTIC_EXACT {
        if body.contains(candidate) {
            return Some(*candidate);
        }
    }
    for prefix in DETERMINISTIC_PREFIXES {
        if let Some(start) = body.find(prefix) {
            let rest = &body[start..];
            let end = rest
                .find(|c: char| !(c.is_ascii_uppercase() || c == '_'))
                .unwrap_or(rest.len());
            return Some(&rest[..end]);
        }
    }
    // Unknown named code: first TOKEN_LIKE after "Exception:" if present.
    if let Some(idx) = body.find("DB::Exception:") {
        let after = body[idx + "DB::Exception:".len()..].trim_start();
        if let Some(token) = after.split_whitespace().next() {
            let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            if token
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
                && token.contains('_')
            {
                return Some(token);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q1_interim_codes_are_deterministic() {
        for code in [
            "TYPE_MISMATCH",
            "TOO_LARGE_STRING_SIZE",
            "CANNOT_PARSE_DATE",
            "CANNOT_PARSE_NUMBER",
        ] {
            assert_eq!(
                classify_code(Some(code)),
                WriteClass::Deterministic {
                    code: code.to_owned()
                },
                "{code}"
            );
        }
    }

    #[test]
    fn unknown_code_is_temporary() {
        // TODO(3-00): sealed catalogue may reclassify; until then temporary.
        assert_eq!(classify_code(Some("TOO_MANY_PARTS")), WriteClass::Temporary);
        assert_eq!(
            classify_code(Some("MEMORY_LIMIT_EXCEEDED")),
            WriteClass::Temporary
        );
        assert_eq!(classify_code(None), WriteClass::Temporary);
    }

    #[test]
    fn bad_response_extracts_cannot_parse() {
        let err = ClickHouseError::BadResponse(
            "Code: 6. DB::Exception: Cannot parse: CANNOT_PARSE_UUID. (CANNOT_PARSE_UUID)".into(),
        );
        assert_eq!(
            classify_clickhouse_error(&err),
            WriteClass::Deterministic {
                code: "CANNOT_PARSE_UUID".into()
            }
        );
    }

    #[test]
    fn timeout_and_network_are_temporary() {
        assert_eq!(
            classify_clickhouse_error(&ClickHouseError::TimedOut),
            WriteClass::Temporary
        );
    }
}
