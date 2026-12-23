//! Sampler errors: a static step and, for server replies, the SQLSTATE only.
use super::config::ConfigError;
use super::recount::RecountError;
use super::types::AwaitReason;
use sqlx::Error;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SamplerError {
    #[error("budget_sampler_closed")]
    Closed,
    /// A statement of `step` failed; `sqlstate` is `None` for I/O, EOF or a
    /// protocol error (the connection is then discarded).
    #[error("budget_sampler_database_error")]
    Database {
        step: &'static str,
        sqlstate: Option<String>,
    },
    /// A statement on the separate recount session failed, or that session
    /// timed out. Only that session is lost; the leader session stays usable.
    #[error("budget_sampler_database_error")]
    RecountSession {
        step: &'static str,
        sqlstate: Option<String>,
    },
    /// A step did not finish within its bound; the connection is discarded.
    #[error("budget_sampler_timeout")]
    Timeout { step: &'static str },
    /// A row did not have the expected shape (e.g. an unparsable `xid8`).
    #[error("budget_sampler_invalid_row")]
    InvalidRow {
        step: &'static str,
        reason: &'static str,
    },
    /// The transaction's session does not hold the session lock `(10601, 5)`.
    #[error("budget_sampler_not_leader")]
    NotLeader,
    /// `sampler_cursor` (or `journal_cursor`) moved under the CAS.
    #[error("budget_sampler_cas_conflict")]
    CasConflict,
    /// Fail closed by state (D1): nothing written.
    #[error("budget_sampler_awaiting_seed")]
    AwaitingSeed(AwaitReason),
    #[error("budget_sampler_recount")]
    Recount(RecountError),
    /// The cycle hook refused; the cycle rolled back.
    #[error("budget_sampler_hook")]
    Hook(HookError),
    /// Key sizes unknown or older than twice their refresh: no snapshot.
    #[error("budget_sampler_keys_stale")]
    KeysStale,
    /// Not the actual `budget_sampler` LOGIN or not `synchronous_commit = local`.
    #[error("budget_sampler_session_invariant")]
    SessionInvariant(&'static str),
    #[error("budget_sampler_config")]
    Config(ConfigError),
}

impl SamplerError {
    pub fn database(step: &'static str, error: &Error) -> Self {
        Self::Database {
            step,
            sqlstate: sqlstate(error),
        }
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::Closed => "budget_sampler_closed",
            Self::Database { .. } | Self::RecountSession { .. } => "budget_sampler_database_error",
            Self::Timeout { .. } => "budget_sampler_timeout",
            Self::InvalidRow { .. } => "budget_sampler_invalid_row",
            Self::NotLeader => "budget_sampler_not_leader",
            Self::CasConflict => "budget_sampler_cas_conflict",
            Self::AwaitingSeed(_) => "budget_sampler_awaiting_seed",
            Self::Recount(error) => error.code(),
            Self::Hook(_) => "budget_sampler_hook",
            Self::KeysStale => "budget_sampler_keys_stale",
            Self::SessionInvariant(_) => "budget_sampler_session_invariant",
            Self::Config(error) => error.code(),
        }
    }

    /// The step to report, for events.
    pub const fn step(&self) -> &'static str {
        match self {
            Self::Database { step, .. }
            | Self::RecountSession { step, .. }
            | Self::Timeout { step }
            | Self::InvalidRow { step, .. } => step,
            Self::Hook(error) => error.code,
            _ => self.code(),
        }
    }

    pub fn sqlstate(&self) -> Option<String> {
        match self {
            Self::Database { sqlstate, .. } | Self::RecountSession { sqlstate, .. } => {
                sqlstate.clone()
            }
            Self::Hook(error) => error.sqlstate.clone(),
            _ => None,
        }
    }

    /// Failures of the separate recount session, which is dropped either way:
    /// they must not cost the healthy leader session its lock.
    pub fn on_recount_session(self) -> Self {
        match self {
            Self::Database { step, sqlstate } => Self::RecountSession { step, sqlstate },
            Self::Timeout { step } => Self::RecountSession {
                step,
                sqlstate: None,
            },
            other => other,
        }
    }

    /// The connection state is unknown or the server ended the session: never
    /// reuse it (the leader stops writing).
    pub fn discards_connection(&self) -> bool {
        match self {
            Self::Database { sqlstate, .. } => sqlstate.as_deref().is_none_or(ends_session),
            Self::Timeout { .. } => true,
            _ => false,
        }
    }
}

/// Reporting is best effort except when the dedicated journal stream is
/// unknown. CP errors never enter this classifier; their callers supply codes.
#[derive(Debug)]
pub(crate) enum ReportingError {
    FatalJournal(SamplerError),
    BestEffort(&'static str),
}
impl ReportingError {
    pub(crate) fn journal(step: &'static str, error: Error) -> Self {
        let transport = matches!(
            error,
            sqlx::Error::Io(_) | sqlx::Error::Protocol(_) | sqlx::Error::Tls(_)
        );
        if transport || sqlstate(&error).as_deref().is_some_and(ends_session) {
            return Self::FatalJournal(SamplerError::database(step, &error));
        }
        // Any other completed server reply or row decoding error leaves the
        // stream synchronized. It must not turn best-effort reporting into refusal.
        Self::BestEffort("snapshot")
    }
    pub(crate) fn reason(self) -> Result<&'static str, SamplerError> {
        match self {
            Self::FatalJournal(error) => Err(error),
            Self::BestEffort(reason) => Ok(reason),
        }
    }
}
impl From<&'static str> for ReportingError {
    fn from(reason: &'static str) -> Self {
        Self::BestEffort(reason)
    }
}

