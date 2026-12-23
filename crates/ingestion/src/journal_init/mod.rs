//! Host-side init of dataset e1 (2-01 S8, ADR-0001 §4а).
//!
//! Runs after `metrilark migrate-journal`, on the local unix socket of
//! `journal-pg`, as the migration superuser. It is not a `metrilark`
//! subcommand and it does not run from the `journal-pg` entrypoint.
//!
//! The slot_a directory is outside PGDATA. A receipt already on that volume
//! blocks a new bootstrap (lost PGDATA must not mint another e=1). A marker
//! without a receipt is the only case where the body is copied back out of
//! `journal.dataset_bootstrap_receipt`.
//!
//! 4-07 S13: the same volume carries the slot's host record ([`host_record`]).
//! Init writes it only for e1 (generation 1, empty lineage, the receipt's
//! identity) and refuses, without a write in `journal-pg`, when a record is
//! already there for an empty database or names another identity.

pub mod host_record;

use host_record::{HostRecord, RecordError, RecordLock, RecordStore, atomic_write};

use sha2::{Digest, Sha256};
use sqlx::ConnectOptions as _;
use sqlx::PgConnection;
use sqlx::Row;
use sqlx::postgres::PgConnectOptions;

/// Why init failed, without driver text or the SQL it ran.
#[derive(Debug, PartialEq, Eq)]
enum Fault {
    Io(&'static str),
    SqlState([u8; 5]),
    Driver(&'static str),
    Digest,
    Parse,
    HostRecord(&'static str),
}

/// A driver error without a database answer that is a lost or refused
/// connection (Io, Tls, pool timeout or closed): the only kind a journal
/// operator step retries. A decode or a missing row would repeat.
pub fn connection_lost(error: &sqlx::Error) -> bool {
    error.as_database_error().is_none()
        && matches!(
            error,
            sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
                | sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed
        )
}

impl Fault {
    fn from_io(error: &std::io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::PermissionDenied => "permission_denied",
            io::ErrorKind::AlreadyExists => "already_exists",
            io::ErrorKind::InvalidData => "invalid_data",
            io::ErrorKind::WriteZero => "write_zero",
            io::ErrorKind::Interrupted => "interrupted",
            io::ErrorKind::UnexpectedEof => "unexpected_eof",
            io::ErrorKind::OutOfMemory => "out_of_memory",
            _ => "other",
        };
        Self::Io(kind)
    }

    fn from_record(error: &RecordError) -> Self {
        match error {
            RecordError::Busy => Self::HostRecord("busy"),
            RecordError::Corrupt => Self::HostRecord("corrupt"),
            RecordError::Io(kind) => Self::from_io(&io::Error::from(*kind)),
        }
    }

    fn from_sqlx(error: &sqlx::Error) -> Self {
        if let Some(database) = error.as_database_error() {
            if let Some(code) = database.code() {
                let bytes = code.as_bytes();
                if bytes.len() == 5 && bytes.iter().all(u8::is_ascii_alphanumeric) {
                    let mut state = [0; 5];
                    state.copy_from_slice(bytes);
                    return Self::SqlState(state);
                }
            }
            return Self::Driver("sqlstate");
        }
        if let sqlx::Error::Io(io) = error {
            return Self::from_io(io);
        }
        let kind = match error {
            sqlx::Error::PoolTimedOut => "pool_timed_out",
            sqlx::Error::PoolClosed => "pool_closed",
            sqlx::Error::WorkerCrashed => "worker_crashed",
            sqlx::Error::RowNotFound => "row_not_found",
            sqlx::Error::ColumnDecode { .. } => "column_decode",
            sqlx::Error::Decode(_) => "decode",
            sqlx::Error::Protocol(_) => "protocol",
            sqlx::Error::Tls(_) => "tls",
            sqlx::Error::Configuration(_) => "configuration",
            sqlx::Error::TypeNotFound { .. } => "type_not_found",
            sqlx::Error::ColumnNotFound(_) => "column_not_found",
            _ => "driver",
        };
        Self::Driver(kind)
    }

    fn line(&self) -> String {
        match self {
            Self::Io(kind) => format!("journal_init_failed io:{kind}"),
            Self::SqlState(code) => format!(
                "journal_init_failed sqlstate:{}",
                std::str::from_utf8(code).unwrap_or("invalid")
            ),
            Self::Driver(kind) => format!("journal_init_failed {kind}"),
            Self::Digest => "journal_init_failed digest".to_owned(),
            Self::Parse => "journal_init_failed parse".to_owned(),
            Self::HostRecord(kind) => format!("journal_init_failed host_record:{kind}"),
        }
    }
}
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const MARKER_NAME: &str = "bootstrap.intent";
pub const RECEIPT_NAME: &str = "bootstrap.receipt";
const MARKER_BODY: &[u8] = b"journal-init-intent\n";
const FORMAT: &str = "MLJR1";

/// Outcome of one init step. Refusal writes nothing in `journal-pg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Bootstrapped,
    Recovered,
    AlreadyInitialized,
    RefuseStandby,
    RefuseReceiptPresent,
    RefuseHostLost,
    RefuseHostRecordPresent,
    RefuseNotEmpty,
    RefuseMismatch,
    /// Test hook: COMMIT succeeded, the slot file was not written.
    FailedAfterCommit,
}

impl Outcome {
    pub const fn line(self) -> &'static str {
        match self {
            Self::Bootstrapped => "bootstrapped",
            Self::Recovered => "recovered",
            Self::AlreadyInitialized => "already_initialized",
            Self::RefuseStandby => "refused:standby",
            Self::RefuseReceiptPresent => "refused:receipt_present",
            Self::RefuseHostLost => "refused:host_record_lost",
            Self::RefuseHostRecordPresent => "refused:host_record_present",
            Self::RefuseNotEmpty => "refused:not_empty",
            Self::RefuseMismatch => "refused:mismatch",
            Self::FailedAfterCommit => "failed:after_commit",
        }
    }

    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Bootstrapped | Self::Recovered | Self::AlreadyInitialized => 0,
            Self::FailedAfterCommit => 75,
            _ => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Receipt {
    dataset: String,
    activation: String,
    incarnation: String,
    receipt_id: String,
    sha256_hex: String,
    body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Disk {
    marker: bool,
    receipt: Option<Receipt>,
}

/// The meta row and the lineage size: what a host record may be checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Meta {
    dataset: String,
    activation: String,
    incarnation: String,
    active_slot: String,
    generation: i32,
    phase: String,
    lineage: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Database {
    meta: Option<Meta>,
    receipt: Option<Receipt>,
}

/// What the host record allows next to the receipt plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostStep {
    Proceed,
    /// e1 whose record is missing next to a receipt or marker: write it.
    WriteRecord,
    RefuseMismatch,
    RefuseLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    AlreadyInitialized,
    RefuseReceiptPresent,
    RefuseHostLost,
    Recover,
    Bootstrap,
}

/// Socket directory, database and the slot_a directory. No TCP host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitConfig {
    pub socket_dir: PathBuf,
    pub user: String,
    pub database: String,
    pub slot_dir: PathBuf,
}

