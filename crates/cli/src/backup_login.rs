//! Which PostgreSQL login of `backup manifest done` failed, and how.
//!
//! The ops layer reports a database failure as the coarse class of
//! `sqlx_error_class` (`db_error` for a closed port as for a bad query), and
//! that class also labels metrics elsewhere, so it stays as it is. Here the
//! CLI names the settings section and separates "cannot connect", "the login
//! was rejected" and "a query failed" in its own closed codes. Nothing but the
//! section and the class is printed: no host, DSN, password or SQL.

/// `cannot_connect_now`: the server is starting up (or recovering) and has
/// no session to give yet, which is "unreachable" for the operator.
const STARTING_UP: &str = "57P03";

/// The two logins `done` uses (`METRILARK__RESTORE_DB__*`,
/// `METRILARK__JOURNAL_FAILOVER_DB__*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Restore,
    JournalFailover,
}

/// A failed first connection. `sqlstate` is the server's answer.
///
/// `_unreachable` means no server answer with a SQLSTATE: the network (closed
/// or refused port, DNS, timeout), TLS, or the client side of the login (an
/// empty or unreadable password file, a SCRAM protocol error). It also covers
/// 57P03, a server that is still starting up and accepts no login yet.
pub fn connect_failure(login: Login, sqlstate: Option<&str>) -> &'static str {
    use Login::{JournalFailover, Restore};
    match (login, sqlstate) {
        (Restore, None | Some(STARTING_UP)) => "restore_db_unreachable",
        (JournalFailover, None | Some(STARTING_UP)) => "journal_failover_db_unreachable",
        (Restore, Some("28P01")) => "restore_db_password_rejected",
        (JournalFailover, Some("28P01")) => "journal_failover_db_password_rejected",
        // 28000: pg_hba rejected the address, or the role may not log in.
        (Restore, Some(state)) if state.starts_with("28") => "restore_db_login_rejected",
        (JournalFailover, Some(state)) if state.starts_with("28") => {
            "journal_failover_db_login_rejected"
        }
        (Restore, Some(_)) => "restore_db_connect_refused",
        (JournalFailover, Some(_)) => "journal_failover_db_connect_refused",
    }
}

/// A failure after the login connected. A `db_*` class becomes the login's
/// own code; any other code (a cursor that does not add up) is already
/// specific and passes through.
pub fn query_failure(login: Login, class: &'static str) -> &'static str {
    use Login::{JournalFailover, Restore};
    match (login, class) {
        (Restore, "db_permission_denied") => "restore_db_permission_denied",
        (JournalFailover, "db_permission_denied") => "journal_failover_db_permission_denied",
        (Restore, "db_timeout") => "restore_db_timeout",
        (JournalFailover, "db_timeout") => "journal_failover_db_timeout",
        (Restore, class) if class.starts_with("db_") => "restore_db_query_failed",
        (JournalFailover, class) if class.starts_with("db_") => "journal_failover_db_query_failed",
        (_, class) => class,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_failures_name_the_login_and_the_reason() {
        for (login, prefix) in [
            (Login::Restore, "restore_db"),
            (Login::JournalFailover, "journal_failover_db"),
        ] {
            let code = |state| connect_failure(login, state);
            assert_eq!(code(None), format!("{prefix}_unreachable"));
            assert_eq!(code(Some("57P03")), format!("{prefix}_unreachable"));
            assert_eq!(code(Some("28P01")), format!("{prefix}_password_rejected"));
            assert_eq!(code(Some("28000")), format!("{prefix}_login_rejected"));
            assert_eq!(code(Some("3D000")), format!("{prefix}_connect_refused"));
            assert_eq!(code(Some("53300")), format!("{prefix}_connect_refused"));
        }
    }

    #[test]
    fn query_failures_keep_specific_codes_and_name_the_login_of_a_database_class() {
        assert_eq!(
            query_failure(Login::Restore, "db_error"),
            "restore_db_query_failed"
        );
        assert_eq!(
            query_failure(Login::JournalFailover, "db_connection"),
            "journal_failover_db_query_failed"
        );
        assert_eq!(
            query_failure(Login::Restore, "db_permission_denied"),
            "restore_db_permission_denied"
        );
        assert_eq!(
            query_failure(Login::JournalFailover, "db_timeout"),
            "journal_failover_db_timeout"
        );
        assert_eq!(
            query_failure(Login::JournalFailover, "journal_position_half_null"),
            "journal_position_half_null"
        );
    }
}
