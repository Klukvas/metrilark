//! Dedicated connections of the sampler (2-01 S6, D1, D4).
//!
//! The leader holds the session lock `(10601, 5)`, taken through
//! `journal.sampler_leader_try()`, on its own session-level connection and
//! runs every cycle transaction on that same session, so each write
//! transaction can check that the lock is held by its own backend. A
//! lost connection releases the lock server-side: this instance stops
//! writing at once. Connections are never pooled and never cancelled: an
//! unknown state drops the socket (physical discard).
use super::error::SamplerError;
use super::sql;
use sqlx::Connection;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use std::time::Duration;

/// The only LOGIN the sampler runs as (ADR-0001 §12).
pub const SESSION_USER: &str = "budget_sampler";
/// Role default of the sampler (ADR-0001 §7): no wait for the standby.
pub const SYNCHRONOUS_COMMIT: &str = "local";
/// Bound of connecting and of the session check.
pub const CONNECT_BOUND: Duration = Duration::from_secs(10);

/// Runs `step` within `bound`; on expiry the future (and with it any
/// statement in flight) is dropped and the caller discards the connection.
pub(crate) async fn bounded<T>(
    step: &'static str,
    bound: Duration,
    future: impl Future<Output = Result<T, SamplerError>>,
) -> Result<T, SamplerError> {
    tokio::time::timeout(bound, future)
        .await
        .unwrap_or(Err(SamplerError::Timeout { step }))
}

/// A new dedicated session that passed the session contract. A wrong
/// `session_user` or `synchronous_commit` ends this run of the sampler; the
/// process lives on and `journal_runtime::sampler` starts another run.
pub(crate) async fn connect(options: &PgConnectOptions) -> Result<PgConnection, SamplerError> {
    bounded("connect", CONNECT_BOUND, async {
        // This also applies to the recount's separate read-only session.
        // Five seconds bounds a lost client's ten-minute snapshot below the
        // process drain timeout, without checking the socket on every scan.
        let options = options
            .clone()
            .options([("client_connection_check_interval", "5000")]);
        let mut connection = PgConnection::connect_with(&options)
            .await
            .map_err(|error| SamplerError::database("connect", &error))?;
        sql::pin_calendar(&mut connection)
            .await
            .map_err(|error| SamplerError::database("session_calendar", &error))?;
        let view = sql::session(&mut connection)
            .await
            .map_err(|error| SamplerError::database("session", &error))?;
        if let Some(name) = session_invariant(&view) {
            return Err(SamplerError::SessionInvariant(name));
        }
        Ok(connection)
    })
    .await
}

/// One non-blocking attempt at the leader lock on this session.
pub(crate) async fn try_lead(connection: &mut PgConnection) -> Result<bool, SamplerError> {
    bounded("lock", CONNECT_BOUND, async {
        sql::try_lock(connection)
            .await
            .map_err(|error| SamplerError::database("lock", &error))
    })
    .await
}

/// The recount session's own timeout check (`start.rs`).
pub(crate) const RECOUNT_TIMEOUTS: &str = "recount_timeouts";