impl InitConfig {
    pub fn from_env(read: impl Fn(&str) -> Option<String>) -> Result<Self, &'static str> {
        let socket_dir = PathBuf::from(
            read("METRILARK_JOURNAL_INIT_SOCKET").ok_or("journal_init_configuration_invalid")?,
        );
        let user =
            read("METRILARK_JOURNAL_INIT_USER").ok_or("journal_init_configuration_invalid")?;
        let database =
            read("METRILARK_JOURNAL_INIT_DATABASE").ok_or("journal_init_configuration_invalid")?;
        let slot_dir = PathBuf::from(
            read("METRILARK_JOURNAL_INIT_SLOT").ok_or("journal_init_configuration_invalid")?,
        );
        if !socket_dir.is_absolute()
            || !slot_dir.is_absolute()
            || user.is_empty()
            || database.is_empty()
        {
            return Err("journal_init_configuration_invalid");
        }
        Ok(Self {
            socket_dir,
            user,
            database,
            slot_dir,
        })
    }
}

pub fn main_entry() -> i32 {
    let config = match InitConfig::from_env(|name| std::env::var(name).ok()) {
        Ok(config) => config,
        Err(code) => {
            eprintln!("{code}");
            return 2;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("journal_init_failed runtime");
            return 1;
        }
    };
    let outcome = runtime.block_on(run(&config));
    match outcome {
        Ok(outcome) => {
            let _ = writeln!(std::io::stdout(), "{}", outcome.line());
            outcome.exit_code()
        }
        Err(fault) => {
            eprintln!("{}", fault.line());
            1
        }
    }
}

