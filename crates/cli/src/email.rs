//! `metrilark email unsuppress` and `email maintenance-notice` (4-08 S15)
//! under `cp_operator_cli`. Arguments are checked before any configuration
//! is read. The address comes on stdin, never in argv, so it stays out of the
//! process list and shell history; it is never echoed or logged.
use crate::{output, settings};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::email_unsuppress::{
    NamedAddress, UnsuppressError, Unsuppressed, address_key, unsuppress,
};
use metrilark_ops::maintenance_notice::{MaintenanceNoticeError, queue_maintenance_notice};
use std::io::Read;

/// The longest line an address may take: 254 octets plus a line ending.
const ADDRESS_LINE_MAX: u64 = 256;

/// `email unsuppress` with the address on stdin.
pub fn unsuppress_from_stdin() -> Result<(), &'static str> {
    let address = NamedAddress::parse(&read_address()?).map_err(|_| "invalid_address")?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let key = settings::load_suppression_key()?;
    let address_hmac = address_key(&key, &address).map_err(|_| "suppression_key_invalid")?;
    let settings = settings::load_operator()?;
    let outcome = runtime()?.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let result = unsuppress(&pool, &address_hmac).await;
        pool.close().await;
        result.map_err(|error| match error {
            UnsuppressError::Db("db_permission_denied") => "operator_permission_denied",
            _ => "email_unsuppress_failed",
        })
    })?;
    output(match outcome {
        Unsuppressed::HardBounce => "removed (hard_bounce)\n",
        Unsuppressed::Complaint => "removed (complaint)\n",
        Unsuppressed::NotListed => "not listed\n",
    })
}

/// `email maintenance-notice --start <rfc3339>`.
pub fn maintenance_notice(start: &str) -> Result<(), &'static str> {
    let start = chrono::DateTime::parse_from_rfc3339(start)
        .map(|at| at.to_utc())
        .map_err(|_| "invalid_arguments")?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let queued = runtime()?.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let result = queue_maintenance_notice(&pool, start).await;
        pool.close().await;
        match result {
            Ok(queued) => Ok(queued),
            Err(MaintenanceNoticeError::StartMismatch { expected }) => {
                output(&format!(
                    "window start a letter sent now names: {}\n",
                    expected.to_rfc3339()
                ))?;
                Err("maintenance_start_mismatch")
            }
            Err(MaintenanceNoticeError::Db("db_permission_denied")) => {
                Err("operator_permission_denied")
            }
            Err(MaintenanceNoticeError::Db(_)) => Err("maintenance_notice_failed"),
        }
    })?;
    output(&format!("maintenance letters queued: {queued}\n"))
}

fn read_address() -> Result<String, &'static str> {
    let mut line = String::new();
    std::io::stdin()
        .take(ADDRESS_LINE_MAX + 1)
        .read_to_string(&mut line)
        .map_err(|_| "invalid_address")?;
    let line = line.strip_suffix('\n').unwrap_or(&line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.len() as u64 > ADDRESS_LINE_MAX || line.contains('\n') {
        return Err("invalid_address");
    }
    Ok(line.to_owned())
}

fn runtime() -> Result<tokio::runtime::Runtime, &'static str> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")
}
