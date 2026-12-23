//! Explicit, forward-only control-plane schema deployment.

use metrilark_core::config::PostgresSettings;

/// Only stable codes cross this boundary; database errors may contain SQL or credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}")]
pub struct MigrationError {
    pub code: &'static str,
    pub version: Option<i64>,
    pub sqlstate: Option<String>,
}

impl MigrationError {
    fn classify(error: sqlx::migrate::MigrateError) -> Self {
        use sqlx::migrate::MigrateError;
        let (code, version, database) = match &error {
            MigrateError::Dirty(v) => ("control_plane_migration_dirty", Some(*v), None),
            MigrateError::VersionMismatch(v) => {
                ("control_plane_migration_checksum_mismatch", Some(*v), None)
            }
            MigrateError::VersionMissing(v) => {
                ("control_plane_migration_unknown_applied", Some(*v), None)
            }
            MigrateError::VersionNotPresent(v)
            | MigrateError::VersionTooOld(v, _)
            | MigrateError::VersionTooNew(v, _) => {
                ("control_plane_migration_order", Some(*v), None)
            }
            MigrateError::ExecuteMigration(e, v) => {
                let code = if *v == 202611130001 && sqlstate(e).as_deref() == Some("P0001") {
                    "control_plane_migration_preflight_conflict"
                } else {
                    "control_plane_migration_execute_failed"
                };
                (code, Some(*v), Some(e))
            }
            MigrateError::Execute(e) => {
                let state = sqlstate(e);
                let code = match e {
                    sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::PoolTimedOut => {
                        "control_plane_migration_connect_failed"
                    }
                    _ if state.as_deref().is_some_and(|s| s.starts_with("28")) => {
                        "migration_credentials_invalid"
                    }
                    _ if state.as_deref() == Some("42501") => {
                        "control_plane_migration_permission_denied"
                    }
                    _ => "control_plane_migration_failed",
                };
                (code, None, Some(e))
            }
            // SQLx is non-exhaustive: unknown variants must never expose its Display.
            _ => ("control_plane_migration_failed", None, None),
        };
        Self {
            code,
            version,
            sqlstate: database.and_then(sqlstate),
        }
    }
}

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    let code = error.as_database_error()?.code()?;
    (code.len() == 5
        && code
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()))
    .then(|| code.into_owned())
}

/// Applies pending control-plane migrations. Service startup never calls this function.
/// Journal and ClickHouse migrations belong to their later owning tickets.
pub async fn migrate_control_plane(settings: &PostgresSettings) -> Result<(), MigrationError> {
    let result = async {
        let pool =
            super::postgres::lazy_pool(settings, "migration_db").map_err(|_| MigrationError {
                code: "migration_credentials_invalid",
                version: None,
                sqlstate: None,
            })?;
        let result = sqlx::migrate!("../../migrations/postgres")
            .run(&pool)
            .await
            .map_err(MigrationError::classify);
        pool.close().await;
        result
    }
    .await;
    if let Err(error) = &result {
        tracing::error!(
            code = error.code,
            version = error.version,
            sqlstate = error.sqlstate.as_deref(),
            "control plane migration failed"
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::MigrateError;

    #[test]
    fn version_errors_have_stable_codes_and_versions() {
        for (error, code) in [
            (MigrateError::Dirty(7), "control_plane_migration_dirty"),
            (
                MigrateError::VersionMismatch(7),
                "control_plane_migration_checksum_mismatch",
            ),
            (
                MigrateError::VersionMissing(7),
                "control_plane_migration_unknown_applied",
            ),
            (
                MigrateError::VersionNotPresent(7),
                "control_plane_migration_order",
            ),
            (
                MigrateError::VersionTooOld(7, 8),
                "control_plane_migration_order",
            ),
            (
                MigrateError::VersionTooNew(7, 6),
                "control_plane_migration_order",
            ),
        ] {
            assert_eq!(
                MigrationError::classify(error),
                MigrationError {
                    code,
                    version: Some(7),
                    sqlstate: None,
                }
            );
        }
    }

    #[test]
    fn transport_and_unknown_errors_never_expose_the_source() {
        for error in [
            sqlx::Error::Io(std::io::Error::other("private-canary")),
            sqlx::Error::Tls(Box::new(std::io::Error::other("private-canary"))),
            sqlx::Error::PoolTimedOut,
        ] {
            let safe = MigrationError::classify(MigrateError::Execute(error));
            assert_eq!(safe.code, "control_plane_migration_connect_failed");
            assert_eq!(safe.version, None);
            assert_eq!(safe.sqlstate, None);
        }
        for error in [
            MigrateError::Source(Box::new(std::io::Error::other("private-canary"))),
            MigrateError::ForceNotSupported,
            MigrateError::Execute(sqlx::Error::Protocol("private-canary".into())),
        ] {
            assert_eq!(
                MigrationError::classify(error).to_string(),
                "control_plane_migration_failed"
            );
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("private-canary SQL RAISE password")]
    struct Database(&'static str);
    impl sqlx::error::DatabaseError for Database {
        fn message(&self) -> &str {
            "private-canary"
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
    fn database(code: &'static str) -> sqlx::Error {
        sqlx::Error::Database(Box::new(Database(code)))
    }

    #[test]
    fn database_codes_are_classified_without_messages() {
        for (error, code, version, state) in [
            (
                MigrateError::Execute(database("28P01")),
                "migration_credentials_invalid",
                None,
                Some("28P01"),
            ),
            (
                MigrateError::Execute(database("28000")),
                "migration_credentials_invalid",
                None,
                Some("28000"),
            ),
            (
                MigrateError::Execute(database("42501")),
                "control_plane_migration_permission_denied",
                None,
                Some("42501"),
            ),
            (
                MigrateError::ExecuteMigration(database("P0001"), 202611130001),
                "control_plane_migration_preflight_conflict",
                Some(202611130001),
                Some("P0001"),
            ),
            (
                MigrateError::ExecuteMigration(database("P0001"), 2),
                "control_plane_migration_execute_failed",
                Some(2),
                Some("P0001"),
            ),
            (
                MigrateError::ExecuteMigration(database("42501"), 2),
                "control_plane_migration_execute_failed",
                Some(2),
                Some("42501"),
            ),
            (
                MigrateError::Execute(database("23505")),
                "control_plane_migration_failed",
                None,
                Some("23505"),
            ),
            (
                MigrateError::Execute(database("a@b.c")),
                "control_plane_migration_failed",
                None,
                None,
            ),
            (
                MigrateError::Execute(database("28p01")),
                "control_plane_migration_failed",
                None,
                None,
            ),
        ] {
            let safe = MigrationError::classify(error);
            assert_eq!(
                safe,
                MigrationError {
                    code,
                    version,
                    sqlstate: state.map(str::to_owned)
                }
            );
            assert!(!format!("{safe:?} {safe}").contains("private-canary"));
        }
    }
}