async fn run(config: &InitConfig) -> Result<Outcome, Fault> {
    // The standby refusal comes before the slot is touched: a standby sees
    // the slot read-only, and creating host.lock there would turn the
    // refusal into an I/O failure (E8 k).
    let mut connection = connect(config).await?;
    if recovery(&mut connection).await? {
        return Ok(Outcome::RefuseStandby);
    }
    // Held until init returns: no second init or allocator step changes the
    // record between this read and the write below.
    let lock = RecordStore::new(&config.slot_dir)
        .lock()
        .map_err(|error| Fault::from_record(&error))?;
    let host = lock.read().map_err(|error| Fault::from_record(&error))?;
    let disk = read_disk(&config.slot_dir).map_err(|error| Fault::from_io(&error))?;
    let database = match read_database(&mut connection).await {
        Ok(database) => database,
        Err(_) if disk.receipt.is_some() => return Ok(Outcome::RefuseReceiptPresent),
        Err(_) if host.is_some() => return Ok(Outcome::RefuseHostRecordPresent),
        Err(error) => return Err(error),
    };
    let plan = plan(&disk, &database);
    match plan {
        Plan::Bootstrap if host.is_some() => Ok(Outcome::RefuseHostRecordPresent),
        Plan::Bootstrap => bootstrap(config, &disk, &lock, &mut connection).await,
        _ => settle(
            config,
            &lock,
            plan,
            host_step(host.as_ref(), plan, &database),
            database,
        ),
    }
}

/// Every plan but a bootstrap call: refusals, the existing record, recovery.
fn settle(
    config: &InitConfig,
    lock: &RecordLock,
    plan: Plan,
    step: HostStep,
    database: Database,
) -> Result<Outcome, Fault> {
    match (plan, step) {
        (Plan::RefuseReceiptPresent, _) => return Ok(Outcome::RefuseReceiptPresent),
        (Plan::RefuseHostLost, _) | (_, HostStep::RefuseLost) => {
            return Ok(Outcome::RefuseHostLost);
        }
        (_, HostStep::RefuseMismatch) => return Ok(Outcome::RefuseMismatch),
        _ => {}
    }
    let receipt = database.receipt.ok_or(Fault::Parse)?;
    if plan == Plan::Recover {
        write_receipt(&config.slot_dir, &receipt).map_err(|error| Fault::from_io(&error))?;
    }
    if step == HostStep::WriteRecord {
        write_host_record(lock, &receipt)?;
        return Ok(Outcome::Recovered);
    }
    Ok(if plan == Plan::Recover {
        Outcome::Recovered
    } else {
        Outcome::AlreadyInitialized
    })
}

/// The host record beside a receipt plan. Only e1 (generation 1, active,
/// empty lineage, slot_a, the receipt's identity) may get a new record; any
/// later generation without one is CLOSED, never rebuilt from the database.
fn host_step(host: Option<&HostRecord>, plan: Plan, database: &Database) -> HostStep {
    // Without both rows the receipt plan already refuses (or bootstraps,
    // which `run` refuses while a record exists).
    let (Some(meta), Some(receipt)) = (&database.meta, &database.receipt) else {
        return HostStep::Proceed;
    };
    if matches!(plan, Plan::RefuseReceiptPresent | Plan::RefuseHostLost) {
        return HostStep::Proceed;
    }
    match host {
        Some(record) if record_matches(record, meta, receipt) => HostStep::Proceed,
        Some(_) => HostStep::RefuseMismatch,
        None if is_e1(meta, receipt) => HostStep::WriteRecord,
        None => HostStep::RefuseLost,
    }
}