type SessionCheck = (&'static str, fn(&sql::SessionView) -> bool);

/// The role contract, in check order: a failing check names the invariant
/// that ends the run, and the exit event prints no other name.
///
/// `idle_in_transaction_session_timeout` may be `0`: the E6 reaper test sets
/// the role that way so a held transaction is ended by the reaper, not by
/// the 5 s idle bound. Every other setting is the migration value.
pub(super) const SESSION_CHECKS: [SessionCheck; 14] = [
    ("session_user", |view| view.user == SESSION_USER),
    ("synchronous_commit", |view| {
        view.synchronous_commit == SYNCHRONOUS_COMMIT
    }),
    ("statement_timeout", |view| view.statement_timeout == "10s"),
    ("transaction_timeout", |view| {
        view.transaction_timeout == "30s"
    }),
    ("idle_in_transaction_session_timeout", |view| {
        matches!(
            view.idle_in_transaction_session_timeout.as_str(),
            "5s" | "0"
        )
    }),
    ("lock_timeout", |view| view.lock_timeout == "1s"),
    ("log_parameter_max_length", |view| {
        view.log_parameter_max_length == "0"
    }),
    ("log_parameter_max_length_on_error", |view| {
        view.log_parameter_max_length_on_error == "0"
    }),
    ("log_error_verbosity", |view| {
        view.log_error_verbosity == "terse"
    }),
    ("log_statement", |view| view.log_statement == "none"),
    ("log_min_duration_statement", |view| {
        view.log_min_duration_statement == "-1"
    }),
    ("TimeZone", |view| view.time_zone == "UTC"),
    ("DateStyle", |view| view.date_style == "ISO, MDY"),
    // 2-40: a future journal_maint row policy must not run as this LOGIN.
    ("row_security", |view| view.row_security == "off"),
];

/// `None` when the session matches the role contract.
fn session_invariant(view: &sql::SessionView) -> Option<&'static str> {
    SESSION_CHECKS
        .iter()
        .find(|(_, holds)| !holds(view))
        .map(|(name, _)| *name)
}

/// Whether `name` is an invariant this module or the recount reports.
pub(crate) fn is_session_invariant(name: &str) -> bool {
    name == RECOUNT_TIMEOUTS || SESSION_CHECKS.iter().any(|(known, _)| *known == name)
}

/// Graceful close of a connection in a known idle state, within one second;
/// a late or failed close is dropped, which closes the socket anyway.
pub(crate) async fn close(connection: PgConnection) {
    // Either outcome leaves no session behind; nothing to report.
    drop(tokio::time::timeout(Duration::from_secs(1), connection.close()).await);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    fn view(value: impl Fn(&'static str) -> String) -> sql::SessionView {
        sql::SessionView {
            user: value(SESSION_USER),
            synchronous_commit: value(SYNCHRONOUS_COMMIT),
            statement_timeout: value("10s"),
            transaction_timeout: value("30s"),
            idle_in_transaction_session_timeout: value("5s"),
            lock_timeout: value("1s"),
            log_parameter_max_length: value("0"),
            log_parameter_max_length_on_error: value("0"),
            log_error_verbosity: value("terse"),
            log_statement: value("none"),
            log_min_duration_statement: value("-1"),
            time_zone: value("UTC"),
            date_style: value("ISO, MDY"),
            row_security: value("off"),
        }
    }

    #[test]
    fn every_session_check_passes_the_contract_and_fails_a_foreign_value() {
        let contract = view(str::to_owned);
        let foreign = view(|_| "foreign".to_owned());
        assert_eq!(session_invariant(&contract), None);
        assert_eq!(session_invariant(&foreign), Some("session_user"));
        let reaper_role = sql::SessionView {
            idle_in_transaction_session_timeout: "0".to_owned(),
            ..view(str::to_owned)
        };
        assert_eq!(session_invariant(&reaper_role), None);
        for (name, holds) in SESSION_CHECKS {
            assert!(holds(&contract), "{name}");
            assert!(!holds(&foreign), "{name}");
            assert!(is_session_invariant(name));
        }
        assert!(is_session_invariant(RECOUNT_TIMEOUTS));
        assert!(!is_session_invariant("driver secret"));
    }

    #[tokio::test]
    async fn every_sampler_connection_requests_five_second_disconnect_checks() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let port = listener.local_addr().expect("address").port();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let length = socket.read_u32().await.expect("length");
            let mut startup = vec![0; usize::try_from(length - 4).expect("length")];
            socket.read_exact(&mut startup).await.expect("startup");
            startup
        });
        let options = format!("postgres://budget_sampler@127.0.0.1:{port}/journal?sslmode=disable")
            .parse::<PgConnectOptions>()
            .expect("options");
        assert!(connect(&options).await.is_err());
        let startup = peer.await.expect("peer");
        assert!(
            String::from_utf8_lossy(&startup).contains("client_connection_check_interval=5000")
        );
    }
}