/// Refusal of a [`super::SamplerCycleHook`]: a static code and, for a server
/// reply, its SQLSTATE.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("budget_sampler_hook_refused")]
pub struct HookError {
    pub code: &'static str,
    pub sqlstate: Option<String>,
}

impl HookError {
    pub fn database(code: &'static str, error: &Error) -> Self {
        Self {
            code,
            sqlstate: sqlstate(error),
        }
    }
}

/// A server reply that ends the session: connection exceptions (class 08) and
/// terminations by an administrator, crash, shutdown, dropped database or idle
/// timeout (57P01-57P05). The session leadership lock went with the session.
pub(crate) fn ends_session(sqlstate: &str) -> bool {
    sqlstate.starts_with("08")
        || matches!(sqlstate, "57P01" | "57P02" | "57P03" | "57P04" | "57P05")
}

/// SQLSTATE of a server reply; never the driver text.
pub fn sqlstate(error: &Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{HookError, ReportingError, SamplerError, ends_session};
    use sqlx::Error;

    /// Transport failures and server replies that end the leader session.
    pub(crate) fn reporting_transport_errors() -> [ReportingError; 3] {
        [
            ReportingError::journal(
                "quota_anomaly_snapshot",
                sqlx::Error::Io(std::io::Error::other("fixture disconnect")),
            ),
            ReportingError::journal(
                "quota_mirror_snapshot",
                sqlx::Error::Protocol("fixture protocol error".into()),
            ),
            ReportingError::journal("quota_anomaly_snapshot", server_reply("57P01")),
        ]
    }

    #[derive(Debug, thiserror::Error)]
    #[error("known server response")]
    struct ServerReply(&'static str);
    impl sqlx::error::DatabaseError for ServerReply {
        fn message(&self) -> &str {
            "known server response"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    pub(crate) fn server_reply(sqlstate: &'static str) -> Error {
        Error::Database(Box::new(ServerReply(sqlstate)))
    }

    pub(crate) fn query_timeout() -> Error {
        server_reply("57014")
    }

    #[test]
    fn journal_reporting_preserves_transport_but_not_known_sqlstate_or_decode_failures() {
        for error in reporting_transport_errors() {
            assert!(
                error
                    .reason()
                    .expect_err("transport is fatal")
                    .discards_connection()
            );
        }
        for error in [
            query_timeout(),
            server_reply("23503"),
            sqlx::Error::RowNotFound,
        ] {
            assert_eq!(
                ReportingError::journal("quota_reporting", error)
                    .reason()
                    .expect("synchronized stream"),
                "snapshot"
            );
        }
        assert_eq!(
            ReportingError::from("database")
                .reason()
                .expect("CP outage is best effort"),
            "database"
        );
    }

    #[test]
    fn terminated_or_lost_sessions_are_fatal_and_discard_the_connection() {
        for code in [
            "57P01", "57P02", "57P03", "57P04", "57P05", "08006", "08003",
        ] {
            let fatal = ReportingError::journal("quota_anomaly_snapshot", server_reply(code))
                .reason()
                .expect_err("the session and its leadership lock are gone");
            assert_eq!(fatal.sqlstate().as_deref(), Some(code));
            assert!(fatal.discards_connection(), "{code}");
        }
        for code in ["57014", "40001", "22023", "23503"] {
            assert!(!ends_session(code), "{code}");
        }
    }

    #[test]
    fn a_lost_recount_session_keeps_the_leader_session() {
        for error in [
            SamplerError::database("recount_sums", &server_reply("57P01")),
            SamplerError::database("recount_cursors", &Error::Protocol("eof".into())),
            SamplerError::Timeout { step: "recount" },
        ] {
            assert!(error.discards_connection());
            let step = error.step();
            let sqlstate = error.sqlstate();
            let separate = error.on_recount_session();
            assert!(!separate.discards_connection(), "{step}");
            assert_eq!(separate.step(), step);
            assert_eq!(separate.sqlstate(), sqlstate);
            assert_eq!(separate.code(), "budget_sampler_database_error");
        }
        assert_eq!(
            SamplerError::KeysStale.on_recount_session(),
            SamplerError::KeysStale
        );
    }

    #[test]
    fn io_and_timeouts_discard_server_errors_keep_the_connection() {
        let io = SamplerError::database("cycle_apply", &Error::Protocol("eof".into()));
        assert_eq!(
            io,
            SamplerError::Database {
                step: "cycle_apply",
                sqlstate: None
            }
        );
        assert!(io.discards_connection());
        assert!(SamplerError::Timeout { step: "cycle" }.discards_connection());
        let server = SamplerError::Database {
            step: "cycle_apply",
            sqlstate: Some("22003".into()),
        };
        assert!(!server.discards_connection());
        assert_eq!(server.sqlstate().as_deref(), Some("22003"));
        assert!(!SamplerError::CasConflict.discards_connection());
        let hook = SamplerError::Hook(HookError {
            code: "quota_rows",
            sqlstate: None,
        });
        assert_eq!(hook.step(), "quota_rows");
        assert_eq!(hook.code(), "budget_sampler_hook");
    }
}
