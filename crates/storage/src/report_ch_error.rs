//! The error of a bounded ClickHouse report read (3-10 S6–S7): its cause
//! as a log-safe token, so a cap that throws is told from a lost server.

/// A failed bounded report read (realtime, portfolio) with its cause as a
/// log-safe token (the `error` log field takes `[a-z0-9_.]` only): the
/// ClickHouse error code by name where the report sets the limit, by number
/// otherwise, else the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportReadError {
    pub cause: String,
}

/// `max_rows_to_read` with `read_overflow_mode = throw` (TOO_MANY_ROWS).
pub const TOO_MANY_ROWS: &str = "clickhouse.too_many_rows";
/// `max_execution_time` (TIMEOUT_EXCEEDED).
pub const TIMEOUT_EXCEEDED: &str = "clickhouse.timeout_exceeded";

/// ClickHouse codes of the limits bounded reads set, and of memory.
const KNOWN_CODES: [(u32, &str); 5] = [
    (158, TOO_MANY_ROWS),
    (159, TIMEOUT_EXCEEDED),
    (191, "clickhouse.set_size_limit_exceeded"),
    (241, "clickhouse.memory_limit_exceeded"),
    (396, "clickhouse.too_many_rows_or_bytes"),
];

fn server_code(text: &str) -> Option<u32> {
    let (_, rest) = text.split_once("Code: ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl From<clickhouse::error::Error> for ReportReadError {
    fn from(error: clickhouse::error::Error) -> Self {
        use clickhouse::error::Error;
        let cause = match server_code(&error.to_string()) {
            Some(code) => KNOWN_CODES
                .iter()
                .find(|(known, _)| *known == code)
                .map_or_else(
                    || format!("clickhouse.code_{code}"),
                    |(_, name)| (*name).to_owned(),
                ),
            None => match error {
                Error::Network(_) => "clickhouse.network",
                Error::TimedOut => "clickhouse.timed_out",
                Error::SchemaMismatch(_) | Error::NotEnoughData => "clickhouse.schema_mismatch",
                Error::BadResponse(_) => "clickhouse.bad_response",
                _ => "clickhouse.other",
            }
            .to_owned(),
        };
        Self { cause }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_failure_names_its_clickhouse_cause() {
        use clickhouse::error::Error;
        let cause = |error: Error| ReportReadError::from(error).cause;
        let overflow = "Code: 396. DB::Exception: Limit for result exceeded, max rows: 1.00, \
                        current rows: 2.00. (TOO_MANY_ROWS_OR_BYTES) (version 24.8)";
        assert_eq!(
            cause(Error::BadResponse(overflow.into())),
            "clickhouse.too_many_rows_or_bytes"
        );
        assert_eq!(
            cause(Error::BadResponse("Code: 60. DB::Exception: x".into())),
            "clickhouse.code_60"
        );
        assert_eq!(cause(Error::TimedOut), "clickhouse.timed_out");
        assert_eq!(
            cause(Error::BadResponse("502".into())),
            "clickhouse.bad_response"
        );
    }
}