fn record_matches(record: &HostRecord, meta: &Meta, receipt: &Receipt) -> bool {
    record.state == host_record::State::Active
        && record.slot.as_str() == meta.active_slot
        && record.dataset.to_string() == meta.dataset
        && record.volume_incarnation.to_string() == meta.incarnation
        && record.activation.to_string() == meta.activation
        && record.generation == meta.generation
        && record.receipt_sha256 == receipt.sha256_hex
        && receipt.dataset == meta.dataset
}

fn is_e1(meta: &Meta, receipt: &Receipt) -> bool {
    meta.generation == 1
        && meta.phase == "active"
        && meta.lineage == 0
        && meta.active_slot == host_record::Slot::A.as_str()
        && meta.dataset == receipt.dataset
        && meta.activation == receipt.activation
        && meta.incarnation == receipt.incarnation
}

fn write_host_record(lock: &RecordLock, receipt: &Receipt) -> Result<(), Fault> {
    let parse = |text: &str| uuid::Uuid::parse_str(text).map_err(|_| Fault::Parse);
    let record = HostRecord::bootstrap(
        parse(&receipt.dataset)?,
        parse(&receipt.incarnation)?,
        parse(&receipt.activation)?,
        &receipt.sha256_hex,
    );
    lock.replace(&record)
        .map_err(|error| Fault::from_record(&error))
}

async fn bootstrap(
    config: &InitConfig,
    disk: &Disk,
    lock: &RecordLock,
    connection: &mut PgConnection,
) -> Result<Outcome, Fault> {
    if !disk.marker {
        atomic_write(&config.slot_dir, MARKER_NAME, MARKER_BODY)
            .map_err(|error| Fault::from_io(&error))?;
    }
    match call_bootstrap(connection).await {
        Ok(receipt) => {
            if fail_after_commit() {
                return Ok(Outcome::FailedAfterCommit);
            }
            write_receipt(&config.slot_dir, &receipt).map_err(|error| Fault::from_io(&error))?;
            write_host_record(lock, &receipt)?;
            Ok(Outcome::Bootstrapped)
        }
        Err(BootstrapError::NotEmpty) => Ok(Outcome::RefuseNotEmpty),
        Err(BootstrapError::AlreadyInitialized) => {
            // The function changed nothing. Success only when the slot file
            // already matches the stored receipt.
            let database = read_database(connection).await?;
            let disk = read_disk(&config.slot_dir).map_err(|error| Fault::from_io(&error))?;
            match plan(&disk, &database) {
                Plan::RefuseReceiptPresent | Plan::Bootstrap => Ok(Outcome::RefuseMismatch),
                plan => settle(
                    config,
                    lock,
                    plan,
                    host_step(None, plan, &database),
                    database,
                ),
            }
        }
        Err(BootstrapError::Other(fault)) => Err(fault),
    }
}

fn plan(disk: &Disk, database: &Database) -> Plan {
    if let Some(file) = &disk.receipt {
        return if database.meta.is_some() && database.receipt.as_ref() == Some(file) {
            Plan::AlreadyInitialized
        } else {
            Plan::RefuseReceiptPresent
        };
    }
    if database.meta.is_some() {
        return if disk.marker && database.receipt.is_some() {
            Plan::Recover
        } else {
            Plan::RefuseHostLost
        };
    }
    Plan::Bootstrap
}

fn fail_after_commit() -> bool {
    #[cfg(feature = "test-hooks")]
    {
        std::env::var("METRILARK_TEST_JOURNAL_INIT_FAIL")
            .ok()
            .as_deref()
            == Some("after_commit")
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        false
    }
}

async fn connect(config: &InitConfig) -> Result<PgConnection, Fault> {
    PgConnectOptions::new()
        .host(config.socket_dir.to_str().ok_or(Fault::Parse)?)
        .port(5432)
        .username(&config.user)
        .database(&config.database)
        .connect()
        .await
        .map_err(|error| Fault::from_sqlx(&error))
}

