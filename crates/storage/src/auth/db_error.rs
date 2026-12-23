//! Database failures become `AuthError::Unavailable` for callers, but the cause
//! stays visible to operators: a stable code by SQLSTATE class plus the SQLSTATE
//! itself. The driver message, SQL text and bound values are never logged.
use super::AuthError;
use sqlx::Error;

impl AuthError {
    pub(crate) fn db(error: Error) -> Self {
        let (code, sqlstate) = classify(&error);
        tracing::warn!(
            target: "metrilark_storage::auth",
            code,
            reason = sqlstate.as_deref().unwrap_or("none"),
            "auth database error"
        );
        Self::Unavailable
    }

    /// A stored address that no longer parses. Logged once here so a user who keeps
    /// getting 503 is findable; the value itself is never written.
    pub(crate) fn stored() -> Self {
        tracing::warn!(
            target: "metrilark_storage::auth",
            code = "auth_stored_data_invalid",
            "auth database error"
        );
        Self::StoredDataInvalid
    }

    /// The database is up but takes no writes (standby after failover, read-only default).
    pub(crate) fn read_only() -> Self {
        tracing::warn!(
            target: "metrilark_storage::auth",
            code = "auth_db_read_only",
            "auth database error"
        );
        Self::Unavailable
    }
}

fn classify(error: &Error) -> (&'static str, Option<String>) {
    match error {
        Error::PoolTimedOut => ("auth_db_pool_timeout", None),
        Error::Io(_) | Error::Tls(_) | Error::PoolClosed => ("auth_db_connection", None),
        Error::Database(database) => {
            let state = database.code().map(|c| c.into_owned());
            (class(state.as_deref().unwrap_or("")), state)
        }
        _ => ("auth_db_error", None),
    }
}

/// SQLSTATE classes an operator acts on differently.
fn class(sqlstate: &str) -> &'static str {
    match sqlstate {
        "25006" => "auth_db_read_only",
        "42501" => "auth_db_permission_denied",
        "57014" => "auth_db_timeout",
        s if s.starts_with("08") || s.starts_with("57") => "auth_db_connection",
        s if s.starts_with("53") => "auth_db_resources",
        s if s.starts_with("23") => "auth_db_constraint",
        s if s.starts_with("40") => "auth_db_conflict",
        _ => "auth_db_error",
    }
}

#[cfg(test)]
mod tests {
    use super::class;
    #[test]
    fn sqlstate_classes_map_to_actionable_codes() {
        assert_eq!(class("25006"), "auth_db_read_only");
        assert_eq!(class("42501"), "auth_db_permission_denied");
        assert_eq!(class("08006"), "auth_db_connection");
        assert_eq!(class("57P01"), "auth_db_connection");
        assert_eq!(class("57014"), "auth_db_timeout");
        assert_eq!(class("53300"), "auth_db_resources");
        assert_eq!(class("23505"), "auth_db_constraint");
        assert_eq!(class("40001"), "auth_db_conflict");
        assert_eq!(class("XX000"), "auth_db_error");
    }
}
