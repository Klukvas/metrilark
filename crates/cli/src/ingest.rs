//! `metrilark ingest pause|resume --env <uuid> --reason <code>` (4-08 S12,
//! decision 2-24) under `cp_operator_cli`. Arguments are checked before any
//! configuration is read; only `METRILARK__OPERATOR_DB__*` is used.
use crate::{explicit_uuid, output, settings};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::ingest_pause::{
    IngestPauseCommand, IngestPauseError, IngestPauseReason, set_ingest_pause,
};

/// `ingest pause --env <uuid> --reason abuse|incident|maintenance`.
pub fn pause(environment: &str, reason: &str) -> Result<(), &'static str> {
    let changed = run(IngestPauseCommand::Pause, environment, reason)?;
    let state = if changed { "paused" } else { "already paused" };
    output(&format!("ingest {state}\n"))
}

/// `ingest resume --env <uuid> --reason abuse|incident|maintenance`.
pub fn resume(environment: &str, reason: &str) -> Result<(), &'static str> {
    let changed = run(IngestPauseCommand::Resume, environment, reason)?;
    let state = if changed { "resumed" } else { "not paused" };
    output(&format!("ingest {state}\n"))
}

fn run(command: IngestPauseCommand, environment: &str, reason: &str) -> Result<bool, &'static str> {
    let environment = explicit_uuid(environment)?;
    let reason = IngestPauseReason::parse(reason).ok_or("invalid_arguments")?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let result = set_ingest_pause(&pool, command, environment, reason)
            .await
            .map_err(|error| code(&error, command));
        pool.close().await;
        result
    })
}

fn code(error: &IngestPauseError, command: IngestPauseCommand) -> &'static str {
    match (error, command) {
        (IngestPauseError::EnvironmentNotFound, _) => "environment_not_found",
        (IngestPauseError::Db("db_permission_denied"), _) => "operator_permission_denied",
        (IngestPauseError::Db(_), IngestPauseCommand::Pause) => "ingest_pause_failed",
        (IngestPauseError::Db(_), IngestPauseCommand::Resume) => "ingest_resume_failed",
    }
}