async fn recovery(connection: &mut PgConnection) -> Result<bool, Fault> {
    let row = sqlx::query("SELECT pg_catalog.pg_is_in_recovery()")
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| Fault::from_sqlx(&error))?;
    row.try_get(0).map_err(|error| Fault::from_sqlx(&error))
}

async fn read_database(connection: &mut PgConnection) -> Result<Database, Fault> {
    let meta_row = sqlx::query("SELECT m.dataset_id::text, m.activation_id::text, m.incarnation::text, m.active_slot, m.generation, m.phase, (SELECT count(*) FROM journal.generation_lineage) FROM journal.journal_meta m")
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| Fault::from_sqlx(&error))?;
    let meta = match meta_row {
        Some(row) => {
            let get = |index: usize| -> Result<String, Fault> {
                row.try_get(index).map_err(|error| Fault::from_sqlx(&error))
            };
            Some(Meta {
                dataset: get(0)?,
                activation: get(1)?,
                incarnation: get(2)?,
                active_slot: get(3)?,
                generation: row.try_get(4).map_err(|error| Fault::from_sqlx(&error))?,
                phase: get(5)?,
                lineage: row.try_get(6).map_err(|error| Fault::from_sqlx(&error))?,
            })
        }
        None => None,
    };
    let row = sqlx::query("SELECT dataset_id::text, receipt_id::text, encode(receipt_sha256, 'hex'), receipt_body::text FROM journal.dataset_bootstrap_receipt")
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| Fault::from_sqlx(&error))?;
    let receipt = match row {
        Some(row) => {
            let body: String = row.try_get(3).map_err(|error| Fault::from_sqlx(&error))?;
            let parsed: serde_json::Value =
                serde_json::from_str(&body).map_err(|_| Fault::Parse)?;
            let activation = parsed
                .get("activation_id")
                .and_then(serde_json::Value::as_str)
                .ok_or(Fault::Parse)?
                .to_owned();
            let incarnation = parsed
                .get("incarnation")
                .and_then(serde_json::Value::as_str)
                .ok_or(Fault::Parse)?
                .to_owned();
            Some(checked_receipt(
                row.try_get(0).map_err(|error| Fault::from_sqlx(&error))?,
                activation,
                incarnation,
                row.try_get(1).map_err(|error| Fault::from_sqlx(&error))?,
                row.try_get(2).map_err(|error| Fault::from_sqlx(&error))?,
                body,
            )?)
        }
        None => None,
    };
    Ok(Database { meta, receipt })
}

enum BootstrapError {
    NotEmpty,
    AlreadyInitialized,
    Other(Fault),
}

async fn call_bootstrap(connection: &mut PgConnection) -> Result<Receipt, BootstrapError> {
    let row = sqlx::query("SELECT dataset_id::text, activation_id::text, incarnation::text, receipt_id::text, encode(receipt_sha256, 'hex'), receipt_body::text FROM journal.bootstrap_dataset()")
        .fetch_one(&mut *connection)
        .await;
    match row {
        Ok(row) => checked_receipt(
            row.try_get(0)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
            row.try_get(1)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
            row.try_get(2)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
            row.try_get(3)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
            row.try_get(4)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
            row.try_get(5)
                .map_err(|error| BootstrapError::Other(Fault::from_sqlx(&error)))?,
        )
        .map_err(BootstrapError::Other),
        Err(error) => Err(classify(&error)),
    }
}

fn classify(error: &sqlx::Error) -> BootstrapError {
    let message = error.to_string();
    if message.contains("bootstrap_dataset: not_empty") {
        BootstrapError::NotEmpty
    } else if message.contains("bootstrap_dataset: already_initialized") {
        BootstrapError::AlreadyInitialized
    } else {
        BootstrapError::Other(Fault::from_sqlx(error))
    }
}

fn checked_receipt(
    dataset: String,
    activation: String,
    incarnation: String,
    receipt_id: String,
    sha256_hex: String,
    body: String,
) -> Result<Receipt, Fault> {
    if hex_sha256(body.as_bytes()) != sha256_hex {
        return Err(Fault::Digest);
    }
    Ok(Receipt {
        dataset,
        activation,
        incarnation,
        receipt_id,
        sha256_hex,
        body,
    })
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_disk(slot: &Path) -> io::Result<Disk> {
    let marker_path = slot.join(MARKER_NAME);
    let marker = match fs::read(&marker_path) {
        Ok(bytes) if bytes == MARKER_BODY => true,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "journal_init marker mismatch",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let receipt = match fs::read(slot.join(RECEIPT_NAME)) {
        Ok(bytes) => Some(decode_receipt(&bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "journal_init receipt mismatch")
        })?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(Disk { marker, receipt })
}

fn write_receipt(slot: &Path, receipt: &Receipt) -> io::Result<()> {
    atomic_write(slot, RECEIPT_NAME, &encode_receipt(receipt))
}

fn encode_receipt(receipt: &Receipt) -> Vec<u8> {
    let header = format!(
        "{FORMAT}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        receipt.dataset,
        receipt.activation,
        receipt.incarnation,
        receipt.receipt_id,
        receipt.sha256_hex,
        receipt.body.len()
    );
    let mut bytes = header.into_bytes();
    bytes.extend(receipt.body.as_bytes());
    bytes
}

fn decode_receipt(bytes: &[u8]) -> Result<Receipt, Fault> {
    let text = std::str::from_utf8(bytes).map_err(|_| Fault::Parse)?;
    let mut lines = text.splitn(8, '\n');
    let format = lines.next().ok_or(Fault::Parse)?;
    let dataset = lines.next().ok_or(Fault::Parse)?.to_owned();
    let activation = lines.next().ok_or(Fault::Parse)?.to_owned();
    let incarnation = lines.next().ok_or(Fault::Parse)?.to_owned();
    let receipt_id = lines.next().ok_or(Fault::Parse)?.to_owned();
    let sha256_hex = lines.next().ok_or(Fault::Parse)?.to_owned();
    let length: usize = lines
        .next()
        .ok_or(Fault::Parse)?
        .parse()
        .map_err(|_| Fault::Parse)?;
    let body = lines.next().ok_or(Fault::Parse)?;
    if format != FORMAT || body.len() != length {
        return Err(Fault::Parse);
    }
    checked_receipt(
        dataset,
        activation,
        incarnation,
        receipt_id,
        sha256_hex,
        body.to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        Database, Disk, HostRecord, HostStep, MARKER_BODY, MARKER_NAME, Meta, Plan, RECEIPT_NAME,
        Receipt, atomic_write, decode_receipt, encode_receipt, host_step, plan, read_disk,
    };
    use std::fs;

    fn receipt(body: &str) -> Receipt {
        let digest = super::hex_sha256(body.as_bytes());
        Receipt {
            dataset: "dataset".into(),
            activation: "activation".into(),
            incarnation: "incarnation".into(),
            receipt_id: "receipt".into(),
            sha256_hex: digest,
            body: body.into(),
        }
    }

    fn disk(marker: bool, file: Option<Receipt>) -> Disk {
        Disk {
            marker,
            receipt: file,
        }
    }

    fn database(meta: bool, row: Option<Receipt>) -> Database {
        let meta = meta.then(|| Meta {
            dataset: "dataset".into(),
            activation: "activation".into(),
            incarnation: "incarnation".into(),
            active_slot: "slot_a".into(),
            generation: 1,
            phase: "active".into(),
            lineage: 0,
        });
        Database { meta, receipt: row }
    }

    #[test]
    fn receipt_on_the_volume_blocks_a_different_database() {
        let file = receipt("{\"version\":1}");
        assert_eq!(
            plan(&disk(false, Some(file.clone())), &database(false, None)),
            Plan::RefuseReceiptPresent
        );
        assert_eq!(
            plan(
                &disk(true, Some(file.clone())),
                &database(true, Some(receipt("other")))
            ),
            Plan::RefuseReceiptPresent
        );
        assert_eq!(
            plan(&disk(true, Some(file.clone())), &database(true, Some(file))),
            Plan::AlreadyInitialized
        );
    }

    #[test]
    fn meta_without_a_host_record_is_not_recreated() {
        let row = receipt("body");
        assert_eq!(
            plan(&disk(false, None), &database(true, Some(row.clone()))),
            Plan::RefuseHostLost
        );
        assert_eq!(
            plan(&disk(false, None), &database(true, None)),
            Plan::RefuseHostLost
        );
        assert_eq!(
            plan(&disk(true, None), &database(true, Some(row))),
            Plan::Recover
        );
        assert_eq!(
            plan(&disk(true, None), &database(true, None)),
            Plan::RefuseHostLost
        );
    }

    #[test]
    fn an_empty_database_bootstraps_with_or_without_a_marker() {
        assert_eq!(
            plan(&disk(false, None), &database(false, None)),
            Plan::Bootstrap
        );
        assert_eq!(
            plan(&disk(true, None), &database(false, None)),
            Plan::Bootstrap
        );
    }

    #[test]
    fn the_file_is_the_canonical_body_and_survives_replace() {
        let row = receipt("{\"kind\":\"bootstrap\",\"n\":1}");
        let bytes = encode_receipt(&row);
        assert_eq!(decode_receipt(&bytes), Ok(row.clone()));
        let dir = std::env::temp_dir().join(format!("journal-init-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).expect("dir");
        atomic_write(&dir, RECEIPT_NAME, &bytes).expect("write");
        atomic_write(&dir, MARKER_NAME, MARKER_BODY).expect("marker");
        let disk = read_disk(&dir).expect("read");
        assert!(disk.marker);
        assert_eq!(disk.receipt, Some(row));
        let _ = fs::remove_dir_all(&dir);
    }

    const DATASET: &str = "00000000-0000-4000-8000-000000000001";
    const ACTIVATION: &str = "00000000-0000-4000-8000-000000000002";
    const INCARNATION: &str = "00000000-0000-4000-8000-000000000003";

    fn e1_receipt() -> Receipt {
        Receipt {
            dataset: DATASET.into(),
            activation: ACTIVATION.into(),
            incarnation: INCARNATION.into(),
            ..receipt("{\"version\":1}")
        }
    }

    fn e1_meta() -> Meta {
        Meta {
            dataset: DATASET.into(),
            activation: ACTIVATION.into(),
            incarnation: INCARNATION.into(),
            active_slot: "slot_a".into(),
            generation: 1,
            phase: "active".into(),
            lineage: 0,
        }
    }

    fn e1_record() -> HostRecord {
        let id = |text: &str| uuid::Uuid::parse_str(text).expect("uuid");
        HostRecord::bootstrap(
            id(DATASET),
            id(INCARNATION),
            id(ACTIVATION),
            &e1_receipt().sha256_hex,
        )
    }

    /// 2-01 S2 handover (card 4-07, «Bootstrap e1»): the record is written
    /// only for e1; an existing record, lost PGDATA and another incarnation
    /// refuse before any write; ≥3 forks without a record are CLOSED.
    #[test]
    fn journal_init_host_record_vectors() {
        let with = |meta: Meta| Database {
            meta: Some(meta),
            receipt: Some(e1_receipt()),
        };
        let file = Some(e1_receipt());
        // Clean node: bootstrap (run refuses it while a record exists).
        assert_eq!(
            plan(&disk(false, None), &database(false, None)),
            Plan::Bootstrap
        );
        // Repeat with the record: already initialized, nothing written.
        let same = with(e1_meta());
        assert_eq!(
            plan(&disk(true, file.clone()), &same),
            Plan::AlreadyInitialized
        );
        assert_eq!(
            host_step(Some(&e1_record()), Plan::AlreadyInitialized, &same),
            HostStep::Proceed
        );
        // Pre-S13 volume or a crash between the receipt and the record: e1 gets it.
        assert_eq!(
            host_step(None, Plan::AlreadyInitialized, &same),
            HostStep::WriteRecord
        );
        assert_eq!(host_step(None, Plan::Recover, &same), HostStep::WriteRecord);
        // Another incarnation, dataset, activation or generation: mismatch.
        for meta in [
            Meta {
                incarnation: "00000000-0000-4000-8000-0000000000ff".into(),
                ..e1_meta()
            },
            Meta {
                activation: "00000000-0000-4000-8000-0000000000fe".into(),
                ..e1_meta()
            },
            Meta {
                generation: 2,
                ..e1_meta()
            },
            Meta {
                active_slot: "slot_b".into(),
                ..e1_meta()
            },
        ] {
            assert_eq!(
                host_step(
                    Some(&e1_record()),
                    Plan::AlreadyInitialized,
                    &with(meta.clone())
                ),
                HostStep::RefuseMismatch,
                "{meta:?}"
            );
        }
        let mut retired = e1_record();
        retired.state = super::host_record::State::Retired;
        assert_eq!(
            host_step(Some(&retired), Plan::AlreadyInitialized, &same),
            HostStep::RefuseMismatch
        );
        // Lost record at a later generation or with lineage (≥3 forks): CLOSED.
        for meta in [
            Meta {
                generation: 4,
                lineage: 3,
                ..e1_meta()
            },
            Meta {
                lineage: 1,
                ..e1_meta()
            },
            Meta {
                phase: "pending".into(),
                ..e1_meta()
            },
            Meta {
                incarnation: "00000000-0000-4000-8000-0000000000ff".into(),
                ..e1_meta()
            },
        ] {
            assert_eq!(
                host_step(None, Plan::AlreadyInitialized, &with(meta.clone())),
                HostStep::RefuseLost,
                "{meta:?}"
            );
        }
        // Receipt refusals stay theirs.
        assert_eq!(
            host_step(Some(&e1_record()), Plan::RefuseReceiptPresent, &same),
            HostStep::Proceed
        );
        assert_eq!(
            host_step(None, Plan::RefuseHostLost, &same),
            HostStep::Proceed
        );
    }

    #[test]
    fn a_driver_failure_names_the_kind_without_the_query() {
        let line = super::Fault::from_sqlx(&sqlx::Error::PoolTimedOut).line();
        assert_eq!(line, "journal_init_failed pool_timed_out");
        let denied =
            super::Fault::from_io(&std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(denied.line(), "journal_init_failed io:permission_denied");
    }

    #[test]
    fn a_body_whose_digest_does_not_match_is_rejected() {
        let mut row = receipt("body");
        row.sha256_hex = "ab".repeat(32);
        assert!(decode_receipt(&encode_broken(&row)).is_err());
    }

    fn encode_broken(receipt: &Receipt) -> Vec<u8> {
        let header = format!(
            "MLJR1\n{}\n{}\n{}\n{}\n{}\n{}\n",
            receipt.dataset,
            receipt.activation,
            receipt.incarnation,
            receipt.receipt_id,
            receipt.sha256_hex,
            receipt.body.len()
        );
        let mut bytes = header.into_bytes();
        bytes.extend(receipt.body.as_bytes());
        bytes
    }

    /// The role check (pg_is_in_recovery) needs the connection, so nothing in
    /// the slot may be touched before it: a standby sees the slot read-only
    /// (E8 k). Without a server the connect fails at once (no socket file).
    #[tokio::test]
    async fn a_failed_connect_leaves_the_slot_untouched() {
        let root = std::env::temp_dir().join(format!("journal-init-order-{}", std::process::id()));
        let slot = root.join("slot");
        let socket = root.join("socket");
        fs::create_dir_all(&slot).unwrap();
        fs::create_dir_all(&socket).unwrap();
        let config = super::InitConfig {
            socket_dir: socket,
            user: "u".into(),
            database: "d".into(),
            slot_dir: slot.clone(),
        };

        let outcome = super::run(&config).await;

        assert!(outcome.is_err(), "{outcome:?}");
        assert!(!slot.join(super::host_record::LOCK_NAME).exists());
        assert_eq!(fs::read_dir(&slot).unwrap().count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }
}
